use super::super::layout::ModalRows;
use super::settings::{panel, register};
use crate::tmplayer::app::state::AppState;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(in crate::tmplayer::ui::tui) fn render_download_settings_modal(
    f: &mut Frame,
    size: Rect,
    app: &mut AppState,
    modal_rows: &mut ModalRows,
) {
    let panel = panel(
        size,
        &app.config,
        &app.theme,
        app.language,
        app.vip_audio_unlocked,
    );
    let path = app
        .download_path_edit
        .is_none()
        .then(|| app.download_display_path());
    let rows = panel.download(
        f,
        app.download_settings_selected,
        app.download_enabled(),
        path.as_deref().unwrap_or_default(),
        app.download_path_edit.as_mut(),
        app.download_reset_armed,
    );
    register(modal_rows, rows);
}
