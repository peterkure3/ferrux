use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// What a key press should do.
pub enum Action {
    /// Raw bytes to write to the focused pane's PTY input.
    Bytes(Vec<u8>),
    /// Detach from the workspace and return to the shell (panes keep
    /// running on the daemon).
    Detach,
    /// `Ctrl+B` was pressed: the next key is a workspace command rather
    /// than pane input.
    EnterPrefix,
    SplitVertical,
    SplitHorizontal,
    FocusNext,
    ClosePane,
    SaveWorkspace,
    FocusPrevious,
    ToggleSidebar,
    SidebarFocus,
    Help,
    Config,
    Workspaces,
    ScrollPage(isize),
    ScrollTop,
    ScrollBottom,
}

/// Translates a crossterm key event into an `Action`.
///
/// `awaiting_prefix` selects which key language is active: right after
/// `Ctrl+B` (`EnterPrefix`), the next key is a workspace command — `v`
/// split vertical, `h` split horizontal, `x` close, `s` save; otherwise
/// `Ctrl+B` itself enters that mode, `Ctrl+Q` detaches, `Ctrl+O` cycles
/// focus directly (no prefix, since it's used often enough to want it
/// fast), and everything else with an obvious byte sequence (printable
/// chars, arrows, function keys, and Ctrl/Alt/Shift combinations) is
/// forwarded to the focused pane as-is.
pub fn translate(event: KeyEvent, awaiting_prefix: bool) -> Option<Action> {
    if event.kind == KeyEventKind::Release {
        return None;
    }

    if awaiting_prefix {
        return match event.code {
            KeyCode::Char('v') => Some(Action::SplitVertical),
            KeyCode::Char('h') => Some(Action::SplitHorizontal),
            KeyCode::Char('x') => Some(Action::ClosePane),
            KeyCode::Char('s') => Some(Action::SaveWorkspace),
            KeyCode::Char('j') => Some(Action::FocusNext),
            KeyCode::Char('k') => Some(Action::FocusPrevious),
            KeyCode::Char('b') => Some(Action::ToggleSidebar),
            KeyCode::Tab => Some(Action::SidebarFocus),
            KeyCode::Char('?') => Some(Action::Help),
            KeyCode::Char(',') => Some(Action::Config),
            KeyCode::Char('w') => Some(Action::Workspaces),
            KeyCode::PageUp => Some(Action::ScrollPage(1)),
            KeyCode::PageDown => Some(Action::ScrollPage(-1)),
            KeyCode::Home => Some(Action::ScrollTop),
            KeyCode::End => Some(Action::ScrollBottom),
            // Unrecognized prefix combo: swallow it rather than leaking a
            // stray keystroke into the pane.
            _ => None,
        };
    }

    if event.modifiers.contains(KeyModifiers::SHIFT) {
        match event.code {
            KeyCode::PageUp => return Some(Action::ScrollPage(1)),
            KeyCode::PageDown => return Some(Action::ScrollPage(-1)),
            KeyCode::Home => return Some(Action::ScrollTop),
            KeyCode::End => return Some(Action::ScrollBottom),
            _ => {}
        }
    }

    if event.code == KeyCode::Char('b') && event.modifiers.contains(KeyModifiers::CONTROL) {
        return Some(Action::EnterPrefix);
    }
    if event.code == KeyCode::Char('q') && event.modifiers.contains(KeyModifiers::CONTROL) {
        return Some(Action::Detach);
    }
    if event.code == KeyCode::Char('o') && event.modifiers.contains(KeyModifiers::CONTROL) {
        return Some(Action::FocusNext);
    }

    encode(event).map(Action::Bytes)
}

/// After workspace shortcuts have been resolved, apply DECCKM only to
/// unmodified cursor keys. Modified keys always use CSI.
pub fn prepare_input(term: &mut ferrux_term::Emulator, bytes: &mut [u8]) {
    term.scroll(isize::MIN);
    if term.screen().application_cursor() && matches!(bytes, [27, b'[', b'A'..=b'D' | b'H' | b'F'])
    {
        bytes[1] = b'O';
    }
}

#[test]
fn application_cursor_preserves_modified_keys() {
    let mut term = ferrux_term::Emulator::new(3, 8, 0);
    term.process(b"\x1b[?1h");
    for (mut bytes, want) in [
        (b"\x1b[A".to_vec(), &b"\x1bOA"[..]),
        (b"\x1b[1;5A".to_vec(), b"\x1b[1;5A"),
    ] {
        prepare_input(&mut term, &mut bytes);
        assert_eq!(bytes, want);
    }
}

/// xterm byte sequences for a key and its modifiers.
fn encode(event: KeyEvent) -> Option<Vec<u8>> {
    let control = event.modifiers.contains(KeyModifiers::CONTROL);
    let alt = event.modifiers.contains(KeyModifiers::ALT);
    let shift = event.modifiers.contains(KeyModifiers::SHIFT);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let letter = |last: char| match modifier {
        1 => format!("\x1b[{last}"),
        _ => format!("\x1b[1;{modifier}{last}"),
    };
    let tilde = |number: u8| match modifier {
        1 => format!("\x1b[{number}~"),
        _ => format!("\x1b[{number};{modifier}~"),
    };
    let sequence = match event.code {
        KeyCode::Up => letter('A'),
        KeyCode::Down => letter('B'),
        KeyCode::Right => letter('C'),
        KeyCode::Left => letter('D'),
        KeyCode::Home => letter('H'),
        KeyCode::End => letter('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::BackTab => "\x1b[Z".to_owned(),
        KeyCode::F(number @ 1..=4) => {
            let last = char::from(b'P' + number - 1);
            match modifier {
                1 => format!("\x1bO{last}"),
                _ => format!("\x1b[1;{modifier}{last}"),
            }
        }
        KeyCode::F(number @ 5..=12) => {
            tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(number) - 5])
        }
        _ => {
            let plain = match event.code {
                // Windows reports AltGr as Ctrl+Alt with the final character.
                KeyCode::Char(c) if control && alt && !c.is_ascii_alphabetic() && c != ' ' => {
                    return Some(c.to_string().into_bytes());
                }
                KeyCode::Char(c) if control => vec![control_byte(c)?],
                KeyCode::Char(c) => c.to_string().into_bytes(),
                KeyCode::Enter => vec![b'\r'],
                KeyCode::Backspace if control => vec![0x08],
                KeyCode::Backspace => vec![0x7f],
                KeyCode::Tab => vec![b'\t'],
                KeyCode::Esc => vec![0x1b],
                _ => return None,
            };
            // Terminals send Alt as an ESC prefix.
            return Some(if alt {
                [vec![0x1b], plain].concat()
            } else {
                plain
            });
        }
    };
    Some(sequence.into_bytes())
}

fn control_byte(c: char) -> Option<u8> {
    Some(match c.to_ascii_lowercase() {
        lower @ 'a'..='z' => lower as u8 - b'a' + 1,
        ' ' | '@' => 0,
        '[' => 0x1b,
        '\\' => 0x1c,
        ']' => 0x1d,
        '^' => 0x1e,
        '_' | '/' => 0x1f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modified_and_function_keys_reach_the_child() {
        let (none, shift, alt, control) = (
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL,
        );
        for (code, modifiers, expected) in [
            (KeyCode::BackTab, shift, "\x1b[Z"),
            (KeyCode::F(1), none, "\x1bOP"),
            (KeyCode::F(4), shift, "\x1b[1;2S"),
            (KeyCode::F(5), none, "\x1b[15~"),
            (KeyCode::F(12), control, "\x1b[24;5~"),
            (KeyCode::Insert, none, "\x1b[2~"),
            (KeyCode::Up, none, "\x1b[A"),
            (KeyCode::Left, control, "\x1b[1;5D"),
            (KeyCode::Char('b'), alt, "\x1bb"),
            (KeyCode::Enter, alt, "\x1b\r"),
            (KeyCode::Char(' '), control, "\0"),
            (KeyCode::Char('C'), control | shift, "\x03"),
            (KeyCode::Char('c'), control | alt, "\x1b\x03"),
            // AltGr characters on European layouts.
            (KeyCode::Char('@'), control | alt, "@"),
            (KeyCode::Char('\\'), control | alt, "\\"),
            (KeyCode::Char('ą'), control | alt, "ą"),
        ] {
            assert!(
                matches!(translate(KeyEvent::new(code, modifiers), false),
                    Some(Action::Bytes(bytes)) if bytes == expected.as_bytes()),
                "{code:?} {modifiers:?}"
            );
        }
    }

    #[test]
    fn page_keys_reach_apps_unless_local_history_is_requested() {
        assert!(
            matches!(translate(KeyEvent::new(KeyCode::PageUp,KeyModifiers::NONE),false),Some(Action::Bytes(bytes)) if bytes==b"\x1b[5~")
        );
        assert!(
            matches!(translate(KeyEvent::new(KeyCode::PageDown,KeyModifiers::NONE),false),Some(Action::Bytes(bytes)) if bytes==b"\x1b[6~")
        );
        assert!(matches!(
            translate(KeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT), false),
            Some(Action::ScrollPage(1))
        ));
        assert!(matches!(
            translate(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), true),
            Some(Action::ScrollPage(-1))
        ));
        assert!(matches!(
            translate(KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT), false),
            Some(Action::ScrollBottom)
        ));
    }
    #[test]
    fn ui_extensions_only_consume_prefix_commands() {
        for character in ['j', 'k', 'b', 'w', '?', ',', 's'] {
            assert!(matches!(
                translate(
                    KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                    false
                ),
                Some(Action::Bytes(_))
            ));
        }
        assert!(
            matches!(translate(KeyEvent::new(KeyCode::Char('s'),KeyModifiers::CONTROL),false),Some(Action::Bytes(bytes)) if bytes==vec![19])
        );
        assert!(matches!(
            translate(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE), true),
            Some(Action::SaveWorkspace)
        ));
        assert!(matches!(
            translate(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE), true),
            Some(Action::Help)
        ));
        assert!(matches!(
            translate(
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                false
            ),
            Some(Action::FocusNext)
        ));
    }
}
