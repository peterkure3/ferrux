use ferrux_term::Emulator;

fn replay(bytes: &[u8], size: usize) -> Emulator {
    let mut e = Emulator::for_display(5, 20, 12);
    let mut seed = 17u32;
    let mut rest = bytes;
    while !rest.is_empty() {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let len = if size == 0 {
            1 + seed as usize % 19
        } else {
            size
        };
        let (head, tail) = rest.split_at(len.min(rest.len()));
        e.process(head);
        rest = tail;
    }
    e
}
#[test]
fn fragmented_streams() {
    let stream="primary\x1b[?1049h\x1b[?2004h\x1b[?1002;1006h\x1b[?25l\x1b[38;2;4;8;12;2m界e\u{301} ⠼\x1b[0m\x1b]52;c;ignored\x07";
    let reference = replay(stream.as_bytes(), usize::MAX);
    for size in [0, 1, 3, 7, 4096, 65536] {
        let mut e = replay(stream.as_bytes(), size);
        assert_eq!(reference.snapshot(), e.snapshot());
        let c = e.screen().cell(0, 0).unwrap();
        assert!(c.dim() && c.is_wide());
        assert_eq!(c.fgcolor(), ferrux_term::vt100::Color::Rgb(4, 8, 12));
        let mut restored = replay(&e.snapshot(), size);
        assert!(restored.screen().bracketed_paste() && restored.screen().hide_cursor());
        assert_eq!(restored.wheel(true, 2, 1, false).unwrap(), b"\x1b[<64;3;2M");
        for t in [&mut e, &mut restored] {
            t.set_size(6, 24);
            t.process(b"\x1b[?1049l");
            assert_eq!(t.screen().contents(), "primary");
            assert_eq!(t.screen().cursor_position(), (0, 7));
        }
    }
}
fn history(e: &Emulator) -> Vec<String> {
    e.capture(Some(1000)).0.lines().map(str::to_owned).collect()
}
#[test]
fn a_shorter_screen_keeps_the_newest_lines_and_the_rest_as_history() {
    let mut e = Emulator::new(6, 20, 100);
    e.process(b"a\r\nb\r\nc\r\nd\r\ne\r\nprompt");
    e.set_size(3, 20);
    assert_eq!(e.screen().contents(), "d\ne\nprompt");
    assert_eq!(e.screen().cursor_position(), (2, 6));
    assert_eq!(history(&e), ["a", "b", "c", "d", "e", "prompt"]);
    // Blank rows below the cursor are given up first.
    let mut e = Emulator::new(6, 20, 100);
    e.process(b"a\r\nprompt");
    e.set_size(3, 20);
    assert_eq!(e.screen().contents(), "a\nprompt");
}
#[test]
fn attaching_restores_history_once_on_both_screens() {
    for count in [1, 4, 5, 6, 30] {
        let mut e = Emulator::new(5, 20, 12);
        for i in 0..count {
            e.process(format!("\x1b[31mline{i}\x1b[0m   x\r\n").as_bytes());
        }
        e.process("wide 界界界界界界界界界".as_bytes());
        for menu in [false, true] {
            if menu {
                e.process(b"\x1b[?1049hmenu");
            }
            let mut client = replay(&e.snapshot_with_history(), 7);
            assert_eq!(client.screen().contents(), e.screen().contents());
            if menu {
                client.process(b"\x1b[?1049l");
                e.process(b"\x1b[?1049l");
            }
            assert_eq!(history(&client), history(&e), "{count} lines, menu {menu}");
            client.scroll(isize::MAX);
            if client.screen().scrollback() > 0 {
                assert_eq!(
                    client.screen().cell(0, 0).unwrap().fgcolor(),
                    ferrux_term::vt100::Color::Idx(1)
                );
            }
        }
    }
}
#[test]
fn private_modes() {
    let mut e = replay(b"A\x1b[?1048hB\x1b[?1048lC\x1b[?1047hmenu\x1b[?1047l", 1);
    assert_eq!(e.screen().contents(), "AC");
    for byte in b"\x1b[?2026hD" {
        e.process(&[*byte]);
    }
    assert_eq!(e.display().contents(), "AC");
    assert_eq!(e.screen().contents(), "ACD");
    e.process(b"\x1b[?2026l");
    assert_eq!(e.display().contents(), "ACD");
    e.process(b"\x1b[?2026hE");
    std::thread::sleep(std::time::Duration::from_millis(165));
    assert_eq!(e.display().contents(), "ACDE");

    e.process(b"\x1b[?2026hF");
    assert_eq!(e.display().contents(), "ACDE");
    e.process(b"\x1b[?2026l");
    assert_eq!(e.display().contents(), "ACDEF");
}
#[test]
fn alternate_snapshot_preserves_both_cursors() {
    for mode in [47, 1047, 1049] {
        let e = replay(format!("abc\x1b[?{mode}hmenu").as_bytes(), 1);
        let mut attached = replay(&e.snapshot(), 3);
        attached.process(format!("\x1b[?{mode}lX").as_bytes());
        assert_eq!(attached.screen().contents(), "abcX");
    }
}
