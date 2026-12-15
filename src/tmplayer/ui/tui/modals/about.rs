use super::super::layout::centered_rect;
use crate::tmplayer::app::state::AppState;
use crate::ui::settings::{about_layout, draw_about_static, draw_version_line};
use ratatui::Frame;
use ratatui::layout::Rect;

pub(in crate::tmplayer::ui::tui) fn render_about_modal(
    f: &mut Frame,
    size: Rect,
    app: &mut AppState,
) {
    let area = centered_rect(size, 70, 22);
    let (inner, version) = about_layout(f, area, &app.theme);
    draw_about_static(f, &app.theme, inner);
    draw_version_line(f, &app.theme, version);
}
