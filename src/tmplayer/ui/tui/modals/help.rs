use super::super::layout::ModalRows;
use super::settings::panel;
use crate::data::keymap::{self, KeyRow, KeyView};
use crate::tmplayer::app::state::AppState;
use ratatui::layout::Rect;

/// 按键提示弹窗的行：只列全屏页里生效的键（含分组标题），与主程序按键绑定页同源。
pub fn help_rows() -> &'static [KeyRow] {
    keymap::key_rows(KeyView::Fullscreen)
}

pub(in crate::tmplayer::ui::tui) fn render_help_modal(
    f: &mut ratatui::Frame,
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
    for (index, rect) in panel.keybinds(
        f,
        app.help_keybind_selected,
        &mut app.help_keybind_scroll,
        None,
    ) {
        modal_rows.push(rect, index);
    }
}
