//! Opens a window with `focus: false` without taking the keyboard.
//!
//! Upstream does not read `WindowOptions::focus` on X11, so the window manager
//! focuses such a window as it does any new one. EWMH has a window ask not to
//! be focused when it is mapped with a `_NET_WM_USER_TIME` of 0. That only
//! covers the mapping: a click or `Window::activate_window` still focuses it.

use gpui::WindowKind;
use x11rb::{
    protocol::xproto::{self, AtomEnum, ConnectionExt as _, PropMode},
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};

use crate::linux::{check_reply, get_reply};

/// Called before `window` is mapped for the first time.
pub(crate) fn created(
    xcb: &XCBConnection,
    window: xproto::Window,
    focus: bool,
    kind: &WindowKind,
) -> anyhow::Result<()> {
    if !stays_unfocused(focus, kind) {
        return Ok(());
    }
    let user_time = get_reply(
        || "X11 InternAtom for _NET_WM_USER_TIME failed.",
        xcb.intern_atom(false, b"_NET_WM_USER_TIME"),
    )?
    .atom;
    check_reply(
        || "X11 ChangeProperty for _NET_WM_USER_TIME failed.",
        xcb.change_property32(
            PropMode::REPLACE,
            window,
            user_time,
            AtomEnum::CARDINAL,
            &[0],
        ),
    )
}

/// Window managers never focus a `PopUp`: it is override-redirect.
fn stays_unfocused(focus: bool, kind: &WindowKind) -> bool {
    !focus && *kind != WindowKind::PopUp
}

#[cfg(test)]
mod tests {
    use super::stays_unfocused;
    use gpui::WindowKind;

    #[test]
    fn only_managed_windows_opened_without_focus_stay_unfocused() {
        for kind in [WindowKind::Normal, WindowKind::Floating, WindowKind::Dialog] {
            assert!(stays_unfocused(false, &kind), "{kind:?}");
            assert!(!stays_unfocused(true, &kind), "{kind:?}");
        }
        assert!(!stays_unfocused(false, &WindowKind::PopUp));
    }
}
