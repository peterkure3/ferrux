use std::collections::HashMap;
use std::io;

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, MouseButton, MouseEventKind,
};
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Position;
use ratatui::Terminal;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use ferrux_core::domain::workspace::{PaneId, PaneRecord, SplitDirection, SplitNode, Workspace};
use ferrux_core::layout::split_tree::{self, Rect as CoreRect};
use ferrux_core::ports::session_store::SessionStore;
use ferrux_ipc::{read_message, write_message, Request, Response, PIPE_NAME};
use ferrux_term::Emulator;

use crate::clipboard;
use crate::daemon_client::{self, connect_with_retry};
use crate::input::keymap::{self, Action};
use crate::input::mouse;
use crate::pane_session::{self, PaneSession};
use crate::session_store::{LiveWorkspace, TomlSessionStore};
use crate::widgets::{pane_view, sidebar};

// powershell.exe (Windows PowerShell) ships with every Windows install,
// unlike pwsh.exe (PowerShell 7+, an optional download) — safe default.
const DEFAULT_SHELL: &str = "powershell.exe";

struct TerminalMode {
    mouse_capture: bool,
}

impl Drop for TerminalMode {
    fn drop(&mut self) {
        if self.mouse_capture {
            let _ = io::stdout().execute(DisableMouseCapture);
        }
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = io::stdout().execute(LeaveAlternateScreen);
    }
}

fn input_events() -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(64);
    std::thread::spawn(move || {
        while !tx.is_closed() {
            match event::poll(std::time::Duration::from_millis(100)) {
                Ok(false) => continue,
                Err(_) => break,
                Ok(true) => {}
            }
            match event::read() {
                Ok(Event::Key(key)) if key.kind == crossterm::event::KeyEventKind::Release => {}
                // Hover and unused buttons must not fill the bounded queue.
                Ok(Event::Mouse(mouse)) if mouse.kind == MouseEventKind::Moved => {
                    if tx.capacity() > 60 {
                        let _ = tx.try_send(Event::Mouse(mouse));
                    }
                }
                Ok(Event::Mouse(mouse))
                    if !mouse::captures_event(mouse.kind)
                        && !matches!(
                            mouse.kind,
                            MouseEventKind::Down(_)
                                | MouseEventKind::Up(_)
                                | MouseEventKind::Drag(_)
                        ) => {}
                Ok(event) => {
                    if tx.blocking_send(event).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    rx
}

/// Never hold the emulator lock during clipboard access or while awaiting I/O.
async fn clipboard_click(
    selection: Option<mouse::TextSelection>,
    emulator: &std::sync::Mutex<Emulator>,
    event: crossterm::event::MouseEvent,
) -> io::Result<Option<Vec<u8>>> {
    let copied = selection
        .filter(|selection| selection.contains(event.column, event.row))
        .map(|selection| selection.text(emulator.lock().unwrap().screen()));
    if let Some(text) = copied {
        tokio::task::spawn_blocking(move || clipboard::write_text(&text))
            .await
            .map_err(io::Error::other)??;
        return Ok(None);
    }
    let text = tokio::task::spawn_blocking(clipboard::read_text)
        .await
        .map_err(io::Error::other)??;
    let bracketed = emulator.lock().unwrap().screen().bracketed_paste();
    let bytes = tokio::task::spawn_blocking(move || clipboard::paste_bytes(&text, bracketed))
        .await
        .map_err(io::Error::other)?;
    if !bytes.is_empty() {
        emulator.lock().unwrap().scroll(isize::MIN);
    }
    Ok(Some(bytes))
}

/// Attaches to `pane_id` on the running daemon and renders its output
/// live via a `vt100` emulator + ratatui, forwarding key presses back to
/// the pane. Returns once the pane closes or `Ctrl+Q` is pressed.
///
/// This is the single-pane viewer (`ferrux view <id>`); [`run`] is the
/// full multi-pane workspace.
pub async fn view_pane(pane_id: u64) -> io::Result<()> {
    let (cols, rows) = crossterm::terminal::size()?;
    let (cols, rows) = (cols.max(2), rows.max(1));
    let _ = daemon_client::resize_pane(pane_id, cols, rows).await;
    let mut client = connect_with_retry().await?;
    let _ = PIPE_NAME; // documents which pipe connect_with_retry targets
    write_message(&mut client, &Request::AttachPane { id: pane_id }).await?;
    match read_message(&mut client).await? {
        Response::Ok => {}
        Response::Error { message, .. } => {
            eprintln!("error: {message}");
            return Ok(());
        }
        other => {
            eprintln!("unexpected response: {other:?}");
            return Ok(());
        }
    }

    let emulator = std::sync::Arc::new(std::sync::Mutex::new(Emulator::for_display(
        rows,
        cols,
        pane_session::scrollback_lines(),
    )));

    crossterm::terminal::enable_raw_mode()?;
    let _terminal_mode = TerminalMode {
        mouse_capture: true,
    };
    io::stdout()
        .execute(EnterAlternateScreen)?
        .execute(EnableMouseCapture)?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let (mut pipe_read, mut pipe_write) = tokio::io::split(client);
    let mut input_rx = input_events();
    let mut capture = mouse::Capture::default();

    let theme = crate::ui::theme::Theme::detect();
    let mut selection: Option<mouse::TextSelection> = None;
    let mut clipboard_notice: Option<String> = None;
    let draw_single = |terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
                       emulator: &std::sync::Mutex<Emulator>,
                       selection: &Option<mouse::TextSelection>,
                       notice: &Option<String>|
     -> io::Result<()> {
        terminal.draw(|frame| {
            // Release the emulator before Terminal::draw diffs and flushes
            // the frame to the host terminal.
            let emulator = emulator.lock().unwrap();
            let screen = emulator.display();
            let cursor = (screen.scrollback() == 0)
                .then(|| pane_view::cursor_position(screen))
                .flatten();
            frame.render_widget(pane_view::TerminalScreen::new(screen, theme), frame.area());
            if let Some(selection) = selection {
                selection.highlight(frame.buffer_mut());
            }
            if let Some(notice) = notice {
                let area = frame.area();
                frame.render_widget(
                    ratatui::widgets::Paragraph::new(notice.as_str()).style(
                        ratatui::style::Style::default()
                            .fg(theme.error)
                            .bg(theme.background),
                    ),
                    ratatui::layout::Rect::new(
                        area.x,
                        area.bottom().saturating_sub(1),
                        area.width,
                        area.height.min(1),
                    ),
                );
            }
            if let Some((x, y)) = cursor {
                frame.set_cursor_position(Position { x, y });
            }
        })?;
        Ok(())
    };

    draw_single(&mut terminal, &emulator, &selection, &clipboard_notice)?;

    let mut buf = [0u8; 4096];
    let mut dirty = false;
    let mut next_frame = tokio::time::Instant::now();
    let result: io::Result<()> = loop {
        tokio::select! {
            result = pipe_read.read(&mut buf) => {
                match result {
                    Ok(0) | Err(_) => break Ok(()),
                    Ok(n) => {
                        emulator.lock().unwrap().process(&buf[..n]);
                        dirty = true;
                    }
                }
            }
            key = input_rx.recv() => {
                match key {
                    Some(Event::Resize(cols, rows)) => {
                        selection = None;
                        // An exited pane cannot be resized; its stream ends on its own.
                        let _ = daemon_client::resize_pane(pane_id, cols.max(2), rows.max(1)).await;
                        emulator.lock().unwrap().set_size(rows.max(1), cols.max(2));
                        dirty = true;
                    }
                    Some(Event::Key(key)) => {
                        selection = None;
                        clipboard_notice = None;
                        dirty = true;
                        match keymap::translate(key, false) {
                        Some(Action::Bytes(mut bytes)) => {
                            keymap::prepare_input(&mut emulator.lock().unwrap(), &mut bytes);
                            if pipe_write.write_all(&bytes).await.is_err() {
                                break Ok(());
                            }
                            dirty = true;
                        }
                        Some(Action::Detach) => break Ok(()),
                        Some(Action::ScrollPage(direction)) => {
                            let mut emulator = emulator.lock().unwrap();
                            scroll_page(&mut emulator, direction);
                            dirty = true;
                        }
                        Some(Action::ScrollTop) => { emulator.lock().unwrap().scroll(isize::MAX); dirty=true; }
                        Some(Action::ScrollBottom) => { emulator.lock().unwrap().scroll(isize::MIN); dirty=true; }
                        _ => {},
                    }},
                    Some(Event::Mouse(event)) if matches!(event.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) => {
                        selection = None;
                        let bytes = emulator.lock().unwrap().wheel(event.kind == MouseEventKind::ScrollUp, event.column, event.row, event.modifiers.contains(crossterm::event::KeyModifiers::SHIFT));
                        if let Some(bytes) = bytes { pipe_write.write_all(&bytes).await?; }
                        dirty = true;
                    }
                    Some(Event::Mouse(event)) => {
                        let report=capture.route(pane_id,emulator.lock().unwrap().screen(),terminal.size()?.into(),event);
                        if let Some(bytes)=report {selection=None;pipe_write.write_all(&bytes).await?;continue;}
                        if event.kind==MouseEventKind::Moved {continue;}
                        if event.kind == MouseEventKind::Down(MouseButton::Right) && terminal.size().map(ratatui::layout::Rect::from)?.contains((event.column,event.row).into()) {
                            match clipboard_click(selection, &emulator, event).await {
                                Ok(bytes) => {
                                    selection = None; clipboard_notice = None;
                                    if let Some(bytes) = bytes { if !bytes.is_empty() {pipe_write.write_all(&bytes).await?;} }
                                }
                                Err(error) => clipboard_notice = Some(format!("Clipboard: {error}")),
                            }
                        } else if event.kind == MouseEventKind::Down(MouseButton::Left) {
                            clipboard_notice = None;
                            selection = mouse::TextSelection::start(terminal.size()?.into(), event);
                        } else if let Some(selection) = &mut selection {
                            selection.update(event);
                        }
                        dirty = true;
                    }
                    Some(_) => {},
                    None => break Ok(()),
                }
            }
            _ = tokio::time::sleep_until(next_frame), if dirty => {
                dirty = emulator.lock().unwrap().frozen();
                draw_single(&mut terminal, &emulator, &selection, &clipboard_notice)?;
                next_frame = tokio::time::Instant::now() + std::time::Duration::from_millis(16);
            }
        }
    };

    result
}

/// Opens (creating if it doesn't exist) the named workspace as a full
/// multi-pane session: split-tree layout, sidebar, `Ctrl+O` to cycle
/// focus, tmux-style `Ctrl+B` prefix keybindings (`v`/`h` split, `x`
/// close, `s` save), and TOML persistence under `~/.ferrux/sessions/`.
pub async fn run(name: String, default_shell: String) -> io::Result<()> {
    use crate::ui::{layout, Connection, Overlay, PaneStatus, UiState};
    use crossterm::event::{KeyCode, KeyModifiers};
    let directory = std::env::current_dir()?;
    let cwd = Some(directory.to_string_lossy().into_owned());
    let store = TomlSessionStore::new()?;
    let mut workspace = restore_workspace(&store, name, &default_shell, cwd.clone()).await?;
    let mut state = UiState {
        sidebar_visible: ferrux_config::Config::load().unwrap_or_default().sidebar,
        ..UiState::default()
    };
    let mut git = crate::metadata::GitMonitor::start(directory);
    let (cols, rows) = crossterm::terminal::size()?;
    let mut terminal_area = ratatui::layout::Rect::new(0, 0, cols, rows);
    let mut main_area = layout::shell(terminal_area, state.sidebar_visible).panes;
    let (redraw_tx, mut redraw_rx) = mpsc::channel(1);
    let mut sessions = HashMap::new();
    let mut last_sizes = HashMap::new();
    state.notice = sync_layout(
        workspace.root.as_ref().unwrap(),
        main_area,
        &mut sessions,
        &mut last_sizes,
        redraw_tx.clone(),
    )
    .await;
    remember_live(&store, &workspace).await;
    let mut focused = workspace.panes.first().map(|pane| pane.id);
    crossterm::terminal::enable_raw_mode()?;
    let _terminal_mode = TerminalMode {
        mouse_capture: true,
    };
    io::stdout()
        .execute(EnterAlternateScreen)?
        .execute(EnableMouseCapture)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut input_rx = input_events();
    let mut capture = mouse::Capture::default();
    let mut dirty = true;
    let mut next_frame = tokio::time::Instant::now();
    let mut inactive_frame = next_frame;
    let mut background_pending = false;
    let mut pane_monitor = daemon_client::PaneMonitor::start();
    let result: io::Result<()> = 'events: loop {
        tokio::select! {
            event=input_rx.recv()=>{
                let Some(event)=event else{break Ok(());};
                match event {
                    Event::Resize(cols,rows)=>{
                        state.selection=None;
                        terminal_area=ratatui::layout::Rect::new(0,0,cols,rows);
                        main_area=layout::shell(terminal_area,state.sidebar_visible).panes;
                        if let Some(notice)=sync_layout(workspace.root.as_ref().unwrap(),main_area,&mut sessions,&mut last_sizes,redraw_tx.clone()).await {state.notice=Some(notice);}
                        dirty=true;
                    }
                    Event::Mouse(event) if state.overlay.is_none()=>{
                        let shell=layout::shell(terminal_area,state.sidebar_visible);
                        if !matches!(event.kind,MouseEventKind::ScrollUp|MouseEventKind::ScrollDown) {
                            for pane in layout::panes(workspace.root.as_ref().unwrap(),main_area) {
                                let Some(session)=sessions.get(&pane.pane) else {continue};
                                let report=capture.route(pane.pane.0,session.emulator.lock().unwrap().screen(),layout::viewport(pane.rect),event);
                                if let Some(bytes)=report {
                                    if matches!(event.kind,MouseEventKind::Down(_)){focused=Some(pane.pane);state.sidebar_focus=false;state.prefix=false;state.selection=None;dirty=true;}
                                    if session.write_tx.send(bytes).await.is_err(){state.notice=Some(pane_closed(&workspace,pane.pane));dirty=true;}
                                    continue 'events;
                                }
                            }
                        }
                        match event.kind {
                            MouseEventKind::Down(MouseButton::Left)=>{
                                state.selection=None; dirty=true;
                                if shell.sidebar.contains((event.column,event.row).into()) && (event.row==shell.sidebar.y || event.row==shell.sidebar.y+2) {
                                    state.sessions_expanded= !state.sessions_expanded; dirty=true;
                                }else if let Some(id)=sidebar::clicked_session(shell.sidebar,&workspace,&state,event.column,event.row) {
                                    focused=Some(id); state.follow_focus=true; state.prefix=false; state.sidebar_focus=false; dirty=true;
                                }else if mouse::focus_clicked_pane(event,workspace.root.as_ref().unwrap(),main_area,&mut focused) {
                                    state.follow_focus=true; state.prefix=false; state.sidebar_focus=false; dirty=true;
                                    if let Some(pane)=layout::panes(workspace.root.as_ref().unwrap(),main_area).into_iter().find(|pane|Some(pane.pane)==focused) {
                                        state.selection=mouse::TextSelection::start(layout::viewport(pane.rect),event);
                                    }
                                }
                            }
                            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)=>{
                                if let Some(selection)=&mut state.selection {selection.update(event);dirty=true;}
                            }
                            MouseEventKind::Down(MouseButton::Right)=>{
                                // Only terminal content can receive clipboard input; borders
                                // and the sidebar must never paste into a different pane.
                                if let Some(pane)=layout::panes(workspace.root.as_ref().unwrap(),main_area).into_iter()
                                    .find(|pane|layout::viewport(pane.rect).contains((event.column,event.row).into())) {
                                    if let Some(session)=sessions.get(&pane.pane) {
                                        match clipboard_click(state.selection,&session.emulator,event).await {
                                            Ok(bytes)=>{
                                                state.selection=None;
                                                state.notice=Some(if bytes.is_some(){"Pasted from clipboard"}else{"Copied to clipboard"}.into());
                                                if let Some(bytes)=bytes {
                                                    focused=Some(pane.pane);state.sidebar_focus=false;state.prefix=false;state.follow_focus=true;
                                                    if !bytes.is_empty() && session.write_tx.send(bytes).await.is_err(){state.notice=Some(pane_closed(&workspace,pane.pane));}
                                                }
                                            }
                                            Err(error)=>state.notice=Some(format!("Clipboard: {error}")),
                                        }
                                        dirty=true;
                                    }
                                }
                            }
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown=>{
                                state.selection=None; dirty=true;
                                let up=event.kind==MouseEventKind::ScrollUp;
                                if shell.sidebar.contains((event.column,event.row).into()) {
                                    state.sidebar_scroll=if up{state.sidebar_scroll.saturating_sub(3)}else{state.sidebar_scroll.saturating_add(3)};
                                    state.follow_focus=false; dirty=true;
                                }else{
                                    let mut target=focused;
                                    let click=crossterm::event::MouseEvent{kind:MouseEventKind::Down(MouseButton::Left),..event};
                                    if mouse::focus_clicked_pane(click,workspace.root.as_ref().unwrap(),main_area,&mut target) {
                                        if let Some(pane)=layout::panes(workspace.root.as_ref().unwrap(),main_area).into_iter().find(|pane|Some(pane.pane)==target) {
                                            if let Some(session)=sessions.get(&pane.pane) {if !scroll_wheel(session,event,layout::viewport(pane.rect)).await {state.notice=Some(pane_closed(&workspace,pane.pane));}dirty=true;}
                                        }
                                    }
                                }
                            }
                            _=>{}
                        }
                    }
                    Event::Key(key)=>{
                        state.selection=None;
                        if key.code == KeyCode::Char('q') && key.modifiers.contains(KeyModifiers::CONTROL) { break Ok(()); }
                        if let Some(overlay)=state.overlay {
                            match key.code {
                                KeyCode::Esc=>state.overlay=None,
                                KeyCode::Up if overlay==Overlay::Workspaces=>state.workspace_selection=state.workspace_selection.saturating_sub(1),
                                KeyCode::Down if overlay==Overlay::Workspaces=>state.workspace_selection=(state.workspace_selection+1).min(state.workspaces.len().saturating_sub(1)),
                                KeyCode::Enter if overlay==Overlay::Workspaces=>{
                                    if let Some(name)=state.workspaces.get(state.workspace_selection).cloned() {
                                        match restore_workspace(&store,name,&default_shell,cwd.clone()).await {
                                            Ok(new_workspace)=>{
                                                for (_,session) in sessions.drain() {let _=session.detach().await;}
                                                last_sizes.clear(); workspace=new_workspace; focused=workspace.panes.first().map(|pane|pane.id);
                                                state.notice=sync_layout(workspace.root.as_ref().unwrap(),main_area,&mut sessions,&mut last_sizes,redraw_tx.clone()).await;
                                                remember_live(&store,&workspace).await;
                                                state.sidebar_scroll=0;state.follow_focus=true;state.overlay=None;
                                            }
                                            Err(error)=>state.notice=Some(format!("Workspace: {error}")),
                                        }
                                    }
                                }
                                _=>{}
                            }
                            dirty=true; continue;
                        }
                        if state.sidebar_focus && !state.prefix && !key.modifiers.contains(KeyModifiers::CONTROL) {
                            match key.code {
                                KeyCode::Up=>focus_session(&workspace,&mut focused,false),
                                KeyCode::Down=>focus_session(&workspace,&mut focused,true),
                                KeyCode::Left=>state.sessions_expanded=false,
                                KeyCode::Right=>state.sessions_expanded=true,
                                KeyCode::Enter|KeyCode::Esc=>state.sidebar_focus=false,
                                _=>{}
                            }
                            state.follow_focus=true;dirty=true;continue;
                        }
                        let action=keymap::translate(key,state.prefix);
                        state.prefix=matches!(action,Some(Action::EnterPrefix));
                        match action {
                            Some(Action::Bytes(mut bytes))=>{
                                if let Some((id,session))=focused.and_then(|id|sessions.get(&id).map(|session|(id,session))) {
                                    keymap::prepare_input(&mut session.emulator.lock().unwrap(), &mut bytes);
                                    if session.write_tx.send(bytes).await.is_err(){state.notice=Some(pane_closed(&workspace,id));}
                                }
                            }
                            Some(Action::Detach)=>break Ok(()),
                            Some(Action::SplitVertical)|Some(Action::SplitHorizontal)=>{
                                let direction=if matches!(action,Some(Action::SplitVertical)){SplitDirection::Vertical}else{SplitDirection::Horizontal};
                                match do_split(&mut workspace,direction,main_area,&mut sessions,&mut last_sizes,&mut focused,redraw_tx.clone(),&default_shell,cwd.clone()).await {
                                    Ok(notice)=>{state.notice=notice;remember_live(&store,&workspace).await;}
                                    Err(error)=>state.notice=Some(format!("Split: {error}")),
                                }
                                state.follow_focus=true;
                            }
                            Some(Action::ClosePane)=>{
                                match do_close(&mut workspace,main_area,&mut sessions,&mut last_sizes,&mut focused,redraw_tx.clone()).await {
                                    Ok(true)=>{let _=store.clear_live(&workspace.name);break Ok(());}
                                    Ok(false)=>{state.notice=None;remember_live(&store,&workspace).await;}
                                    Err(error)=>state.notice=Some(format!("Close: {error}")),
                                }
                                state.follow_focus=true;
                            }
                            Some(Action::FocusNext)=>{focus_next(&workspace,&mut focused);state.follow_focus=true;}
                            Some(Action::FocusPrevious)=>{focus_previous(&workspace,&mut focused);state.follow_focus=true;}
                            Some(Action::ScrollPage(direction))=>{
                                if let Some(session)=focused.and_then(|id|sessions.get(&id)) {scroll_page(&mut session.emulator.lock().unwrap(),direction);}
                            }
                            Some(Action::ScrollTop)=>{if let Some(session)=focused.and_then(|id|sessions.get(&id)) {session.emulator.lock().unwrap().scroll(isize::MAX);}}
                            Some(Action::ScrollBottom)=>{if let Some(session)=focused.and_then(|id|sessions.get(&id)) {session.emulator.lock().unwrap().scroll(isize::MIN);}}
                            Some(Action::ToggleSidebar)=>{
                                state.sidebar_visible= !state.sidebar_visible;
                                main_area=layout::shell(terminal_area,state.sidebar_visible).panes;
                                if let Some(notice)=sync_layout(workspace.root.as_ref().unwrap(),main_area,&mut sessions,&mut last_sizes,redraw_tx.clone()).await {state.notice=Some(notice);}
                            }
                            Some(Action::SidebarFocus)=>{state.sidebar_focus= !state.sidebar_focus;state.follow_focus=true;}
                            Some(Action::Help)=>state.overlay=Some(Overlay::Help),
                            Some(Action::Config)=>state.overlay=Some(Overlay::Config),
                            Some(Action::Workspaces)=>{
                                match tokio::task::spawn_blocking(||TomlSessionStore::new()?.list()).await {
                                    Ok(Ok(names))=>{state.workspaces=names;state.workspace_selection=0;state.overlay=Some(Overlay::Workspaces);}
                                    _=>state.notice=Some("Could not read saved workspaces".into()),
                                }
                            }
                            Some(Action::SaveWorkspace)=>match store.save(&workspace) {Ok(())=>state.notice=Some("Workspace saved".into()),Err(error)=>state.notice=Some(format!("Save: {error}"))},
                            Some(Action::EnterPrefix)|None=>{}
                        }
                        dirty=true;
                    }
                    _=>{}
                }
            }
            // Keep one output notification pending until the next frame.
            // Draining while already dirty wakes this loop for every chunk
            // from every streaming pane without changing what gets drawn.
            Some(id)=redraw_rx.recv(),if !dirty=>{
                if focused==Some(PaneId(id)){dirty=true;}
                else {background_pending=true;}
            }
            _=tokio::time::sleep_until(inactive_frame),if background_pending && !dirty=>dirty=true,
            Ok(())=git.receiver.changed()=>{state.git=git.receiver.borrow().clone();dirty=true;}
            Ok(())=pane_monitor.receiver.changed()=>{
                use daemon_client::PaneSnapshot;
                let (statuses,connection)=match pane_monitor.receiver.borrow().clone() {
                    PaneSnapshot::Connected(panes)=>(panes.into_iter().map(|pane|(PaneId(pane.id),PaneStatus{running:pane.running,agent:pane.agent_kind})).collect(),Connection::Connected),
                    PaneSnapshot::Connecting=>(state.statuses.clone(),Connection::Connecting),
                    PaneSnapshot::Disconnected=>(state.statuses.keys().map(|id|(*id,PaneStatus{running:None,agent:None})).collect(),Connection::Disconnected),
                };
                if state.statuses!=statuses || state.connection!=connection{state.statuses=statuses;state.connection=connection;dirty=true;}
            }
            _=tokio::time::sleep_until(next_frame),if dirty=>{
                background_pending=false;
                let _=redraw_rx.try_recv();
                inactive_frame=tokio::time::Instant::now()+std::time::Duration::from_millis(80);
                dirty=sessions.values().any(|s|s.emulator.lock().unwrap().frozen());
                draw(&mut terminal,&workspace,&mut sessions,focused,&mut state)?;
                next_frame=tokio::time::Instant::now()+std::time::Duration::from_millis(16);
            }
        }
    };
    if result.is_ok() {
        for (_, session) in sessions {
            match session.detach().await {
                // Only undelivered input is worth reporting; panes that have
                // already exited have a closed pipe.
                Err(error) if error.kind() == io::ErrorKind::TimedOut => return Err(error),
                _ => {}
            }
        }
    }
    result
}

fn pane_closed(workspace: &Workspace, id: PaneId) -> String {
    format!(
        "Pane {} has exited; Ctrl B then x closes it",
        crate::ui::pane_number(workspace, id)
    )
}

/// Records which panes are in use so the next `open` can return to them.
/// Failing to do so costs only that convenience.
async fn remember_live(store: &TomlSessionStore, workspace: &Workspace) {
    if let Ok(Some(instance_id)) = daemon_client::instance_id().await {
        let _ = store.save_live(&LiveWorkspace {
            instance_id,
            workspace: workspace.clone(),
        });
    }
}

/// The still-running part of a previously open workspace, if there is any.
async fn resume_live(store: &TomlSessionStore, name: &str) -> Option<Workspace> {
    let live = store.load_live(name)?;
    if daemon_client::instance_id().await.ok()?.as_ref() != Some(&live.instance_id) {
        return None;
    }
    let running: Vec<_> = daemon_client::list_panes()
        .await
        .ok()?
        .into_iter()
        .filter(|pane| pane.running != Some(false))
        .map(|pane| PaneId(pane.id))
        .collect();
    keep_panes(live.workspace, &running)
}

fn keep_panes(mut workspace: Workspace, running: &[PaneId]) -> Option<Workspace> {
    let mut root = workspace.root.take()?;
    for id in split_tree::leaves(&root) {
        if !running.contains(&id) {
            match split_tree::remove_leaf(&root, id) {
                split_tree::RemoveOutcome::Removed(rest) => root = rest,
                split_tree::RemoveOutcome::Empty => return None,
                split_tree::RemoveOutcome::NotFound => {}
            }
        }
    }
    workspace.panes.retain(|pane| running.contains(&pane.id));
    workspace.root = Some(root);
    Some(workspace)
}

async fn restore_workspace(
    store: &TomlSessionStore,
    name: String,
    default_shell: &str,
    cwd: Option<String>,
) -> io::Result<Workspace> {
    if let Some(workspace) = resume_live(store, &name).await {
        return Ok(workspace);
    }
    let mut workspace = match store.load(&name) {
        Ok(workspace) => workspace,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Workspace::new(name),
        Err(error) => return Err(error),
    };
    if let Some(root) = workspace.root.clone() {
        let mut map = HashMap::new();
        let mut records = Vec::new();
        for old_id in split_tree::leaves(&root) {
            let shell = workspace
                .shell_for(old_id)
                .unwrap_or(default_shell)
                .to_owned();
            let id = match daemon_client::spawn_pane(&shell, 80, 24, cwd.clone()).await {
                Ok(id) => PaneId(id),
                Err(error) => {
                    // Do not leave a half-restored workspace running unseen.
                    for PaneRecord { id, .. } in &records {
                        let _ = daemon_client::kill_pane(id.0).await;
                    }
                    return Err(io::Error::new(error.kind(), format!("{shell}: {error}")));
                }
            };
            map.insert(old_id, id);
            records.push(PaneRecord { id, shell });
        }
        workspace.root = Some(remap_ids(&root, &map));
        workspace.panes = records;
    } else {
        let id = PaneId(daemon_client::spawn_pane(default_shell, 80, 24, cwd).await?);
        workspace.root = Some(SplitNode::Leaf(id));
        workspace.panes = vec![PaneRecord {
            id,
            shell: default_shell.to_owned(),
        }];
    }
    Ok(workspace)
}
fn remap_ids(node: &SplitNode, map: &HashMap<PaneId, PaneId>) -> SplitNode {
    match node {
        SplitNode::Leaf(id) => SplitNode::Leaf(*map.get(id).unwrap_or(id)),
        SplitNode::Split {
            direction,
            ratio_percent,
            first,
            second,
        } => SplitNode::Split {
            direction: *direction,
            ratio_percent: *ratio_percent,
            first: Box::new(remap_ids(first, map)),
            second: Box::new(remap_ids(second, map)),
        },
    }
}

/// Attaches any pane in the layout that isn't attached yet, and resizes
/// (daemon-side PTY + local emulator) any pane whose rect changed since
/// the last call. One unavailable pane must not take down the others, so
/// problems are returned as a message to show.
async fn sync_layout(
    root: &SplitNode,
    main_area: CoreRect,
    sessions: &mut HashMap<PaneId, PaneSession>,
    last_sizes: &mut HashMap<PaneId, (u16, u16)>,
    redraw_tx: mpsc::Sender<u64>,
) -> Option<String> {
    let mut notice = None;
    for pane_rect in crate::ui::layout::panes(root, main_area) {
        let Some(inner) = crate::ui::layout::pty_size(pane_rect.rect) else {
            continue;
        };
        if let Some(session) = sessions.get(&pane_rect.pane) {
            if last_sizes.get(&pane_rect.pane) != Some(&inner) {
                // Before the request, so ConPTY's repaint meets the new size.
                session.emulator.lock().unwrap().set_size(inner.1, inner.0);
                if let Err(error) =
                    daemon_client::resize_pane(pane_rect.pane.0, inner.0, inner.1).await
                {
                    if daemon_client::is_connection_error(&error) {
                        return Some(format!("Daemon: {error}"));
                    }
                }
                last_sizes.insert(pane_rect.pane, inner);
            }
        } else {
            let _ = daemon_client::resize_pane(pane_rect.pane.0, inner.0, inner.1).await;
            let session =
                match pane_session::attach(pane_rect.pane.0, inner.0, inner.1, redraw_tx.clone())
                    .await
                {
                    Ok(session) => session,
                    Err(error) if daemon_client::is_connection_error(&error) => {
                        return Some(format!("Daemon: {error}"));
                    }
                    Err(error) => {
                        notice = Some(format!("Pane {}: {error}", pane_rect.pane.0));
                        continue;
                    }
                };
            sessions.insert(pane_rect.pane, session);
            last_sizes.insert(pane_rect.pane, inner);
        }
    }
    notice
}

// Preserve the existing orchestration boundary rather than hide mutable
// workspace/session/focus state in a larger abstraction for a lint.
#[allow(clippy::too_many_arguments)]
async fn do_split(
    workspace: &mut Workspace,
    direction: SplitDirection,
    main_area: CoreRect,
    sessions: &mut HashMap<PaneId, PaneSession>,
    last_sizes: &mut HashMap<PaneId, (u16, u16)>,
    focused: &mut Option<PaneId>,
    redraw_tx: mpsc::Sender<u64>,
    shell: &str,
    cwd: Option<String>,
) -> io::Result<Option<String>> {
    let Some(target) = *focused else {
        return Ok(None);
    };
    let Some(root) = workspace.root.clone() else {
        return Ok(None);
    };
    let new_daemon_id = daemon_client::spawn_pane(shell, 80, 24, cwd).await?;
    let new_id = PaneId(new_daemon_id);

    let Some(new_root) = split_tree::split_leaf(&root, target, new_id, direction, 50) else {
        let _ = daemon_client::kill_pane(new_daemon_id).await;
        return Ok(None);
    };

    workspace.root = Some(new_root);
    workspace.panes.push(PaneRecord {
        id: new_id,
        shell: shell.to_owned(),
    });
    let notice = sync_layout(
        workspace.root.as_ref().unwrap(),
        main_area,
        sessions,
        last_sizes,
        redraw_tx,
    )
    .await;
    *focused = Some(new_id);
    Ok(notice)
}

/// Returns `Ok(true)` if closing left the workspace empty (caller should
/// stop the session).
async fn do_close(
    workspace: &mut Workspace,
    main_area: CoreRect,
    sessions: &mut HashMap<PaneId, PaneSession>,
    last_sizes: &mut HashMap<PaneId, (u16, u16)>,
    focused: &mut Option<PaneId>,
    redraw_tx: mpsc::Sender<u64>,
) -> io::Result<bool> {
    let Some(target) = *focused else {
        return Ok(false);
    };
    let Some(root) = workspace.root.clone() else {
        return Ok(true);
    };

    match daemon_client::kill_pane(target.0).await {
        // Already gone, for example stopped by another client.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => result?,
    }
    sessions.remove(&target);
    last_sizes.remove(&target);
    workspace.panes.retain(|record| record.id != target);

    match split_tree::remove_leaf(&root, target) {
        split_tree::RemoveOutcome::Empty => {
            workspace.root = None;
            *focused = None;
            Ok(true)
        }
        split_tree::RemoveOutcome::Removed(new_root) => {
            workspace.root = Some(new_root);
            *focused = split_tree::leaves(workspace.root.as_ref().unwrap())
                .first()
                .copied();
            sync_layout(
                workspace.root.as_ref().unwrap(),
                main_area,
                sessions,
                last_sizes,
                redraw_tx,
            )
            .await;
            Ok(false)
        }
        split_tree::RemoveOutcome::NotFound => Ok(false),
    }
}

fn scroll_page(emulator: &mut Emulator, direction: isize) {
    let rows = isize::try_from(emulator.screen().size().0.saturating_sub(1).max(1)).unwrap();
    emulator.scroll(direction * rows);
}

/// Returns false when the child wants the event but its input is closed.
async fn scroll_wheel(
    session: &PaneSession,
    event: crossterm::event::MouseEvent,
    viewport: ratatui::layout::Rect,
) -> bool {
    if !viewport.contains((event.column, event.row).into()) {
        return true;
    }
    let bytes = session.emulator.lock().unwrap().wheel(
        event.kind == MouseEventKind::ScrollUp,
        event.column - viewport.x,
        event.row - viewport.y,
        event
            .modifiers
            .contains(crossterm::event::KeyModifiers::SHIFT),
    );
    match bytes {
        Some(bytes) => session.write_tx.send(bytes).await.is_ok(),
        None => true,
    }
}

fn focus_next(workspace: &Workspace, focused: &mut Option<PaneId>) {
    let Some(root) = &workspace.root else {
        *focused = None;
        return;
    };
    let ids = split_tree::leaves(root);
    if ids.is_empty() {
        *focused = None;
        return;
    }
    let current_idx = focused
        .and_then(|f| ids.iter().position(|id| *id == f))
        .unwrap_or(0);
    *focused = Some(ids[(current_idx + 1) % ids.len()]);
}

fn focus_session(workspace: &Workspace, focused: &mut Option<PaneId>, next: bool) {
    let count = workspace.panes.len();
    if count == 0 {
        return;
    }
    let index = workspace
        .panes
        .iter()
        .position(|pane| Some(pane.id) == *focused)
        .unwrap_or(0);
    let index = if next {
        (index + 1) % count
    } else {
        (index + count - 1) % count
    };
    *focused = Some(workspace.panes[index].id);
}
fn focus_previous(workspace: &Workspace, focused: &mut Option<PaneId>) {
    let Some(root) = &workspace.root else {
        return;
    };
    let ids = split_tree::leaves(root);
    if ids.is_empty() {
        return;
    }
    let current = focused
        .and_then(|id| ids.iter().position(|other| *other == id))
        .unwrap_or(0);
    *focused = Some(ids[(current + ids.len() - 1) % ids.len()]);
}

fn draw(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    workspace: &Workspace,
    sessions: &mut HashMap<PaneId, PaneSession>,
    focused: Option<PaneId>,
    state: &mut crate::ui::UiState,
) -> io::Result<()> {
    terminal.draw(|frame| {
        crate::ui::render(frame, workspace, focused, state, |frame, pane, theme| {
            if let Some(session) = sessions.get_mut(&pane.pane) {
                let emulator = session.emulator.lock().unwrap();
                let screen = emulator.display();
                let shell = workspace.shell_for(pane.pane).unwrap_or(DEFAULT_SHELL);
                let title = format!(
                    " {} {}{} ",
                    crate::ui::pane_number(workspace, pane.pane),
                    if screen.scrollback() > 0 {
                        format!("[SCROLL +{}] ", screen.scrollback())
                    } else {
                        String::new()
                    },
                    crate::ui::shell_label(shell)
                );
                let selected = focused == Some(pane.pane);
                pane_view::draw_chrome(frame, pane.rect, &title, selected, theme);
                session.cache.render(
                    &emulator,
                    screen,
                    theme,
                    crate::ui::layout::viewport(pane.rect),
                    frame.buffer_mut(),
                );
                if selected && screen.scrollback() == 0 {
                    if let Some((col, row)) = pane_view::cursor_position(screen) {
                        let inner = crate::ui::layout::viewport(pane.rect);
                        if col < inner.width && row < inner.height {
                            frame.set_cursor_position(Position {
                                x: inner.x + col,
                                y: inner.y + row,
                            });
                        }
                    }
                }
            }
        });
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resuming_keeps_running_panes_and_collapses_exited_ones() {
        let pane = |id| PaneRecord {
            id: PaneId(id),
            shell: "cmd.exe".into(),
        };
        let split = |first, second| SplitNode::Split {
            direction: SplitDirection::Vertical,
            ratio_percent: 50,
            first: Box::new(first),
            second: Box::new(second),
        };
        let leaf = |id| SplitNode::Leaf(PaneId(id));
        let workspace = Workspace {
            name: "work".into(),
            root: Some(split(leaf(1), split(leaf(2), leaf(3)))),
            panes: vec![pane(1), pane(2), pane(3)],
        };
        let kept = keep_panes(workspace.clone(), &[PaneId(1), PaneId(3), PaneId(9)]).unwrap();
        assert_eq!(kept.root, Some(split(leaf(1), leaf(3))));
        assert_eq!(kept.panes, vec![pane(1), pane(3)]);
        assert_eq!(
            keep_panes(workspace.clone(), &[PaneId(1), PaneId(2), PaneId(3)]),
            Some(workspace.clone())
        );
        assert_eq!(keep_panes(workspace, &[PaneId(9)]), None);
    }
}
