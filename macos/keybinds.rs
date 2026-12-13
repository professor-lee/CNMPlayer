//! macOS 默认快捷键。
//!
//! macOS 终端里 Option 默认用来输入特殊字符（Option+M 得到 µ、Option+Space 得到不换行空格），
//! Terminal.app、iTerm2、Ghostty 都要手动打开「Option 作为 Meta/Alt」后才会发出 Alt 组合键；
//! Ctrl+↑/↓ 又默认被调度中心占用，Ctrl+Space 是切换输入法。所以 macOS 版把依赖这些键的默认值
//! 换成 Ctrl+字母或 Shift+←/→（Terminal.app 默认会发出 Shift+←/→，但不发 Shift+↑/↓）。
//!
//! 只改默认值：首次生成的配置文件、缺失字段的补全与「恢复默认快捷键」都取这里改写后的模板，
//! 用户配置文件里已有的键位原样保留。

use std::collections::BTreeMap;
use std::sync::LazyLock;

/// 只覆盖内嵌模板的顶层字段，不参与用户配置的读取与合并。
const SLOT_DEFAULTS: [(&str, &str); 8] = [
    ("keybind_prev", "Shift+Left"),
    ("keybind_next", "Shift+Right"),
    ("keybind_toggle_play_pause", "Ctrl+P"),
    ("keybind_toggle_mode", "Ctrl+O"),
    ("keybind_fullscreen_eq_reset", "Ctrl+E"),
    ("keybind_toggle_like_collapsed", "Ctrl+L"),
    ("keybind_small_window_toggle", "Ctrl+X"),
    ("keybind_download", "Ctrl+D"),
];

/// 按键绑定页里恢复默认快捷键（其他平台为 Ctrl+Alt+R）。
pub(crate) const KEY_RESET_KEYBINDS: &str = "Ctrl+R";
/// 侧边栏展开时切换歌单分区（其他平台为 Ctrl+↑/↓，macOS 上被调度中心占用）。
pub(crate) const KEY_SIDEBAR_SECTION_PREV: &str = "Left";
pub(crate) const KEY_SIDEBAR_SECTION_NEXT: &str = "Right";

/// 按键绑定页底部提示 `[中文, 英文]`。
pub(crate) const KEYBIND_PAGE_HINT: [&str; 2] = [
    "Enter 重绑  Ctrl+R 重置  Ctrl+K 关闭  Esc 返回",
    "Enter rebind  Ctrl+R reset  Ctrl+K close  Esc back",
];
/// 试图把某个槽位绑到恢复默认键时的提示 `[中文, 英文]`。
pub(crate) const RESERVED_RESET_NOTICE: [&str; 2] = [
    "Ctrl+R 为保留快捷键，不能重新绑定",
    "Ctrl+R is reserved and cannot be rebound",
];
/// 侧边栏空闲时的操作提示 `[中文, 英文]`。
pub(crate) const SIDEBAR_HINT: [&str; 2] = [
    "左右切换分区 上下切换歌单 Enter进入 Esc收起",
    "Left/Right switch section, Up/Down switch playlist, Enter open, Esc collapse",
];

/// 换掉默认键位后的内嵌配置模板，其余内容（含注释）与 `config/default.toml` 逐字节相同。
pub(crate) fn default_config_toml() -> &'static str {
    static TEMPLATE: LazyLock<String> =
        LazyLock::new(|| rewrite_template(crate::data::assets::DEFAULT_CONFIG_TOML));
    &TEMPLATE
}

/// 由 TOML 解析器定位值，保留首次写盘的模板注释、换行与原有字段顺序。
fn rewrite_template(template: &str) -> String {
    let fields: BTreeMap<String, toml::Spanned<toml::Value>> = toml::from_str(template)
        .expect("内嵌配置 TOML 无效 / Invalid embedded config/default.toml");
    let mut edits = SLOT_DEFAULTS.map(|(key, binding)| {
        let field = fields
            .get(key)
            .unwrap_or_else(|| panic!("内嵌配置缺少字段 / Missing embedded config field: {key}"));
        assert!(
            field.get_ref().is_str(),
            "快捷键必须是字符串 / Expected a string: {key}"
        );
        (field.span(), binding)
    });
    edits.sort_unstable_by_key(|(span, _)| span.start);
    let mut out = String::with_capacity(template.len());
    let mut start = 0;
    for (span, binding) in edits {
        out.push_str(&template[start..span.start]);
        out.push_str(&toml::Value::String(binding.to_owned()).to_string());
        start = span.end;
    }
    out.push_str(&template[start..]);
    out
}

#[cfg(test)]
mod tests;
