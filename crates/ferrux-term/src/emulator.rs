/// Wraps `vt100::Parser`: feed it raw PTY output bytes, read back a
/// rendered `Screen` (grid of cells with colors/attributes) at any time.
pub struct Emulator {
    parser: vt100::Parser<TerminalModes>,
    scrollback_limit: usize,
    utf8: [u8; 4],
    pending: usize,
    generation: u64,
}

const SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(150);

struct TerminalModes {
    alternate_scroll: bool,
    freeze: Option<(std::time::Instant, vt100::Screen)>,
    presentation: bool,
}

impl Default for TerminalModes {
    fn default() -> Self {
        // ConPTY can consume mode 1007 instead of forwarding it to the host.
        // Match terminal-host alternate scrolling unless the child disables it.
        Self {
            alternate_scroll: true,
            freeze: None,
            presentation: false,
        }
    }
}

impl vt100::Callbacks for TerminalModes {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if first != Some(b'?') || !matches!(command, 'h' | 'l') {
            return;
        }
        let on = command == 'h';
        for param in params {
            match **param {
                [1007] => self.alternate_scroll = on,
                [2026] if self.presentation => {
                    if !on {
                        self.freeze = None;
                    } else if self
                        .freeze
                        .as_ref()
                        .is_none_or(|(start, _)| start.elapsed() >= SYNC_TIMEOUT)
                    {
                        // Keep just a visible frame, never clone the history per update.
                        let (rows, cols) = screen.size();
                        let mut frame = vt100::Parser::new(rows, cols, 0);
                        frame.process(&screen.state_formatted());
                        self.freeze = Some((std::time::Instant::now(), frame.screen().clone()));
                    }
                }
                [1047] | [1048] => {
                    // Use vt100's native grid and saved cursor slots.
                    let seq: &[u8] = match (param[0], on) {
                        (1047, true) => b"\x1b[?47h",
                        (1047, false) if screen.alternate_screen() => b"\x1b[2J\x1b[?47l",
                        (1047, false) => continue,
                        (_, true) => b"\x1b7",
                        (_, false) => b"\x1b8",
                    };
                    let mut bridge = vt100::Parser::new(1, 1, 0);
                    std::mem::swap(bridge.screen_mut(), screen);
                    bridge.process(seq);
                    std::mem::swap(bridge.screen_mut(), screen);
                }
                _ => {}
            }
        }
    }
}

fn utf8_width(byte: u8) -> usize {
    match byte {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    }
}

impl Emulator {
    pub fn new(rows: u16, cols: u16, scrollback_len: usize) -> Self {
        Self {
            scrollback_limit: scrollback_len,
            utf8: [0; 4],
            pending: 0,
            generation: 0,
            parser: vt100::Parser::new_with_callbacks(
                rows.max(1),
                cols.max(2),
                scrollback_len,
                TerminalModes::default(),
            ),
        }
    }

    pub fn for_display(rows: u16, cols: u16, history: usize) -> Self {
        let mut emulator = Self::new(rows, cols, history);
        emulator.parser.callbacks_mut().presentation = true;
        emulator
    }

    pub fn frozen(&self) -> bool {
        self.parser
            .callbacks()
            .freeze
            .as_ref()
            .is_some_and(|(start, _)| start.elapsed() < SYNC_TIMEOUT)
    }

    pub fn display(&self) -> &vt100::Screen {
        if let Some((_, frame)) = &self.parser.callbacks().freeze {
            if self.frozen() {
                return frame;
            }
        }
        self.screen()
    }

    /// Conservative revision of live grid contents, excluding viewport offset.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn process(&mut self, mut bytes: &[u8]) {
        self.generation = self.generation.wrapping_add(1);
        // vte 0.15 can consume the byte following a split scalar when the
        // next scalar is also split. Deliver complete scalars at read edges.
        if self.pending != 0 {
            let width = utf8_width(self.utf8[0]);
            while self.pending < width {
                let Some((&byte, rest)) = bytes.split_first() else {
                    return;
                };
                if byte & 0xc0 != 0x80 {
                    break;
                }
                self.utf8[self.pending] = byte;
                self.pending += 1;
                bytes = rest;
            }
            if self.pending == width {
                self.parser.process(&self.utf8[..width]);
            } else {
                self.parser.process("\u{fffd}".as_bytes());
            }
            self.pending = 0;
        }
        let mut end = bytes.len();
        for (i, &byte) in bytes.iter().enumerate().rev().take(3) {
            if byte & 0xc0 == 0x80 {
                continue;
            }
            if utf8_width(byte) > bytes.len() - i {
                self.pending = bytes.len() - i;
                self.utf8[..self.pending].copy_from_slice(&bytes[i..]);
                end = i;
            }
            break;
        }
        self.parser.process(&bytes[..end]);
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// Escape codes that reproduce the current screen in a fresh terminal.
    /// vt100's own formatting omits the alternate-screen and alternate-scroll
    /// modes, without which a reattached client cannot route the wheel.
    pub fn snapshot(&self) -> Vec<u8> {
        let switch = |on| if on { 'h' } else { 'l' };
        let mut bytes = format!(
            "\x1b[?47{}\x1b[?1007{}",
            switch(self.screen().alternate_screen()),
            switch(self.parser.callbacks().alternate_scroll),
        )
        .into_bytes();
        if self.screen().alternate_screen() {
            let mut primary = vt100::Parser::new(1, 1, 0);
            *primary.screen_mut() = self.screen().clone();
            // 47/1047 preserve the live primary cursor. 1049 restores
            // the independently saved cursor and attributes on exit.
            primary.process(b"\x1b[?47l");
            let live = primary.screen().state_formatted();
            primary.process(b"\x1b8");
            let mut restored = b"\x1b[?47l".to_vec();
            restored.extend(primary.screen().cursor_state_formatted());
            restored.extend(primary.screen().attributes_formatted());
            restored.extend_from_slice(b"\x1b7");
            restored.extend(live);
            restored.append(&mut bytes);
            bytes = restored;
        }
        bytes.extend(self.screen().state_formatted());
        bytes.extend_from_slice(&self.utf8[..self.pending]);
        bytes
    }

    /// Like `snapshot`, preceded by the retained history, for a client that
    /// starts with an empty terminal of the same size.
    pub fn snapshot_with_history(&self) -> Vec<u8> {
        let mut parser = vt100::Parser::new(1, 1, 0);
        *parser.screen_mut() = self.screen().clone();
        // History belongs to the primary screen.
        parser.process(b"\x1b[?47l");
        let screen = parser.screen_mut();
        let (rows, cols) = screen.size();
        screen.set_scrollback(usize::MAX);
        let history = screen.scrollback();
        let mut bytes = Vec::new();
        if history > 0 {
            for offset in (1..=history).rev() {
                screen.set_scrollback(offset);
                bytes.extend(screen.rows_formatted(0, cols).next().unwrap_or_default());
                bytes.extend_from_slice(b"\x1b[m\r\n");
            }
            // Push the last lines off the screen before it is redrawn.
            bytes.extend(b"\r\n".repeat(usize::from(rows) - 1));
        }
        bytes.extend(self.snapshot());
        bytes
    }

    /// Bounded retained terminal text; this does not mutate the live viewport.
    pub fn capture(&self, tail: Option<u16>) -> (String, bool, bool) {
        let mut screen = self.screen().clone();
        screen.set_scrollback(usize::MAX);
        let history = screen.scrollback();
        let (rows, cols) = screen.size();
        let history_limit_reached = self.scrollback_limit > 0 && history >= self.scrollback_limit;
        screen.set_scrollback(0);
        let Some(tail) = tail else {
            return (screen.contents(), history > 0, history_limit_reached);
        };
        let mut lines = Vec::with_capacity(history + rows as usize);
        for index in 0..history + rows as usize {
            let (offset, row) = if index < history {
                (history - index, 0)
            } else {
                (0, index - history)
            };
            screen.set_scrollback(offset);
            lines.push(screen.rows(0, cols).nth(row).unwrap_or_default());
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        let omitted = lines.len().saturating_sub(tail as usize);
        (
            lines[omitted..].join("\n"),
            omitted > 0,
            history_limit_reached,
        )
    }

    pub fn set_size(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(2));
        if self.screen().size() != (rows, cols) {
            self.generation = self.generation.wrapping_add(1);
            self.parser.callbacks_mut().freeze = None;
            // vt100 cuts rows off the bottom. Scroll first, so the rows that no
            // longer fit above the cursor become history instead of vanishing.
            let (height, _) = self.screen().size();
            let (row, col) = self.screen().cursor_position();
            if row >= rows && !self.screen().alternate_screen() {
                let excess = row + 1 - rows;
                let scroll = "\n".repeat(usize::from(excess));
                self.parser
                    .process(format!("\x1b[{height}H{scroll}\x1b[{rows};{}H", col + 1).as_bytes());
            }
            self.parser.screen_mut().set_size(rows, cols);
        }
    }

    pub fn scroll(&mut self, lines: isize) {
        let offset = self.screen().scrollback().saturating_add_signed(lines);
        self.parser.screen_mut().set_scrollback(offset);
    }

    /// Routes wheel input to child mouse reporting or alternate-screen keys.
    /// Coordinates are zero-based cells inside the child viewport, never chrome.
    pub fn wheel(&mut self, up: bool, column: u16, row: u16, local: bool) -> Option<Vec<u8>> {
        let screen = self.screen();
        if !local && screen.scrollback() == 0 {
            if screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None {
                let button = if up { 64u32 } else { 65 };
                let x = u32::from(column) + 1;
                let y = u32::from(row) + 1;
                return match screen.mouse_protocol_encoding() {
                    vt100::MouseProtocolEncoding::Sgr => {
                        Some(format!("\x1b[<{button};{x};{y}M").into_bytes())
                    }
                    vt100::MouseProtocolEncoding::Default if x <= 223 && y <= 223 => Some(vec![
                        27,
                        b'[',
                        b'M',
                        (button + 32) as u8,
                        (x + 32) as u8,
                        (y + 32) as u8,
                    ]),
                    vt100::MouseProtocolEncoding::Utf8 if x <= 2015 && y <= 2015 => {
                        let mut bytes = b"\x1b[M".to_vec();
                        for value in [button + 32, x + 32, y + 32] {
                            let mut buffer = [0; 4];
                            bytes.extend_from_slice(
                                char::from_u32(value)
                                    .unwrap()
                                    .encode_utf8(&mut buffer)
                                    .as_bytes(),
                            );
                        }
                        Some(bytes)
                    }
                    _ => None, // Legacy encodings cannot represent larger coordinates.
                };
            }
            if screen.alternate_screen() && self.parser.callbacks().alternate_scroll {
                let prefix = if screen.application_cursor() {
                    "\x1bO"
                } else {
                    "\x1b["
                };
                return Some(
                    format!("{prefix}{}", if up { 'A' } else { 'B' })
                        .repeat(3)
                        .into_bytes(),
                );
            }
        }
        self.scroll(if up { 3 } else { -3 });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_restores_alternate_screen_and_scroll_modes() {
        let mut source = Emulator::new(5, 20, 0);
        source.process(b"shell\x1b[?1049h\x1b[2J\x1b[Hagent");
        let mut client = Emulator::new(5, 20, 10);
        client.process(&source.snapshot());
        assert!(client.screen().alternate_screen());
        assert_eq!(client.screen().contents(), "agent");
        assert!(client.wheel(true, 0, 0, false).is_some());

        // A lagging client must also be able to leave the alternate screen.
        source.process(b"\x1b[?1007l\x1b[?1049l");
        client.process(&source.snapshot());
        assert!(!client.screen().alternate_screen());
        assert_eq!(client.screen().contents(), "shell");
        client.process(b"\x1b[?1049h");
        assert!(client.wheel(true, 0, 0, false).is_none());
    }

    #[test]
    fn processes_plain_text_into_screen_cells() {
        let mut emulator = Emulator::new(24, 80, 0);
        emulator.process(b"hi");

        let screen = emulator.screen();
        assert_eq!(screen.cell(0, 0).unwrap().contents(), "h");
        assert_eq!(screen.cell(0, 1).unwrap().contents(), "i");
    }

    #[test]
    fn honors_sgr_bold_attribute() {
        let mut emulator = Emulator::new(24, 80, 0);
        emulator.process(b"\x1b[1mbold\x1b[0m");

        let screen = emulator.screen();
        assert!(screen.cell(0, 0).unwrap().bold());
        assert!(!screen.cell(0, 4).unwrap().bold());
    }

    #[test]
    fn bounded_scrollback_returns_to_live_screen_before_input() {
        let mut emulator = Emulator::new(3, 20, 10);
        for _ in 0..50 {
            emulator.process(b"line\r\n");
        }
        emulator.scroll(100);
        assert!(emulator.screen().scrollback() <= 10);
        assert!(emulator.screen().scrollback() > 0);
        emulator.scroll(isize::MIN);
        assert_eq!(emulator.screen().scrollback(), 0);
    }

    #[test]
    fn wheel_history_stays_anchored_during_new_output() {
        let mut emulator = Emulator::new(3, 20, 100);
        for index in 0..20 {
            emulator.process(format!("line{index:02}\r\n").as_bytes());
        }
        assert!(emulator.wheel(true, 0, 0, false).is_none());
        let old = emulator.screen().rows(0, 20).collect::<Vec<_>>();
        emulator.process(b"new output\r\n");
        assert_eq!(emulator.screen().rows(0, 20).collect::<Vec<_>>(), old);
        emulator.scroll(isize::MIN);
        assert!(emulator.screen().contents().contains("new output"));
    }

    #[test]
    fn application_wheel_uses_child_coordinates_and_does_not_replay_mouse_clicks() {
        let mut emulator = Emulator::new(10, 400, 100);
        emulator.process(b"\x1b[?1049h\x1b[?1000h\x1b[?1006h");
        assert_eq!(
            emulator.wheel(true, 300, 4, false).unwrap(),
            b"\x1b[<64;301;5M"
        );
        assert_eq!(
            emulator.wheel(false, 1, 2, false).unwrap(),
            b"\x1b[<65;2;3M"
        );
        assert!(emulator.wheel(true, 1, 2, true).is_none());
        emulator.process(b"\x1b[?1006l");
        assert_eq!(
            emulator.wheel(true, 1, 2, false).unwrap(),
            vec![27, b'[', b'M', 96, 34, 35]
        );
        assert!(emulator.wheel(true, 300, 2, false).is_none());
        emulator.process(b"\x1b[?1005h");
        assert_eq!(
            emulator.wheel(true, 300, 2, false).unwrap(),
            "\x1b[M`ō#".as_bytes()
        );
    }

    #[test]
    fn alternate_scroll_mode_survives_chunked_sequences_and_can_be_disabled() {
        let mut emulator = Emulator::new(10, 20, 100);
        emulator.process(b"\x1b[?1049h");
        assert!(emulator.wheel(true, 0, 0, false).is_some());
        emulator.process(b"\x1b[?1007l");
        assert!(emulator.wheel(true, 0, 0, false).is_none());
        for byte in b"\x1b[?1007h" {
            emulator.process(&[*byte]);
        }
        assert_eq!(
            emulator.wheel(true, 0, 0, false).unwrap(),
            b"\x1b[A\x1b[A\x1b[A"
        );
        emulator.process(b"\x1b[?1h");
        assert_eq!(
            emulator.wheel(false, 0, 0, false).unwrap(),
            b"\x1bOB\x1bOB\x1bOB"
        );
        emulator.process(b"\x1b[?1007l");
        assert!(emulator.wheel(true, 0, 0, false).is_none());
        emulator.process(b"\x1b[?1049l");
        assert!(emulator.wheel(true, 0, 0, false).is_none());
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    #[test]
    fn retained_tail_is_in_order_and_capture_preserves_the_live_screen() {
        let mut emulator = Emulator::new(3, 20, 10);
        for index in 0..20 {
            emulator.process(format!("line-{index}\r\n").as_bytes());
        }
        let before = emulator.screen().contents();
        let (tail, truncated, history_limit_reached) = emulator.capture(Some(5));
        assert_eq!(tail, "line-15\nline-16\nline-17\nline-18\nline-19");
        assert!(truncated);
        assert!(history_limit_reached);
        assert_eq!(emulator.screen().contents(), before);
        assert_eq!(emulator.screen().scrollback(), 0);
    }
}
