//! Opens a `PopUp` window exactly where it is asked for.
//!
//! Upstream creates every window 2 px to the right of its bounds, and moves
//! one that ends up at (0, 0) by 2 px, to work around content drawn outside
//! the window under some window managers. A window manager places a normal
//! window again anyway, but a `PopUp` is override-redirect: it stays 2 px to
//! the right, and an overlay covering a monitor reaches into the next one.

use gpui::WindowKind;

/// How far to the right of its bounds a window is created, in device pixels.
pub(crate) fn offset(kind: &WindowKind) -> i32 {
    if *kind == WindowKind::PopUp { 0 } else { 2 }
}

#[cfg(test)]
mod tests {
    use super::offset;
    use gpui::WindowKind;

    #[test]
    fn only_a_popup_opens_exactly_at_its_bounds() {
        assert_eq!(offset(&WindowKind::PopUp), 0);
        for kind in [WindowKind::Normal, WindowKind::Floating, WindowKind::Dialog] {
            assert_eq!(offset(&kind), 2, "{kind:?}");
        }
    }
}
