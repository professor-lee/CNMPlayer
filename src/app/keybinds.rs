use super::App;
use crate::data::config::Config;
use crate::data::keymap::{self, KeyView, SLOTS};
use crossterm::event::KeyEvent;

pub(super) use crate::data::keymap::KEY_RESET_KEYBINDS as RESERVED_RESET_KEYBIND;
pub(super) use crate::data::keymap::{key_event_to_keybind_text, keybind_matches};

pub(super) fn is_reserved_reset_combo(key: KeyEvent) -> bool {
    keybind_matches(RESERVED_RESET_KEYBIND, key)
}

impl App {
    pub(super) fn find_keybind_conflict(
        &self,
        current_index: usize,
        binding: &str,
    ) -> Option<usize> {
        let normalized = keymap::normalize_keybind_text(binding)?;
        let current_scope = SLOTS[current_index].scope;
        SLOTS.iter().enumerate().find_map(|(other_index, other)| {
            // 只在同一处生效的两个键才算冲突：主应用收藏与全屏收藏可以同为 L。
            if other_index == current_index || !current_scope.overlaps(other.scope) {
                return None;
            }
            keymap::normalize_keybind_text((other.get)(&self.config))
                .filter(|other| other.eq_ignore_ascii_case(&normalized))
                .map(|_| other_index)
        })
    }

    pub(super) fn keybind_name_for_index(&self, index: usize) -> String {
        keymap::slot_name(index, self.config.language, KeyView::Host)
    }

    pub(super) fn reset_keybinds_to_default(&mut self) {
        let defaults = Config::default();
        for slot in SLOTS {
            (slot.get_mut)(&mut self.config).clone_from((slot.get)(&defaults));
        }
    }
}
