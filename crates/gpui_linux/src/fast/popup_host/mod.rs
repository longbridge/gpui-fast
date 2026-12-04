//! Popups shown beyond a window (`gpui::Deferred::beyond_window`) on Linux:
//! an override-redirect window per popup on X11 ([`x11`]).

#[cfg(feature = "x11")]
pub(crate) mod x11;
