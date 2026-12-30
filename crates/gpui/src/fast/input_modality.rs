//! Which key presses switch a window to keyboard modality.
//!
//! Keyboard modality is what `Window::last_input_was_keyboard` reports: focus
//! rings show only in it, and hover is hidden while it lasts. Upstream switches
//! to it on every key press, so a shortcut such as `cmd-w` or `ctrl-c` makes a
//! focus ring appear on whatever a mouse click focused, even though the focus
//! did not move and the user is not navigating with the keyboard.
//!
//! Browsers decide `:focus-visible` the same way minus the shortcuts: a key
//! press held with the platform key (`cmd` / `super` / `win`) or `control` is a
//! command, not navigation, and leaves the modality as it was. `alt` and
//! `shift` still count: `alt` types characters on macOS and moves by word in
//! text, `shift-tab` moves focus. A key press that prefers character input
//! (AltGr on Windows reports `control` and `alt`) is typing, so it counts too.

use crate::{App, KeyDownEvent, Window, window::InputModality};

/// Whether `event` switches the window to keyboard modality.
pub(crate) fn counts_as_keyboard(event: &KeyDownEvent) -> bool {
    let modifiers = &event.keystroke.modifiers;
    event.prefer_character_input || !(modifiers.platform || modifiers.control)
}

/// Whether the last input was the keyboard, for what is not a view's to
/// depend on: the hovers a view was painted by are compared one by one.
#[inline(always)]
pub(crate) fn is_keyboard(window: &Window) -> bool {
    window.last_input_modality == InputModality::Keyboard
}

/// Draws the window again after its modality changed from `from`: the views
/// that asked for it, and those with an element whose hover it shows or hides.
/// Upstream refreshes the window, which draws every view from scratch.
pub(crate) fn changed(window: &mut Window, from: InputModality, cx: &mut App) {
    cx.ambient_changed::<crate::fast::dependencies::ambient::Modality>();
    // Reads of whether the last input was a touch are not recorded.
    if from == InputModality::Touch || window.last_input_was_touch() {
        window.refresh();
        return;
    }
    if !window.invalidator.not_drawing() || crate::fast::focus::refresh_if_untold(window) {
        return;
    }
    window.retained_state.modality_changed = true;
    crate::fast::focus::draw_again(window, &[]);
}

#[cfg(test)]
mod tests {
    use super::counts_as_keyboard;
    use crate::{KeyDownEvent, Keystroke};

    fn key_down(keystroke: &'static str, prefer_character_input: bool) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse(keystroke).unwrap(),
            is_held: false,
            prefer_character_input,
        }
    }

    #[test]
    fn navigation_and_typing_count() {
        for keystroke in [
            "tab",
            "shift-tab",
            "down",
            "enter",
            "space",
            "a",
            "alt-left",
        ] {
            assert!(
                counts_as_keyboard(&key_down(keystroke, false)),
                "{keystroke} counts"
            );
        }
    }

    #[test]
    fn shortcuts_do_not_count() {
        for keystroke in [
            "cmd-w",
            "cmd-c",
            "ctrl-c",
            "ctrl-w",
            "cmd-shift-p",
            "ctrl-tab",
        ] {
            assert!(
                !counts_as_keyboard(&key_down(keystroke, false)),
                "{keystroke} does not count"
            );
        }
    }

    #[test]
    fn altgr_typing_counts() {
        assert!(counts_as_keyboard(&key_down("ctrl-alt-q", true)));
    }
}
