//! The XDG desktop portal takes the native width of an X11 window id, which
//! is 32 bits on 32-bit targets.

use ashpd::WindowIdentifier;

pub(crate) fn window_identifier(x_window: u64) -> WindowIdentifier {
    WindowIdentifier::from_xid(x_window as std::os::raw::c_ulong)
}
