use super::super::layout::ModalRows;
use super::settings::{panel, register};
use crate::tmplayer::app::state::AppState;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(in crate::tmplayer::ui::tui) fn render_lyrics_settings_modal(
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
    register(modal_rows, panel.lyrics(f, app.lyrics_settings_selected));
}
