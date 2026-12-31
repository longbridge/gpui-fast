//! `WindowBackgroundAppearance::Blurred` on Windows 10 and Windows 11.
//!
//! Upstream blurs through the accent policy of `SetWindowCompositionAttribute`,
//! an undocumented Windows 10 API. It blurs what is behind the window but adds
//! none of acrylic's tint, luminosity or noise, so content drawn over it reads
//! only where whatever is behind the window happens to contrast with it: dark
//! text over a dark window behind disappears. Windows 11 22H2 (build 22621)
//! documents acrylic as a system backdrop, `DWMSBT_TRANSIENTWINDOW`, the
//! material its own menus and flyouts use, tinted for the light or dark theme.
//! Builds before it keep upstream's accent policy.
//!
//! A system backdrop stays on the window until something replaces it, so the
//! appearances that draw none (`Opaque`, `Transparent`) put it back to
//! `DWMSBT_AUTO`, the default. That also removes a Mica backdrop the window
//! had before, which upstream leaves in place.
//!
//! On builds before 22621 (Windows 10 and Windows 11 21H2), `Blurred` falls
//! back to `ACCENT_ENABLE_ACRYLICBLURBEHIND`. Unlike `DWMWA_SYSTEMBACKDROP_TYPE`,
//! that accent policy blurs the entire HWND rectangle rather than clipping to
//! the visible frame, so the invisible non-client resize borders left on the
//! left, right, and bottom by `DefWindowProcW(WM_NCCALCSIZE)` show up as raw
//! untinted translucent strips around a custom-title-bar window. Collapsing
//! those windowed non-client borders to zero while accent blur is active aligns
//! the painted client surface with the blurred HWND bounds, while preserving
//! the native DWM drop shadow via `DwmExtendFrameIntoClientArea` and handling
//! edge/corner resizing along an interior band in `WM_NCHITTEST`. Maximized
//! windows keep `DefWindowProcW`'s frame inset so their off-screen overhang
//! stays clipped to the monitor work area.

use std::cell::Cell;
use std::sync::OnceLock;

use gpui::WindowBackgroundAppearance;
use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::{
        Dwm::{
            DWM_SYSTEMBACKDROP_TYPE, DWMSBT_AUTO, DWMSBT_TRANSIENTWINDOW,
            DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        },
        Gdi::ClientToScreen,
    },
    UI::{
        Controls::MARGINS,
        WindowsAndMessaging::{
            GetClientRect, GetWindowPlacement, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT,
            HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsIconic,
            IsWindowVisible, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SWP_NOZORDER, SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT,
        },
    },
};

use crate::{HiLoWord, WindowBorderOffset, WindowsWindowInner};

/// The first Windows 10 build with `ACCENT_ENABLE_ACRYLICBLURBEHIND`.
const ACRYLIC_ACCENT_MIN_BUILD: u32 = 17763;

/// The first Windows 11 build with `DWMWA_SYSTEMBACKDROP_TYPE`.
const SYSTEM_BACKDROP_BUILD: u32 = 22621;

/// Logical thickness of the interior resize grab band when the windowed
/// non-client frame has been collapsed for pre-22621 acrylic blur.
const INTERIOR_RESIZE_BAND_PX: f32 = 6.0;

/// Per-window state for the pre-22621 acrylic borderless frame adjustment.
#[derive(Debug, Default)]
pub(crate) struct BackdropFrame {
    borderless_frame: Cell<bool>,
}

/// Blurs what is behind the window: acrylic where the system backdrop exists,
/// upstream's accent policy before it.
pub(crate) fn blur(hwnd: HWND, build_number: u32) {
    if has_system_backdrop() {
        // Drop an accent policy an earlier appearance set, so only the backdrop draws.
        crate::window::set_window_composition_attribute(hwnd, build_number, None, 0);
        set_system_backdrop(hwnd, DWMSBT_TRANSIENTWINDOW);
    } else {
        crate::window::set_window_composition_attribute(hwnd, build_number, Some((0, 0, 0, 0)), 4);
    }
}

/// Removes a system backdrop an earlier appearance set.
pub(crate) fn clear(hwnd: HWND) {
    if has_system_backdrop() {
        set_system_backdrop(hwnd, DWMSBT_AUTO);
    }
}

/// Whether a custom-title-bar window uses the pre-22621 acrylic accent policy
/// and therefore collapses its windowed non-client borders so acrylic does not
/// bleed outside the painted client surface.
pub(crate) fn uses_borderless_accent_blur(
    build_number: u32,
    hide_title_bar: bool,
    background_appearance: WindowBackgroundAppearance,
) -> bool {
    hide_title_bar
        && background_appearance == WindowBackgroundAppearance::Blurred
        && (ACRYLIC_ACCENT_MIN_BUILD..SYSTEM_BACKDROP_BUILD).contains(&build_number)
}

/// Synchronizes the window's non-client frame mode after a background
/// appearance change, preserving the client area's screen position and size.
pub(crate) fn sync_frame(
    window: &WindowsWindowInner,
    background_appearance: WindowBackgroundAppearance,
) {
    if window.destroyed.get() {
        return;
    }
    let next_borderless = uses_borderless_accent_blur(
        window.windows_build_number,
        window.hide_title_bar,
        background_appearance,
    );
    let prev_borderless = window.state.fast_backdrop.borderless_frame.get();
    if prev_borderless == next_borderless {
        return;
    }

    let hwnd = window.hwnd;
    let is_fullscreen = window.state.is_fullscreen();
    let is_maximized = window.state.is_maximized();
    let is_iconic = unsafe { IsIconic(hwnd) }.as_bool();
    let old_sides = sides_for_mode(prev_borderless, &window.state.border_offset);
    let new_sides = sides_for_mode(next_borderless, &window.state.border_offset);

    let preserved_client = (!is_fullscreen && !is_maximized && !is_iconic)
        .then(|| {
            let mut client_rect = RECT::default();
            let mut client_origin = POINT::default();
            let ok = unsafe {
                GetClientRect(hwnd, &mut client_rect).is_ok()
                    && ClientToScreen(hwnd, &mut client_origin).as_bool()
            };
            (ok && client_rect.right > client_rect.left && client_rect.bottom > client_rect.top)
                .then_some((client_origin, client_rect))
        })
        .flatten();

    window
        .state
        .fast_backdrop
        .borderless_frame
        .set(next_borderless);

    // Extending the DWM frame by 1 px keeps the native drop shadow alive on
    // Windows 10 once `WM_NCCALCSIZE` leaves zero non-client borders.
    let margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 0,
        cyBottomHeight: if next_borderless { 1 } else { 0 },
    };
    unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) }.log_err();

    if let Some((origin, client_rect)) = preserved_client {
        let target = outer_rect_for_client(origin, client_rect, new_sides);
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                target.left,
                target.top,
                target.right - target.left,
                target.bottom - target.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        }
        .log_err();
    } else {
        // Keep the saved normal rect aligned with the new border thickness so
        // restoring a visible maximized or minimized window preserves its
        // client bounds without accidentally showing a hidden window.
        if (is_maximized || is_iconic) && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok() {
                placement.rcNormalPosition = adjust_rect_for_border_transition(
                    placement.rcNormalPosition,
                    old_sides,
                    new_sides,
                );
                unsafe { SetWindowPlacement(hwnd, &placement) }.log_err();
            }
        }
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        }
        .log_err();
    }
}

/// Returns the effective windowed border offset between the outer HWND rect and
/// the client area: zeroed while the pre-22621 borderless acrylic frame is
/// active, and the native OS frame offset otherwise.
pub(crate) fn windowed_border_offset(
    frame: &BackdropFrame,
    native_offset: &WindowBorderOffset,
) -> WindowBorderOffset {
    if frame.borderless_frame.get() {
        WindowBorderOffset::default()
    } else {
        native_offset.clone()
    }
}

/// Handles `WM_NCCALCSIZE` for a windowed pre-22621 `Blurred` window with a
/// custom title bar by leaving `rgrc[0]` equal to the full window rect.
pub(crate) fn calc_client_size(window: &WindowsWindowInner) -> Option<isize> {
    if !window.state.fast_backdrop.borderless_frame.get() || window.state.is_maximized() {
        return None;
    }
    Some(0)
}

/// Handles `WM_NCHITTEST` resize edges along an interior band when the windowed
/// non-client borders are collapsed for pre-22621 acrylic blur.
///
/// Returns `None` when borderless accent blur is not active so the caller falls
/// through to upstream's theme caption hit test; returns `Some(hit)` when
/// active (either a resize edge/corner or `drag_area` for the interior).
pub(crate) fn hit_test_resize_border(
    window: &WindowsWindowInner,
    handle: HWND,
    lparam: LPARAM,
    drag_area: Option<isize>,
) -> Option<Option<isize>> {
    if !window.state.fast_backdrop.borderless_frame.get() {
        return None;
    }

    let mut rect = RECT::default();
    if unsafe { GetWindowRect(handle, &mut rect) }
        .log_err()
        .is_none()
    {
        return Some(drag_area);
    }

    let x = i32::from(lparam.signed_loword()) - rect.left;
    let y = i32::from(lparam.signed_hiword()) - rect.top;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let (native_frame, _, _, _) = window.state.border_offset.sides();
    let band = resize_border_band(native_frame, window.state.scale_factor.get());

    if let Some(edge) = hit_test_interior_resize(x, y, width, height, band) {
        Some(Some(edge as isize))
    } else {
        Some(drag_area)
    }
}

fn sides_for_mode(borderless: bool, native_offset: &WindowBorderOffset) -> (i32, i32, i32, i32) {
    if borderless {
        (0, 0, 0, 0)
    } else {
        native_offset.sides()
    }
}

fn resize_border_band(native_frame: i32, scale_factor: f32) -> i32 {
    let scaled = (INTERIOR_RESIZE_BAND_PX * scale_factor.max(1.0)).round() as i32;
    let band = if native_frame > 0 {
        native_frame.min(scaled)
    } else {
        scaled
    };
    band.max(1)
}

fn hit_test_interior_resize(x: i32, y: i32, width: i32, height: i32, band: i32) -> Option<u32> {
    if width <= 0 || height <= 0 || !(0..width).contains(&x) || !(0..height).contains(&y) {
        return None;
    }
    let horizontal_band = band.clamp(1, (width / 2).max(1));
    let vertical_band = band.clamp(1, (height / 2).max(1));
    let left = x < horizontal_band;
    let right = !left && x >= width - horizontal_band;
    let top = y < vertical_band;
    let bottom = !top && y >= height - vertical_band;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(HTTOPLEFT),
        (_, true, true, _) => Some(HTTOPRIGHT),
        (true, _, _, true) => Some(HTBOTTOMLEFT),
        (_, true, _, true) => Some(HTBOTTOMRIGHT),
        (true, _, _, _) => Some(HTLEFT),
        (_, true, _, _) => Some(HTRIGHT),
        (_, _, true, _) => Some(HTTOP),
        (_, _, _, true) => Some(HTBOTTOM),
        (false, false, false, false) => None,
    }
}

fn outer_rect_for_client(origin: POINT, client_rect: RECT, sides: (i32, i32, i32, i32)) -> RECT {
    let width = client_rect.right - client_rect.left;
    let height = client_rect.bottom - client_rect.top;
    RECT {
        left: origin.x - sides.0,
        top: origin.y - sides.1,
        right: origin.x + width + sides.2,
        bottom: origin.y + height + sides.3,
    }
}

fn adjust_rect_for_border_transition(
    rect: RECT,
    old_sides: (i32, i32, i32, i32),
    new_sides: (i32, i32, i32, i32),
) -> RECT {
    RECT {
        left: rect.left + (old_sides.0 - new_sides.0),
        top: rect.top + (old_sides.1 - new_sides.1),
        right: rect.right - (old_sides.2 - new_sides.2),
        bottom: rect.bottom - (old_sides.3 - new_sides.3),
    }
}

fn set_system_backdrop(hwnd: HWND, backdrop: DWM_SYSTEMBACKDROP_TYPE) {
    // SAFETY: the attribute's value is a DWM_SYSTEMBACKDROP_TYPE, read for its size.
    let result = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const _,
            std::mem::size_of_val(&backdrop) as u32,
        )
    };
    if let Err(error) = result {
        log::warn!(
            "Setting the system backdrop to {} failed: {error}",
            backdrop.0
        );
    }
}

/// Whether this Windows has `DWMWA_SYSTEMBACKDROP_TYPE`, asked once per process.
fn has_system_backdrop() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        let mut version = unsafe { std::mem::zeroed() };
        let status = unsafe { windows::Wdk::System::SystemServices::RtlGetVersion(&mut version) };
        status.is_ok() && version.dwBuildNumber >= SYSTEM_BACKDROP_BUILD
    })
}

#[cfg(test)]
mod tests {
    use gpui::WindowBackgroundAppearance;
    use windows::Win32::{
        Foundation::{POINT, RECT},
        UI::WindowsAndMessaging::{
            HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
        },
    };

    use super::{
        ACRYLIC_ACCENT_MIN_BUILD, BackdropFrame, SYSTEM_BACKDROP_BUILD,
        adjust_rect_for_border_transition, hit_test_interior_resize, outer_rect_for_client,
        resize_border_band, uses_borderless_accent_blur, windowed_border_offset,
    };
    use crate::WindowBorderOffset;

    #[test]
    fn borderless_accent_blur_targets_only_pre_22621_custom_titlebar_blurred_windows() {
        assert!(!uses_borderless_accent_blur(
            ACRYLIC_ACCENT_MIN_BUILD - 1,
            true,
            WindowBackgroundAppearance::Blurred,
        ));
        assert!(uses_borderless_accent_blur(
            ACRYLIC_ACCENT_MIN_BUILD,
            true,
            WindowBackgroundAppearance::Blurred,
        ));
        assert!(uses_borderless_accent_blur(
            19045,
            true,
            WindowBackgroundAppearance::Blurred,
        ));
        assert!(uses_borderless_accent_blur(
            SYSTEM_BACKDROP_BUILD - 1,
            true,
            WindowBackgroundAppearance::Blurred,
        ));
        assert!(!uses_borderless_accent_blur(
            SYSTEM_BACKDROP_BUILD,
            true,
            WindowBackgroundAppearance::Blurred,
        ));
        assert!(!uses_borderless_accent_blur(
            26100,
            true,
            WindowBackgroundAppearance::Blurred,
        ));
        assert!(!uses_borderless_accent_blur(
            19045,
            false,
            WindowBackgroundAppearance::Blurred,
        ));
        for appearance in [
            WindowBackgroundAppearance::Opaque,
            WindowBackgroundAppearance::Transparent,
            WindowBackgroundAppearance::MicaBackdrop,
            WindowBackgroundAppearance::MicaAltBackdrop,
        ] {
            assert!(!uses_borderless_accent_blur(19045, true, appearance));
        }
    }

    #[test]
    fn windowed_border_offset_zeroes_only_when_borderless_frame_is_active() {
        let native = WindowBorderOffset::default();
        native.left_offset.set(8);
        native.top_offset.set(0);
        native.width_offset.set(16);
        native.height_offset.set(8);

        let frame = BackdropFrame::default();
        assert_eq!(
            windowed_border_offset(&frame, &native).sides(),
            (8, 0, 8, 8)
        );

        frame.borderless_frame.set(true);
        assert_eq!(
            windowed_border_offset(&frame, &native).sides(),
            (0, 0, 0, 0)
        );
        // Native frame stays intact for maximized DPI calculations and hit testing.
        assert_eq!(native.sides(), (8, 0, 8, 8));
    }

    #[test]
    fn resize_border_band_scales_with_dpi_and_respects_native_frame() {
        assert_eq!(resize_border_band(8, 1.0), 6);
        assert_eq!(resize_border_band(10, 1.25), 8);
        assert_eq!(resize_border_band(12, 1.5), 9);
        assert_eq!(resize_border_band(16, 2.0), 12);
        assert_eq!(resize_border_band(3, 1.0), 3);
        assert_eq!(resize_border_band(0, 1.0), 6);
    }

    #[test]
    fn interior_resize_hit_test_covers_all_edges_and_corners() {
        let (w, h, band) = (800, 600, 6);
        assert_eq!(hit_test_interior_resize(0, 0, w, h, band), Some(HTTOPLEFT));
        assert_eq!(
            hit_test_interior_resize(w - 1, 0, w, h, band),
            Some(HTTOPRIGHT)
        );
        assert_eq!(
            hit_test_interior_resize(0, h - 1, w, h, band),
            Some(HTBOTTOMLEFT)
        );
        assert_eq!(
            hit_test_interior_resize(w - 1, h - 1, w, h, band),
            Some(HTBOTTOMRIGHT)
        );
        assert_eq!(hit_test_interior_resize(2, 200, w, h, band), Some(HTLEFT));
        assert_eq!(
            hit_test_interior_resize(w - 2, 200, w, h, band),
            Some(HTRIGHT)
        );
        assert_eq!(hit_test_interior_resize(200, 2, w, h, band), Some(HTTOP));
        assert_eq!(
            hit_test_interior_resize(200, h - 2, w, h, band),
            Some(HTBOTTOM)
        );
        assert_eq!(hit_test_interior_resize(200, 200, w, h, band), None);
        assert_eq!(hit_test_interior_resize(-1, 200, w, h, band), None);
        assert_eq!(hit_test_interior_resize(w, 200, w, h, band), None);
        assert_eq!(hit_test_interior_resize(0, 0, 0, 0, band), None);
    }

    #[test]
    fn border_transitions_preserve_client_rect() {
        let origin = POINT { x: 100, y: 120 };
        let client = RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        };
        let native_sides = (8, 0, 8, 8);
        let borderless_sides = (0, 0, 0, 0);

        let opaque_outer = outer_rect_for_client(origin, client, native_sides);
        assert_eq!(
            (
                opaque_outer.left,
                opaque_outer.top,
                opaque_outer.right,
                opaque_outer.bottom,
            ),
            (92, 120, 1108, 928)
        );

        let blurred_outer = outer_rect_for_client(origin, client, borderless_sides);
        assert_eq!(
            (
                blurred_outer.left,
                blurred_outer.top,
                blurred_outer.right,
                blurred_outer.bottom,
            ),
            (100, 120, 1100, 920)
        );

        let to_blurred =
            adjust_rect_for_border_transition(opaque_outer, native_sides, borderless_sides);
        assert_eq!(
            (
                to_blurred.left,
                to_blurred.top,
                to_blurred.right,
                to_blurred.bottom,
            ),
            (
                blurred_outer.left,
                blurred_outer.top,
                blurred_outer.right,
                blurred_outer.bottom,
            )
        );

        let back_to_opaque =
            adjust_rect_for_border_transition(to_blurred, borderless_sides, native_sides);
        assert_eq!(
            (
                back_to_opaque.left,
                back_to_opaque.top,
                back_to_opaque.right,
                back_to_opaque.bottom,
            ),
            (
                opaque_outer.left,
                opaque_outer.top,
                opaque_outer.right,
                opaque_outer.bottom,
            )
        );
    }
}
