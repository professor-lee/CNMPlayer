use super::{
    KEY_RESET_KEYBINDS, KEY_SIDEBAR_SECTION_NEXT, KEY_SIDEBAR_SECTION_PREV, rewrite_template,
};
use crate::data::config::Config;
use crate::data::keymap::{
    KeybindAction, SLOTS, host_action, keybind_matches, normalize_keybind_text,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[test]
fn defaults_avoid_option_and_do_not_collide() {
    let config = Config::default();
    let reset = normalize_keybind_text(KEY_RESET_KEYBINDS).unwrap();
    let sidebar = [KEY_SIDEBAR_SECTION_PREV, KEY_SIDEBAR_SECTION_NEXT]
        .map(|key| normalize_keybind_text(key).unwrap());
    let bindings: Vec<String> = SLOTS
        .iter()
        .map(|slot| normalize_keybind_text((slot.get)(&config)).unwrap())
        .collect();
    for (index, binding) in bindings.iter().enumerate() {
        assert!(!binding.contains("Alt"), "{binding}");
        assert_ne!(*binding, reset);
        if SLOTS[index].scope.host() {
            assert!(!sidebar.contains(binding), "{binding}");
        }
        for (other, other_binding) in bindings.iter().enumerate().skip(index + 1) {
            assert!(
                binding != other_binding || !SLOTS[index].scope.overlaps(SLOTS[other].scope),
                "{binding} is the default of two slots on the same side"
            );
        }
    }
    for key in [
        KEY_RESET_KEYBINDS,
        KEY_SIDEBAR_SECTION_PREV,
        KEY_SIDEBAR_SECTION_NEXT,
    ] {
        assert!(!key.contains("Alt"), "{key}");
    }
}

#[test]
fn shift_arrow_default_matches_terminal_event() {
    let config = Config::default();
    let event = KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT);
    assert!(keybind_matches(&config.keybind_prev, event));
    assert_eq!(host_action(&config, event), Some(KeybindAction::Prev));
    let download = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(
        host_action(&config, download),
        Some(KeybindAction::Download)
    );
    let custom = Config {
        keybind_download: "F7".into(),
        ..config
    };
    assert_eq!(host_action(&custom, download), None);
    assert_eq!(
        host_action(&custom, KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE)),
        Some(KeybindAction::Download)
    );
}

#[test]
fn template_uses_top_level_values_even_with_comments_quotes_and_crlf() {
    let source = r#"# 快捷键
keybind_download='Ctrl+Alt+D' # 保留注释
'keybind_prev'  = 'Alt+Left'
keybind_next = 'Alt+Right'
keybind_toggle_play_pause = 'Alt+Space'
keybind_toggle_mode = 'Alt+M'
keybind_fullscreen_eq_reset = 'Alt+R'
keybind_toggle_like_collapsed = 'Alt+L'
keybind_small_window_toggle = 'Alt+X'
keybind_download_fullscreen = 'Ctrl+D'
[cache]
keybind_prev = "Alt+Left"
"#
    .replace('\n', "\r\n");
    let output = rewrite_template(&source);
    let parsed: toml::Table = toml::from_str(&output).unwrap();
    assert_eq!(parsed["keybind_prev"].as_str(), Some("Shift+Left"));
    assert_eq!(parsed["keybind_download"].as_str(), Some("Ctrl+D"));
    assert_eq!(parsed["cache"]["keybind_prev"].as_str(), Some("Alt+Left"));
    assert!(output.contains("# 保留注释\r\n"));
    assert!(output.contains("keybind_download_fullscreen = 'Ctrl+D'\r\n"));
}
