use super::super::layout::{ModalRows, centered_rect};
use crate::data::config::{Config, Language};
use crate::tmplayer::app::state::AppState;
use crate::ui::settings::panel::{SettingsPanel, VisibleRows};
use crate::ui::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn panel<'a>(
    size: Rect,
    config: &'a Config,
    theme: &'a Theme,
    language: Language,
    vip: bool,
) -> SettingsPanel<'a> {
    SettingsPanel {
        area: centered_rect(size, 70, 20),
        config,
        theme,
        language,
        vip,
        fullscreen: true,
    }
}

pub(super) fn register(modal_rows: &mut ModalRows, rows: VisibleRows) {
    for (index, rect) in rows.iter() {
        modal_rows.push(rect, index);
    }
}

pub(in crate::tmplayer::ui::tui) fn render_settings_modal(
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
    register(modal_rows, panel.root(f, app.settings_selected));
}

pub(in crate::tmplayer::ui::tui) fn render_general_settings_modal(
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
    let rows = panel.general(
        f,
        app.general_settings_selected,
        &mut app.general_settings_scroll,
        app.mpris_name_edit.as_mut(),
    );
    register(modal_rows, rows);
}
