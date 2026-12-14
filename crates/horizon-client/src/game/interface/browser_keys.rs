//! Publish the keys the active screen uses before the browser dispatches
//! the next keydown. Only the game knows which mappings are live.
#![cfg(target_os = "wasi")]

use super::{Game, Screen, gameplay_has_keyboard};
use horizon_client::{
    keybinds::{self, KeyBinds},
    title::Mode,
};
use std::cell::RefCell;
use winit::{keyboard::KeyCode, platform::browser::KeyboardShortcuts};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Title,
    ServerList,
    Menu,
    Text,
    Rebind,
    Container,
    Play,
}

impl Game<'_> {
    pub(super) fn sync_browser_shortcuts(&mut self) {
        let target = if self.screen == Screen::Options && self.options_waiting_for_key() {
            Target::Rebind
        } else if self.text_field_focused() {
            Target::Text
        } else if self.prompt_open()
            || self.pending_entry.is_some()
            || self.integrated_starting.is_some()
        {
            Target::Menu
        } else if self.screen == Screen::Playing
            && let Some(title) = &self.title
        {
            Target::title(&title.mode)
        } else if gameplay_has_keyboard(
            self.screen,
            self.title.is_some(),
            self.screen_over_playing(),
        ) && self.player.is_some()
            && !self.remote_screen_up()
            && !self.loading_overlay_preview_active()
        {
            Target::Play
        } else if matches!(self.screen, Screen::Inventory | Screen::Creative) {
            Target::Container
        } else {
            Target::Menu
        };
        target.publish(&self.settings.keys, self.debug_keys.modifier_down);
    }
}

impl Target {
    pub(super) fn title(mode: &Mode) -> Self {
        match mode {
            Mode::Main => Self::Title,
            Mode::Multiplayer(horizon_client::multiplayer::Screen::List { .. }) => Self::ServerList,
            _ => Self::Menu,
        }
    }

    pub(super) fn publish(self, keys: &KeyBinds, debug: bool) {
        // There is one canvas per game worker. Keep the cache here so opening
        // a world, changing a binding and resetting all bindings use one path.
        thread_local! {
            static LAST: RefCell<Option<(Target, bool, KeyBinds)>> = const { RefCell::new(None) };
        }
        LAST.with_borrow_mut(|last| {
            if last
                .as_ref()
                .is_some_and(|(t, d, k)| *t == self && *d == debug && k == keys)
            {
                return;
            }
            *last = Some((self, debug, keys.clone()));
            self.shortcuts(keys, debug).publish();
        });
    }

    fn shortcuts(self, keys: &KeyBinds, debug: bool) -> KeyboardShortcuts {
        let mut result = KeyboardShortcuts {
            editing: self == Self::Text,
            rebinding: self == Self::Rebind,
            ..Default::default()
        };
        if self != Self::Title {
            result.plain.push(KeyCode::Escape);
        }
        if self == Self::ServerList {
            // JoinMultiplayerScreen refreshes with F5 regardless of the
            // gameplay binding for changing perspective.
            result.plain.push(KeyCode::F5);
        }
        for &(name, _, category) in keybinds::all_mappings() {
            let slot = name.starts_with("key.hotbar.");
            let active = match name {
                "key.fullscreen" | "key.screenshot" => true,
                "key.debug.modifier" | "key.debug.overlay" => !result.editing,
                _ if category == "debug" => debug,
                _ if self == Self::Container => {
                    slot || matches!(
                        name,
                        "key.inventory"
                            | "key.drop"
                            | "key.swapOffhand"
                            | "key.pickItem"
                            | "key.chat"
                    )
                }
                _ => self == Self::Play,
            };
            if !active {
                continue;
            }
            let Some(code) = keybinds::key_code(keys.get(name)) else {
                continue; // Unbound or mapped to a mouse button.
            };
            result.plain.push(code);
            // A held movement or action key can combine with other play
            // controls. Opening chat (T) or advancements (L) is not such a
            // combination. Ctrl+T and Ctrl+L still belong to the browser.
            if self == Self::Play
                && (matches!(category, "movement" | "gameplay")
                    || slot
                    || matches!(name, "key.drop" | "key.swapOffhand" | "key.inventory"))
            {
                result.combinable.push(code);
            }
            // Dropping a whole stack works even with Sprint moved off Ctrl.
            if name == "key.drop" {
                result.control.push(code);
            }
        }
        result
    }
}
