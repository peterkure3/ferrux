use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use ferrux_core::domain::workspace::{PaneId, SplitNode};
use ferrux_core::layout::split_tree::Rect;
use ratatui::{buffer::Buffer, layout::Position, style::Modifier};

/// Match drag/release to the original application, even across split edges.
#[derive(Default)]
pub struct Capture {
    owners: [Option<u64>; 3],
}

fn number(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

impl Capture {
    pub fn route(
        &mut self,
        id: u64,
        screen: &ferrux_term::vt100::Screen,
        area: ratatui::layout::Rect,
        mut event: MouseEvent,
    ) -> Option<Vec<u8>> {
        match event.kind {
            MouseEventKind::Drag(b) | MouseEventKind::Up(b) => {
                let owner = &mut self.owners[number(b) as usize];
                if *owner != Some(id) || area.is_empty() {
                    return None;
                }
                if matches!(event.kind, MouseEventKind::Up(_)) {
                    *owner = None;
                }
                use ferrux_term::vt100::MouseProtocolEncoding as Encoding;
                let max_offset = match screen.mouse_protocol_encoding() {
                    Encoding::Default => 222,
                    Encoding::Utf8 => 2014,
                    Encoding::Sgr => u16::MAX,
                };
                event.column = event.column.clamp(
                    area.x,
                    (area.right() - 1).min(area.x.saturating_add(max_offset)),
                );
                event.row = event.row.clamp(
                    area.y,
                    (area.bottom() - 1).min(area.y.saturating_add(max_offset)),
                );
                event
                    .modifiers
                    .remove(crossterm::event::KeyModifiers::SHIFT);
            }
            MouseEventKind::Down(b) => {
                if !area.contains((event.column, event.row).into()) {
                    return None;
                }
                let bytes = report(screen, area, event);
                self.owners[number(b) as usize] = bytes.as_ref().map(|_| id);
                return bytes;
            }
            _ => {}
        }
        report(screen, area, event)
    }
}

/// Shift reserves the local selection and clipboard gestures.
pub fn report(
    screen: &ferrux_term::vt100::Screen,
    area: ratatui::layout::Rect,
    event: MouseEvent,
) -> Option<Vec<u8>> {
    use crossterm::event::KeyModifiers;
    use ferrux_term::vt100::{MouseProtocolEncoding as Encoding, MouseProtocolMode as Mode};
    let mode = screen.mouse_protocol_mode();
    if mode == Mode::None
        || (screen.scrollback() != 0 && !matches!(event.kind, MouseEventKind::Up(_)))
        || event.modifiers.contains(KeyModifiers::SHIFT)
        || !area.contains((event.column, event.row).into())
    {
        return None;
    }
    let (button, motion, release) = match event.kind {
        MouseEventKind::Down(b) => (number(b), false, false),
        MouseEventKind::Up(b) if mode != Mode::Press => (number(b), false, true),
        MouseEventKind::Drag(b) if matches!(mode, Mode::ButtonMotion | Mode::AnyMotion) => {
            (number(b), true, false)
        }
        MouseEventKind::Moved if mode == Mode::AnyMotion => (3, true, false),
        _ => return None,
    };
    let x = event.column - area.x + 1;
    let y = event.row - area.y + 1;

    let flags = 32 * u8::from(motion)
        + 8 * u8::from(event.modifiers.contains(KeyModifiers::ALT))
        + 16 * u8::from(event.modifiers.contains(KeyModifiers::CONTROL));
    match screen.mouse_protocol_encoding() {
        Encoding::Sgr => Some(
            format!(
                "\x1b[<{};{x};{y}{}",
                button + flags,
                if release { 'm' } else { 'M' }
            )
            .into_bytes(),
        ),
        Encoding::Utf8 if x <= 2015 && y <= 2015 => {
            let mut result = b"\x1b[M".to_vec();
            for code in [u16::from(flags + if release { 3 } else { button }), x, y] {
                let c = char::from_u32(u32::from(code) + 32)?;
                result.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            Some(result)
        }
        Encoding::Default if x <= 223 && y <= 223 => Some(vec![
            27,
            b'[',
            b'M',
            32 + flags + if release { 3 } else { button },
            32 + x as u8,
            32 + y as u8,
        ]),
        _ => None,
    }
}

#[test]
fn sgr_coordinates_and_override() {
    let mut t = ferrux_term::Emulator::new(10, 20, 0);
    t.process(b"\x1b[?1002;1006h");
    let area = ratatui::layout::Rect::new(10, 3, 20, 10);
    let mut event = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: 11,
        row: 3,
        modifiers: crossterm::event::KeyModifiers::empty(),
    };
    assert_eq!(report(t.screen(), area, event).unwrap(), b"\x1b[<32;2;1M");
    event.kind = MouseEventKind::Up(MouseButton::Left);
    assert_eq!(report(t.screen(), area, event).unwrap(), b"\x1b[<0;2;1m");
    event.modifiers = crossterm::event::KeyModifiers::SHIFT;
    assert!(report(t.screen(), area, event).is_none());
    event.modifiers = crossterm::event::KeyModifiers::empty();
    event.column = 9;
    assert!(report(t.screen(), area, event).is_none());
}

#[test]
fn capture_crosses_edges() {
    let mut t = ferrux_term::Emulator::new(5, 5, 0);
    t.process(b"\x1b[?1003;1006h");
    let rect = ratatui::layout::Rect::new(1, 1, 5, 5);
    let mut capture = Capture::default();
    let mut e = MouseEvent {
        column: 2,
        row: 2,
        kind: MouseEventKind::Moved,
        modifiers: crossterm::event::KeyModifiers::empty(),
    };
    assert_eq!(
        capture.route(1, t.screen(), rect, e).unwrap(),
        b"\x1b[<35;2;2M"
    );
    e.kind = MouseEventKind::Down(MouseButton::Left);
    assert!(capture.route(1, t.screen(), rect, e).is_some());
    e.kind = MouseEventKind::Up(MouseButton::Left);
    e.column = 9;
    assert!(capture.route(2, t.screen(), rect, e).is_none());
    assert_eq!(
        capture.route(1, t.screen(), rect, e).unwrap(),
        b"\x1b[<0;5;2m"
    );
}

#[test]
fn release_after_scrolling_in_legacy_mode() {
    let mut t = ferrux_term::Emulator::new(2, 300, 5);
    t.process(b"\r\n\r\n\x1b[?1000h");
    let mut capture = Capture::default();
    let area = ratatui::layout::Rect::new(0, 0, 300, 2);
    let mut e = MouseEvent {
        column: 1,
        row: 0,
        kind: MouseEventKind::Down(MouseButton::Left),
        modifiers: crossterm::event::KeyModifiers::empty(),
    };
    assert!(capture.route(1, t.screen(), area, e).is_some());
    t.scroll(1);
    e.kind = MouseEventKind::Up(MouseButton::Left);
    e.column = 280;
    assert_eq!(
        capture.route(1, t.screen(), area, e).unwrap(),
        [27, 91, 77, 35, 255, 33]
    );
}

/// A selection is confined to the terminal viewport where the drag began.
/// Coordinates refer to the currently displayed grid (including scrollback).
#[derive(Clone, Copy, Debug)]
pub struct TextSelection {
    area: ratatui::layout::Rect,
    anchor: Position,
    end: Position,
    dragging: bool,
    extended: bool,
}

impl TextSelection {
    fn bounds(&self) -> (Position, Position) {
        if (self.anchor.y, self.anchor.x) <= (self.end.y, self.end.x) {
            (self.anchor, self.end)
        } else {
            (self.end, self.anchor)
        }
    }

    pub fn contains(&self, column: u16, row: u16) -> bool {
        let (start, end) = self.bounds();
        self.extended
            && self.area.contains((column, row).into())
            && (row, column) >= (start.y, start.x)
            && (row, column) <= (end.y, end.x)
    }

    /// Read logical text from the emulator, omitting chrome, ANSI and soft wraps.
    pub fn text(&self, screen: &ferrux_term::vt100::Screen) -> String {
        let (start, end) = self.bounds();
        if !self.extended {
            return String::new();
        }
        screen.contents_between(
            start.y - self.area.y,
            start.x - self.area.x,
            end.y - self.area.y,
            end.x - self.area.x + 1,
        )
    }

    pub fn start(area: ratatui::layout::Rect, event: MouseEvent) -> Option<Self> {
        let anchor = Position::new(event.column, event.row);
        area.contains(anchor).then_some(Self {
            area,
            anchor,
            end: anchor,
            dragging: true,
            extended: false,
        })
    }

    pub fn update(&mut self, event: MouseEvent) {
        if !self.dragging {
            return;
        }
        if matches!(
            event.kind,
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
        ) {
            self.end = Position::new(
                event.column.clamp(self.area.x, self.area.right() - 1),
                event.row.clamp(self.area.y, self.area.bottom() - 1),
            );
            self.extended |= self.end != self.anchor;
            if event.kind == MouseEventKind::Up(MouseButton::Left) {
                self.dragging = false;
            }
        }
    }

    pub fn highlight(&self, buffer: &mut Buffer) {
        if !self.extended {
            return;
        }
        let (start, end) = self.bounds();
        let visible = self.area.intersection(buffer.area);
        for y in visible.top()..visible.bottom() {
            for x in visible.left()..visible.right() {
                if (y, x) >= (start.y, start.x) && (y, x) <= (end.y, end.x) {
                    // Toggle inverse so already-inverted child text also changes,
                    // while preserving ANSI colors and other text attributes.
                    let cell = &mut buffer[(x, y)];
                    cell.modifier.toggle(Modifier::REVERSED);
                }
            }
        }
    }
}

/// Ignore hover and unused buttons, but retain the full left-drag lifecycle.
pub fn captures_event(kind: MouseEventKind) -> bool {
    matches!(
        kind,
        MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::Drag(MouseButton::Left)
            | MouseEventKind::Up(MouseButton::Left)
            | MouseEventKind::Down(MouseButton::Right)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
    )
}

/// Select the clicked pane using the same outer rectangles as rendering.
/// Borders belong to their pane; sidebar/footer clicks leave focus alone.
/// Returns true for a valid selection, including clicking the current pane.
pub fn focus_clicked_pane(
    event: MouseEvent,
    root: &SplitNode,
    area: Rect,
    focused: &mut Option<PaneId>,
) -> bool {
    if event.kind != MouseEventKind::Down(MouseButton::Left) {
        return false;
    }
    let x = u32::from(event.column);
    let y = u32::from(event.row);
    for pane in crate::ui::layout::panes(root, area).into_iter().rev() {
        let rect = pane.rect;
        if x >= u32::from(rect.x)
            && x < u32::from(rect.x) + u32::from(rect.width)
            && y >= u32::from(rect.y)
            && y < u32::from(rect.y) + u32::from(rect.height)
        {
            *focused = Some(pane.pane);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use ferrux_core::domain::workspace::SplitDirection;

    fn tree() -> SplitNode {
        SplitNode::Split {
            direction: SplitDirection::Vertical,
            ratio_percent: 50,
            first: Box::new(SplitNode::Leaf(PaneId(1))),
            second: Box::new(SplitNode::Split {
                direction: SplitDirection::Horizontal,
                ratio_percent: 50,
                first: Box::new(SplitNode::Leaf(PaneId(2))),
                second: Box::new(SplitNode::Leaf(PaneId(3))),
            }),
        }
    }

    fn area() -> Rect {
        Rect {
            x: 22,
            y: 0,
            width: 100,
            height: 40,
        }
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn captures_drag_and_release_but_not_hover() {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::ScrollUp,
            MouseEventKind::ScrollDown,
            MouseEventKind::Down(MouseButton::Right),
        ] {
            assert!(captures_event(kind));
        }
        assert!(!captures_event(MouseEventKind::Moved));
        assert!(!captures_event(MouseEventKind::Drag(MouseButton::Right)));
    }

    #[test]
    fn copied_text_uses_terminal_cells_and_logical_lines_in_both_directions() {
        use ferrux_term::Emulator;
        let area = ratatui::layout::Rect::new(30, 3, 12, 4);
        let mut emulator = Emulator::new(4, 12, 10);
        emulator.process("\x1b[31m界e\u{301} first\x1b[0m\r\nsecond".as_bytes());
        for (start, end) in [((30, 3), (35, 4)), ((35, 4), (30, 3))] {
            let mut selection = TextSelection::start(area, click(start.0, start.1)).unwrap();
            selection.update(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                ..click(end.0, end.1)
            });
            assert_eq!(
                selection.text(emulator.screen()),
                "界e\u{301} first\nsecond"
            );
            assert!(selection.contains(30, 3));
            assert!(selection.contains(35, 4));
            assert!(!selection.contains(36, 4));
            assert!(!selection.contains(29, 4));
        }
        let mut emulator = Emulator::new(4, 12, 10);
        emulator.process(b"abcdefghijklmnop");
        let mut selection = TextSelection::start(area, click(30, 3)).unwrap();
        selection.update(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            ..click(33, 4)
        });
        assert_eq!(selection.text(emulator.screen()), "abcdefghijklmnop");
        emulator.process(b"\r\nextra1\r\nextra2\r\nextra3");
        emulator.scroll(isize::MAX);
        assert_eq!(selection.text(emulator.screen()), "abcdefghijklmnop");
    }

    #[test]
    fn drag_highlights_linear_text_in_either_direction_and_survives_release() {
        use ratatui::{layout::Rect, style::Color};
        let area = Rect::new(3, 2, 5, 3);
        for (start, end) in [((5, 2), (4, 4)), ((4, 4), (5, 2))] {
            let mut selection = TextSelection::start(area, click(start.0, start.1)).unwrap();
            selection.update(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                ..click(end.0, end.1)
            });
            selection.update(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                ..click(end.0, end.1)
            });
            // A stray drag after release cannot alter a completed selection.
            selection.update(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                ..click(7, 4)
            });
            let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 7));
            buffer[(6, 3)].set_symbol("X").set_fg(Color::Red);
            buffer[(7, 3)].modifier = Modifier::BOLD | Modifier::REVERSED;
            selection.highlight(&mut buffer);
            for y in 0..7 {
                for x in 0..12 {
                    if (x, y) == (7, 3) {
                        continue;
                    }
                    let expected =
                        area.contains((x, y).into()) && (y, x) >= (2, 5) && (y, x) <= (4, 4);
                    assert_eq!(
                        buffer[(x, y)].modifier.contains(Modifier::REVERSED),
                        expected,
                        "{x},{y}"
                    );
                }
            }
            assert_eq!(buffer[(6, 3)].symbol(), "X");
            assert_eq!(buffer[(6, 3)].fg, Color::Red);
            assert_eq!(buffer[(7, 3)].modifier, Modifier::BOLD);
        }
    }

    #[test]
    fn click_alone_does_not_highlight_and_drag_is_clamped_to_viewport() {
        use ratatui::layout::Rect;
        let area = Rect::new(3, 2, 5, 3);
        assert!(TextSelection::start(area, click(2, 2)).is_none());
        assert!(TextSelection::start(Rect::new(0, 0, 0, 0), click(0, 0)).is_none());
        let mut selection = TextSelection::start(area, click(3, 2)).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 7));
        selection.highlight(&mut buffer);
        assert!(buffer.content.iter().all(|cell| cell.modifier.is_empty()));
        selection.update(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            ..click(u16::MAX, u16::MAX)
        });
        selection.highlight(&mut buffer);
        for y in 0..7 {
            for x in 0..12 {
                assert_eq!(
                    buffer[(x, y)].modifier.contains(Modifier::REVERSED),
                    area.contains((x, y).into())
                );
            }
        }
        // Drawing into a cropped destination must also stay in bounds.
        selection.highlight(&mut Buffer::empty(Rect::new(5, 3, 1, 1)));
    }

    #[test]
    fn selects_nested_panes_including_borders_and_shared_edges() {
        let mut focused = Some(PaneId(1));
        for (x, y, id) in [
            (72, 0, 2),
            (121, 19, 2),
            (72, 20, 3),
            (121, 39, 3),
            (71, 20, 1),
            (22, 0, 1),
        ] {
            assert!(focus_clicked_pane(
                click(x, y),
                &tree(),
                area(),
                &mut focused
            ));
            assert_eq!(focused, Some(PaneId(id)));
        }
    }

    #[test]
    fn ignores_sidebar_footer_and_positions_outside_layout() {
        let mut focused = Some(PaneId(2));
        for (x, y) in [(0, 0), (21, 5), (30, 40), (122, 0), (u16::MAX, u16::MAX)] {
            assert!(!focus_clicked_pane(
                click(x, y),
                &tree(),
                area(),
                &mut focused
            ));
            assert_eq!(focused, Some(PaneId(2)));
        }
    }

    #[test]
    fn ignores_hover_drag_release_wheel_and_other_buttons() {
        let mut focused = Some(PaneId(1));
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::ScrollDown,
            MouseEventKind::Down(MouseButton::Right),
            MouseEventKind::Down(MouseButton::Middle),
        ] {
            let mut event = click(80, 30);
            event.kind = kind;
            assert!(!focus_clicked_pane(event, &tree(), area(), &mut focused));
            assert_eq!(focused, Some(PaneId(1)));
        }
    }

    #[test]
    fn uses_current_layout_after_resize_and_pane_removal() {
        let mut focused = None;
        let resized = Rect {
            width: 40,
            height: 10,
            ..area()
        };
        assert!(focus_clicked_pane(
            click(45, 8),
            &tree(),
            resized,
            &mut focused
        ));
        assert_eq!(focused, Some(PaneId(3)));
        let root = SplitNode::Leaf(PaneId(1));
        assert!(focus_clicked_pane(
            click(45, 8),
            &root,
            resized,
            &mut focused
        ));
        assert_eq!(focused, Some(PaneId(1)));
        assert!(!focus_clicked_pane(
            click(80, 30),
            &root,
            resized,
            &mut focused
        ));
    }

    #[test]
    fn zero_sized_panes_cannot_capture_clicks() {
        let mut focused = None;
        for area in [
            Rect { width: 0, ..area() },
            Rect {
                height: 0,
                ..area()
            },
        ] {
            assert!(!focus_clicked_pane(
                click(22, 0),
                &tree(),
                area,
                &mut focused
            ));
            assert_eq!(focused, None);
        }
    }
}
