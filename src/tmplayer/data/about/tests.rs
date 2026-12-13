use super::version_line;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Paragraph, Widget};

#[test]
fn about_version_is_centered_and_only_the_new_release_uses_the_accent() {
    for (newer, expected, prefix) in [
        (None, "v1.9.3", "v1.9.3"),
        (Some("1.10.0"), "1.9.3 -> 1.10.0 (new!)", "1.9.3 -> "),
    ] {
        let area = Rect::new(2, 5, 68, 1);
        let mut buf = Buffer::empty(area);
        Paragraph::new(version_line("1.9.3", newer, Color::Cyan))
            .style(Style::default().fg(Color::Gray).bg(Color::Black))
            .render(area, &mut buf);
        let row: String = buf.content.iter().map(|cell| cell.symbol()).collect();
        assert_eq!(row, format!("{expected:^68}"));
        let start = (row.len() - expected.len()) / 2;
        for (offset, cell) in buf.content[start..start + expected.len()]
            .iter()
            .enumerate()
        {
            let fg = if offset < prefix.len() {
                Color::Gray
            } else {
                Color::Cyan
            };
            assert_eq!(cell.fg, fg, "{expected}: 第 {offset} 格的前景色");
            assert_eq!(cell.bg, Color::Black);
        }
    }
}
