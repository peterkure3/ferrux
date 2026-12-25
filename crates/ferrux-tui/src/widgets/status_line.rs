use crate::ui::theme::Theme;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
pub fn render(
    width: u16,
    mode: &str,
    panes: usize,
    theme: Theme,
    notice: Option<&str>,
) -> Paragraph<'static> {
    let mode_style = Style::default()
        .fg(theme.background)
        .bg(if mode == "PREFIX" {
            theme.warning
        } else {
            theme.text
        })
        .add_modifier(Modifier::BOLD);
    let mut line = Line::from(Span::styled(format!(" {mode} "), mode_style));
    let commands = if width >= 115 {
        vec![
            ("Ctrl B v", "Split V"),
            ("Ctrl B h", "Split H"),
            ("Ctrl B x", "Close"),
            ("Ctrl B s", "Save"),
            ("Ctrl Q", "Detach"),
            ("Ctrl O", "Focus"),
            ("Ctrl B ?", "Help"),
        ]
    } else {
        vec![
            ("Ctrl Q", "out"),
            ("Ctrl B ?", "help"),
            ("Ctrl B v", "V"),
            ("Ctrl B h", "H"),
            ("Ctrl O", "next"),
            ("Ctrl B s", "save"),
            ("Ctrl B x", "close"),
        ]
    };
    let available = usize::from(width);
    // A notice may be the only sign of an error, so shortcuts make room for it.
    let metadata: String = match notice {
        Some(notice) => notice
            .chars()
            .take(available.saturating_sub(line.width() + 2))
            .collect(),
        None => format!("{panes}P"),
    };
    let reserved = if notice.is_some() {
        Span::raw(metadata.as_str()).width() + 2
    } else {
        0
    };
    for (key, label) in commands {
        if line.width() + key.len() + label.len() + 5 + reserved > available {
            continue;
        }
        line.spans.extend([
            Span::styled(" │ ", Style::default().fg(theme.muted)),
            Span::styled(
                key,
                Style::default()
                    .fg(theme.success)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {label}"), Style::default().fg(theme.text)),
        ]);
    }
    let metadata_width = Span::raw(metadata.as_str()).width();
    if line.width() + metadata_width + 2 <= available {
        line.spans.push(Span::raw(
            " ".repeat(available - line.width() - metadata_width - 1),
        ));
        line.spans
            .push(Span::styled(metadata, Style::default().fg(theme.warning)));
    }
    Paragraph::new(line).style(theme.bar())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};

    fn text(width: u16, notice: Option<&str>) -> String {
        let area = Rect::new(0, 0, width, 1);
        let mut buffer = Buffer::empty(area);
        let theme = crate::ui::theme::Theme::detect();
        render(width, "NORMAL", 2, theme, notice).render(area, &mut buffer);
        buffer.content.iter().map(|cell| cell.symbol()).collect()
    }

    #[test]
    fn notices_are_always_visible_and_shortcuts_yield_to_them() {
        let notice = "Pane 1 has exited; Ctrl B then x closes it";
        for width in [60, 80, 114, 118, 120, 160] {
            assert!(text(width, Some(notice)).contains(notice), "width {width}");
        }
        assert!(text(30, Some(notice)).contains("Pane 1 has exited"));
        assert!(text(120, None).contains("Ctrl O"));
        for width in 0..12 {
            text(width, Some(notice));
        }
    }
}
