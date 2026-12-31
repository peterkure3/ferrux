use ferrux_term::Emulator;
use ferrux_tui::{
    ui::theme::{ColorMode, FerruxDark},
    widgets::pane_view::TerminalScreen,
};
use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};
use std::{hint::black_box, time::Instant};

fn measure(name: &str, w: u16, h: u16, mut work: impl FnMut()) {
    let mut samples = Vec::new();
    for _ in 0..101 {
        let start = Instant::now();
        work();
        samples.push(start.elapsed().as_nanos());
    }
    samples.sort_unstable();
    println!(
        "{name},{w},{h},{},{},{}",
        samples[50], samples[95], samples[99]
    );
}
fn main() {
    println!("operation,cols,rows,median_ns,p95_ns,p99_ns");
    for (w, h) in [(80, 24), (120, 40), (160, 50), (240, 70), (320, 100)] {
        let area = Rect::new(0, 0, w, h);
        let mut b = Buffer::empty(area);
        let mut e = Emulator::new(h, w, 1000);
        let line = "\x1b[32m# tool: edit\x1b[0m 界 e\u{301} **done**\r\n";
        e.process(line.repeat(h as usize).as_bytes());
        let theme = FerruxDark::theme(ColorMode::Rgb);
        let mut i = 0;
        measure("spinner", w, h, || {
            i ^= 1;
            e.process(if i == 1 { b"\r/" } else { b"\r-" });
            TerminalScreen::new(e.screen(), theme).render(area, black_box(&mut b));
        });
        let mut cache = ferrux_tui::widgets::pane_view::PaneCache::default();
        measure("unchanged", w, h, || {
            cache.render(&e, e.display(), theme, area, black_box(&mut b))
        });
        measure("direct", w, h, || {
            TerminalScreen::new(e.screen(), theme).render(area, black_box(&mut b))
        });
        let fill = "X".repeat(w as usize * h as usize);
        measure("full", w, h, || {
            e.process(b"\x1b[H");
            e.process(fill.as_bytes());
            TerminalScreen::new(e.screen(), theme).render(area, black_box(&mut b));
        });
        e = Emulator::new(h, w, 1000);
        e.process(line.repeat(h as usize).as_bytes());
        measure("snapshot", w, h, || {
            black_box(e.snapshot());
        });
        let snap = e.snapshot();
        measure("restore", w, h, || {
            let mut t = Emulator::new(h, w, 1000);
            t.process(&snap);
            black_box(t);
        });
        let data = line.repeat(128);
        measure("stream128", w, h, || e.process(data.as_bytes()));
        measure("resize", w, h, || {
            e.set_size(h, w - 1);
            e.set_size(h, w);
        });
    }
    let line = b"\x1b[32mtool\x1b[0m: patch applied\r\n";
    for count in [1, 2, 4, 8, 16, 32] {
        let mut panes: Vec<_> = (0..count).map(|_| Emulator::new(50, 160, 1000)).collect();
        measure(&format!("fanout{count}"), 160, 50, || {
            for e in &mut panes {
                e.process(line);
            }
        });
    }
    for arch in ["raw", "diff", "hybrid"] {
        let mut server = Emulator::new(50, 160, 1000);
        let mut client = Emulator::new(50, 160, 1000);
        let mut bytes = 0;
        measure(arch, 160, 50, || {
            server.process(line);
            if arch == "raw" {
                client.process(line);
                bytes += line.len();
            } else {
                let delta = server.screen().state_diff(client.screen());
                bytes += delta.len();
                if arch == "hybrid" {
                    bytes += black_box(line).len();
                }
                client.process(&delta);
            }
        });
        assert_eq!(server.screen().contents(), client.screen().contents());
        eprintln!("{arch} payload bytes {bytes}");
    }
    if std::env::args().any(|a| a == "--soak") {
        let data = line.repeat(1024);
        let mut e = Emulator::new(50, 160, 1000);
        for mb in [1, 10, 100] {
            let start = Instant::now();
            let mut left = mb * 1024 * 1024;
            while left > 0 {
                let n = left.min(data.len());
                e.process(&data[..n]);
                left -= n;
            }
            eprintln!("{mb} MiB {:?}", start.elapsed());
        }
    }
}
