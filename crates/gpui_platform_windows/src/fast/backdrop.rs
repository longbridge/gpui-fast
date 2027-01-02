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
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::{
            Dwm::{
                DWM_SYSTEMBACKDROP_TYPE, DWMSBT_AUTO, DWMSBT_TRANSIENTWINDOW,
                DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
            },
            Gdi::ClientToScreen,
        },
        System::LibraryLoader::{GetModuleHandleA, GetProcAddress},
        UI::{
            Controls::MARGINS,
            WindowsAndMessaging::{
                GetClientRect, GetWindowPlacement, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT,
                HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsIconic,
                IsWindowVisible, IsZoomed, SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE, SWP_FRAMECHANGED,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPlacement,
                SetWindowPos, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
            },
        },
    },
    core::{BOOL, PCSTR},
};

use crate::{HiLoWord, StyleAndBounds, WindowBorderOffset, WindowsWindowInner};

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
    /// Deferred inset `(left, top, right, bottom)` to apply to
    /// `WINDOWPLACEMENT::rcNormalPosition` once a hidden maximized/minimized,
    /// fullscreen-over-maximized, or snapped (arranged) window can commit it
    /// safely. Keeping it here avoids calling `SetWindowPlacement` on a hidden
    /// or snapped window — which would show a hidden window early or end a
    /// snap — while letting `calculate_window_bounds` report the exact
    /// restored bounds immediately.
    pending_normal_rect_inset: Cell<(i32, i32, i32, i32)>,
    /// Outer `(width, height)` of the unadjusted `rcNormalPosition` captured
    /// when `pending_normal_rect_inset` became non-zero, so flushing on
    /// restore only adjusts rects that came from that stale normal rect.
    pending_stale_normal_size: Cell<Option<(i32, i32)>>,
    /// True while inside Win32's modal size/move (or menu) loop, so unsnapping
    /// mid-drag defers the pending inset until the drag ends and won't be
    /// overwritten by `DefWindowProcW`'s drag rect.
    in_size_move: Cell<bool>,
    /// True if `WM_SIZING` fired during the current size/move loop, meaning
    /// the user interactively resized the window under the active frame.
    saw_sizing: Cell<bool>,
    /// True while `sync_frame_mode` is running its own `SetWindowPos`, so a
    /// synchronous `WM_SIZE` cannot flush a freshly queued inset early.
    in_sync_frame: Cell<bool>,
}

struct SyncFrameGuard<'a>(&'a BackdropFrame);

impl<'a> SyncFrameGuard<'a> {
    fn enter(frame: &'a BackdropFrame) -> Self {
        frame.in_sync_frame.set(true);
        Self(frame)
    }
}

impl Drop for SyncFrameGuard<'_> {
    fn drop(&mut self) {
        self.0.in_sync_frame.set(false);
    }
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
    sync_frame_mode(window, next_borderless);
}

fn sync_frame_mode(window: &WindowsWindowInner, next_borderless: bool) {
    let prev_borderless = window.state.fast_backdrop.borderless_frame.get();
    if prev_borderless == next_borderless {
        return;
    }

    let hwnd = window.hwnd;
    let is_fullscreen = window.state.is_fullscreen();
    let is_iconic = unsafe { IsIconic(hwnd) }.as_bool();
    // `IsZoomed` is false while a maximized window is minimized.
    let is_zoomed =
        unsafe { IsZoomed(hwnd) }.as_bool() || (is_iconic && restores_to_maximized(hwnd));
    let is_maximized = !is_fullscreen && is_zoomed;
    let is_arranged = !is_fullscreen && !is_maximized && !is_iconic && is_window_arranged(hwnd);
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
        if is_arranged {
            // A snapped window's `rcNormalPosition` keeps its pre-snap normal
            // rect and is not updated by `SetWindowPos` on the live snapped
            // frame. Hold the border delta until the window leaves the snap
            // rather than calling `SetWindowPlacement`, which would end it.
            queue_normal_rect_inset(hwnd, &window.state.fast_backdrop, old_sides, new_sides);
        } else {
            // Any deferred normal-rect inset is superseded once the live
            // non-arranged windowed HWND is positioned explicitly from its
            // current client rect.
            clear_pending_normal_rect(&window.state.fast_backdrop);
        }
        let target = outer_rect_for_client(origin, client_rect, new_sides);
        let _guard = SyncFrameGuard::enter(&window.state.fast_backdrop);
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
        if is_fullscreen {
            if let Some(saved) = window.state.fullscreen.get() {
                if !is_zoomed {
                    // Opened or entered fullscreen from a windowed state:
                    // `saved` holds the windowed outer rect that leaving
                    // fullscreen will put back.
                    window
                        .state
                        .fullscreen
                        .set(Some(adjust_style_and_bounds(saved, old_sides, new_sides)));
                } else {
                    // Entered fullscreen from a maximized window: `saved` holds
                    // the maximized overhang rect (which stays inset by the
                    // native frame), while the underlying `rcNormalPosition`
                    // still tracks the windowed outer rect.
                    queue_normal_rect_inset(
                        hwnd,
                        &window.state.fast_backdrop,
                        old_sides,
                        new_sides,
                    );
                }
            }
        } else if is_maximized || is_iconic || is_arranged {
            queue_normal_rect_inset(hwnd, &window.state.fast_backdrop, old_sides, new_sides);
            let _ = flush_pending_normal_rect(window);
        }

        let _guard = SyncFrameGuard::enter(&window.state.fast_backdrop);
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

/// Marks entry into Win32's modal size/move (or menu) loop so a pending
/// `rcNormalPosition` inset is held until the drag finishes instead of being
/// applied mid-drag where `DefWindowProcW` would overwrite it.
pub(crate) fn on_enter_size_move(window: &WindowsWindowInner) {
    window.state.fast_backdrop.in_size_move.set(true);
    window.state.fast_backdrop.saw_sizing.set(false);
}

/// Notes that the user interactively resized the window during the current
/// size/move loop.
pub(crate) fn on_sizing(window: &WindowsWindowInner) -> Option<isize> {
    window.state.fast_backdrop.saw_sizing.set(true);
    None
}

/// Ends the modal size/move (or menu) loop and flushes any deferred
/// `rcNormalPosition` inset once the window is no longer snapped.
pub(crate) fn on_exit_size_move(window: &WindowsWindowInner) {
    let frame = &window.state.fast_backdrop;
    frame.in_size_move.set(false);
    let saw_sizing = frame.saw_sizing.replace(false);
    if window.destroyed.get() || window.state.is_fullscreen() {
        return;
    }
    let hwnd = window.hwnd;
    if saw_sizing
        && !window.state.is_maximized()
        && !unsafe { IsIconic(hwnd) }.as_bool()
        && !is_window_arranged(hwnd)
    {
        // Resizing a snapped window's edge out of the snap replaces
        // `rcNormalPosition` with a fresh rect sized for the active frame.
        clear_pending_normal_rect(frame);
        return;
    }
    let _ = flush_pending_normal_rect(window);
}

/// Applies any deferred `rcNormalPosition` inset once the window is visible,
/// out of fullscreen, out of an active size/move loop, and no longer arranged.
///
/// Returns `true` if a restored window had its live outer rect resized
/// synchronously (which delivers a fresh `WM_SIZE` with the final client
/// dimensions).
pub(crate) fn flush_pending_normal_rect(window: &WindowsWindowInner) -> bool {
    let frame = &window.state.fast_backdrop;
    if window.destroyed.get()
        || window.state.is_fullscreen()
        || frame.in_sync_frame.get()
        || frame.in_size_move.get()
    {
        return false;
    }
    let inset = frame.pending_normal_rect_inset.get();
    if inset == (0, 0, 0, 0) {
        return false;
    }
    let hwnd = window.hwnd;
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return false;
    }

    let is_maximized = window.state.is_maximized();
    let is_iconic = unsafe { IsIconic(hwnd) }.as_bool();
    if is_maximized || is_iconic {
        clear_pending_normal_rect(frame);
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok() {
            placement.rcNormalPosition = apply_inset(placement.rcNormalPosition, inset);
            if is_iconic && placement.showCmd == SW_SHOWMINIMIZED.0 as u32 {
                placement.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
            }
            unsafe { SetWindowPlacement(hwnd, &placement) }.log_err();
        }
        false
    } else if is_window_arranged(hwnd) {
        false
    } else {
        let stale_normal_size = frame.pending_stale_normal_size.get();
        clear_pending_normal_rect(frame);
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
            let applied = restored_inset_for_size(rect_size(rect), stale_normal_size, inset);
            if applied == (0, 0, 0, 0) {
                return false;
            }
            let target = apply_inset(rect, applied);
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
            true
        } else {
            false
        }
    }
}

/// Applies any deferred `rcNormalPosition` inset to `rect` so
/// `calculate_window_bounds` reports the exact restored bounds even before a
/// hidden maximized window is shown.
pub(crate) fn effective_normal_rect(frame: &BackdropFrame, rect: RECT) -> RECT {
    apply_inset(rect, frame.pending_normal_rect_inset.get())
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

/// Whether `hwnd` is currently snapped/arranged by the Windows shell.
///
/// Uses `user32!IsWindowArranged` (available since Windows 10 1903, build
/// 18362) and falls back on earlier builds to comparing the live outer rect's
/// size against `WINDOWPLACEMENT::rcNormalPosition`'s size (comparing sizes
/// avoids workspace-vs-screen origin differences).
fn is_window_arranged(hwnd: HWND) -> bool {
    type IsWindowArrangedFn = unsafe extern "system" fn(HWND) -> BOOL;
    static IS_WINDOW_ARRANGED: OnceLock<Option<IsWindowArrangedFn>> = OnceLock::new();
    let func = *IS_WINDOW_ARRANGED.get_or_init(|| unsafe {
        let user32 = GetModuleHandleA(PCSTR::from_raw(c"user32.dll".as_ptr().cast())).ok()?;
        let proc = GetProcAddress(user32, PCSTR::from_raw(c"IsWindowArranged".as_ptr().cast()))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            IsWindowArrangedFn,
        >(proc))
    });
    if let Some(is_window_arranged) = func {
        return unsafe { is_window_arranged(hwnd) }.as_bool();
    }
    let mut window_rect = RECT::default();
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowRect(hwnd, &mut window_rect) }.is_ok()
        && unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok()
        && rects_differ_in_size(window_rect, placement.rcNormalPosition)
}

fn rect_size(rect: RECT) -> (i32, i32) {
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn rects_differ_in_size(a: RECT, b: RECT) -> bool {
    rect_size(a) != rect_size(b)
}

fn normal_rect_size(hwnd: HWND) -> Option<(i32, i32)> {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }
        .is_ok()
        .then(|| rect_size(placement.rcNormalPosition))
}

fn clear_pending_normal_rect(frame: &BackdropFrame) {
    frame.pending_normal_rect_inset.set((0, 0, 0, 0));
    frame.pending_stale_normal_size.set(None);
}

/// Whether restoring the minimized `hwnd` maximizes it again.
fn restores_to_maximized(hwnd: HWND) -> bool {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok()
        && placement.flags.contains(WPF_RESTORETOMAXIMIZED)
}

fn queue_normal_rect_inset(
    hwnd: HWND,
    frame: &BackdropFrame,
    old_sides: (i32, i32, i32, i32),
    new_sides: (i32, i32, i32, i32),
) {
    let stale_size = (frame.pending_normal_rect_inset.get() == (0, 0, 0, 0))
        .then(|| normal_rect_size(hwnd))
        .flatten();
    queue_normal_rect_inset_with_size(frame, stale_size, old_sides, new_sides);
}

fn queue_normal_rect_inset_with_size(
    frame: &BackdropFrame,
    stale_size: Option<(i32, i32)>,
    old_sides: (i32, i32, i32, i32),
    new_sides: (i32, i32, i32, i32),
) {
    let current = frame.pending_normal_rect_inset.get();
    if current == (0, 0, 0, 0) {
        frame.pending_stale_normal_size.set(stale_size);
    }
    let next = accumulate_inset(current, old_sides, new_sides);
    frame.pending_normal_rect_inset.set(next);
    if next == (0, 0, 0, 0) {
        frame.pending_stale_normal_size.set(None);
    }
}

/// Resolves which axes of a deferred `rcNormalPosition` inset still apply to
/// `actual_size` once a window lands in a non-arranged, non-maximized state.
///
/// Axes that still match `stale_normal_size` came from the unadjusted
/// `rcNormalPosition` and receive their inset; axes already at the adjusted
/// target size (for instance, clamped by `WM_GETMINMAXINFO`) are left alone;
/// any unrelated size (explicit resize or fullscreen restore) skips the inset.
fn restored_inset_for_size(
    actual_size: (i32, i32),
    stale_normal_size: Option<(i32, i32)>,
    inset: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let Some((stale_w, stale_h)) = stale_normal_size else {
        return inset;
    };
    let target_w = stale_w - inset.0 - inset.2;
    let target_h = stale_h - inset.1 - inset.3;

    let horiz = if actual_size.0 == stale_w {
        (inset.0, inset.2)
    } else if actual_size.0 == target_w {
        (0, 0)
    } else {
        return (0, 0, 0, 0);
    };

    let vert = if actual_size.1 == stale_h {
        (inset.1, inset.3)
    } else if actual_size.1 == target_h {
        (0, 0)
    } else {
        return (0, 0, 0, 0);
    };

    (horiz.0, vert.0, horiz.1, vert.1)
}

fn accumulate_inset(
    current: (i32, i32, i32, i32),
    old_sides: (i32, i32, i32, i32),
    new_sides: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    (
        current.0 + (old_sides.0 - new_sides.0),
        current.1 + (old_sides.1 - new_sides.1),
        current.2 + (old_sides.2 - new_sides.2),
        current.3 + (old_sides.3 - new_sides.3),
    )
}

fn apply_inset(rect: RECT, inset: (i32, i32, i32, i32)) -> RECT {
    RECT {
        left: rect.left + inset.0,
        top: rect.top + inset.1,
        right: rect.right - inset.2,
        bottom: rect.bottom - inset.3,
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
    apply_inset(rect, accumulate_inset((0, 0, 0, 0), old_sides, new_sides))
}

fn adjust_style_and_bounds(
    saved: StyleAndBounds,
    old_sides: (i32, i32, i32, i32),
    new_sides: (i32, i32, i32, i32),
) -> StyleAndBounds {
    let rect = RECT {
        left: saved.x,
        top: saved.y,
        right: saved.x + saved.cx,
        bottom: saved.y + saved.cy,
    };
    let adjusted = adjust_rect_for_border_transition(rect, old_sides, new_sides);
    StyleAndBounds {
        style: saved.style,
        x: adjusted.left,
        y: adjusted.top,
        cx: adjusted.right - adjusted.left,
        cy: adjusted.bottom - adjusted.top,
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
            WINDOW_STYLE,
        },
    };

    use super::{
        ACRYLIC_ACCENT_MIN_BUILD, BackdropFrame, SYSTEM_BACKDROP_BUILD,
        adjust_rect_for_border_transition, adjust_style_and_bounds, effective_normal_rect,
        hit_test_interior_resize, outer_rect_for_client, queue_normal_rect_inset_with_size,
        rects_differ_in_size, resize_border_band, restored_inset_for_size,
        uses_borderless_accent_blur, windowed_border_offset,
    };
    use crate::{StyleAndBounds, WindowBorderOffset};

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

    #[test]
    fn hidden_maximized_pending_normal_rect_inset_preserves_bounds_and_cancels_on_toggle() {
        let frame = BackdropFrame::default();
        let native_sides = (9, 0, 9, 9);
        let borderless_sides = (0, 0, 0, 0);
        // 750x500 client at (250, 188) stored in Win32 placement with 9 px borders.
        let raw_normal = RECT {
            left: 241,
            top: 188,
            right: 1009,
            bottom: 697,
        };

        queue_normal_rect_inset_with_size(
            &frame,
            Some((
                raw_normal.right - raw_normal.left,
                raw_normal.bottom - raw_normal.top,
            )),
            native_sides,
            borderless_sides,
        );
        let adjusted = effective_normal_rect(&frame, raw_normal);
        assert_eq!(
            (
                adjusted.left,
                adjusted.top,
                adjusted.right - adjusted.left,
                adjusted.bottom - adjusted.top,
            ),
            (250, 188, 750, 500)
        );
        assert_eq!(frame.pending_stale_normal_size.get(), Some((768, 509)));

        // Toggling back while still hidden cancels the pending inset cleanly.
        queue_normal_rect_inset_with_size(&frame, None, borderless_sides, native_sides);
        let restored = effective_normal_rect(&frame, raw_normal);
        assert_eq!(
            (restored.left, restored.top, restored.right, restored.bottom),
            (
                raw_normal.left,
                raw_normal.top,
                raw_normal.right,
                raw_normal.bottom
            )
        );
        assert_eq!(frame.pending_stale_normal_size.get(), None);
    }

    #[test]
    fn arranged_fallback_compares_rect_sizes_ignoring_origin() {
        let normal_workspace = RECT {
            left: 200,
            top: 150,
            right: 950,
            bottom: 650,
        };
        // Same size shifted by a top/left taskbar workspace origin is not arranged.
        let normal_screen = RECT {
            left: 260,
            top: 190,
            right: 1010,
            bottom: 690,
        };
        assert!(!rects_differ_in_size(normal_screen, normal_workspace));

        // Snapped half-screen rect differs in size from `rcNormalPosition`.
        let snapped_left = RECT {
            left: 0,
            top: 0,
            right: 960,
            bottom: 1040,
        };
        assert!(rects_differ_in_size(snapped_left, normal_workspace));
    }

    #[test]
    fn restored_inset_for_size_adjusts_stale_rect_and_skips_clamped_or_replaced_rects() {
        // Blurred -> snap -> Opaque: stale normal outer size is 750x500, target is 768x509.
        let expand = (-9, 0, -9, -9);
        assert_eq!(
            restored_inset_for_size((750, 500), Some((750, 500)), expand),
            expand
        );
        // Both axes already clamped to target by WM_GETMINMAXINFO.
        assert_eq!(
            restored_inset_for_size((768, 509), Some((750, 500)), expand),
            (0, 0, 0, 0)
        );
        // Only width clamped by WM_GETMINMAXINFO; height still needs the inset.
        assert_eq!(
            restored_inset_for_size((768, 500), Some((750, 500)), expand),
            (0, 0, 0, -9)
        );
        // Unrelated size (e.g. explicit resize or fullscreen restore) skips adjustment.
        assert_eq!(
            restored_inset_for_size((978, 1049), Some((750, 500)), expand),
            (0, 0, 0, 0)
        );

        // Opaque -> snap -> Blurred: stale normal outer size is 768x509, target is 750x500.
        let shrink = (9, 0, 9, 9);
        assert_eq!(
            restored_inset_for_size((768, 509), Some((768, 509)), shrink),
            shrink
        );
        assert_eq!(
            restored_inset_for_size((750, 500), Some((768, 509)), shrink),
            (0, 0, 0, 0)
        );
        // Unknown stale size falls back to applying the full inset.
        assert_eq!(restored_inset_for_size((768, 509), None, shrink), shrink);
    }

    #[test]
    fn fullscreen_saved_bounds_adjust_in_both_directions() {
        let native_sides = (9, 0, 9, 9);
        let borderless_sides = (0, 0, 0, 0);

        // Window opened fullscreen with native borders, then switched to Blurred.
        let opened_opaque = StyleAndBounds {
            style: WINDOW_STYLE(0),
            x: 241,
            y: 188,
            cx: 768,
            cy: 509,
        };
        let to_blurred = adjust_style_and_bounds(opened_opaque, native_sides, borderless_sides);
        assert_eq!(
            (to_blurred.x, to_blurred.y, to_blurred.cx, to_blurred.cy),
            (250, 188, 750, 500)
        );

        // Windowed Blurred (625x375) enters fullscreen, switches to Opaque, then leaves.
        let saved_blurred = StyleAndBounds {
            style: WINDOW_STYLE(0),
            x: 250,
            y: 188,
            cx: 625,
            cy: 375,
        };
        let to_opaque = adjust_style_and_bounds(saved_blurred, borderless_sides, native_sides);
        assert_eq!(
            (to_opaque.x, to_opaque.y, to_opaque.cx, to_opaque.cy),
            (241, 188, 643, 384)
        );
        // Switching back to Blurred while still fullscreen returns to exact saved rect.
        let back_to_blurred = adjust_style_and_bounds(to_opaque, native_sides, borderless_sides);
        assert_eq!(
            (
                back_to_blurred.x,
                back_to_blurred.y,
                back_to_blurred.cx,
                back_to_blurred.cy,
            ),
            (250, 188, 625, 375)
        );
    }
}

#[cfg(all(test, feature = "d3d11"))]
mod native_window_tests {
    use std::{
        cell::RefCell,
        future::Future,
        pin::Pin,
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    use gpui::{
        AnyWindowHandle, AppContext, Application, AsyncApp, Bounds, Context, InteractiveElement,
        IntoElement, ParentElement, Render, Styled, TitlebarOptions, Window, WindowBounds,
        WindowControlArea, WindowOptions, div, point, px, rgb, size,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        UI::{
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
                KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
                MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
                MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_ESCAPE, VK_LEFT,
                VK_LWIN, VK_RIGHT,
            },
            WindowsAndMessaging::{
                GetClientRect, GetCursorPos, GetForegroundWindow, GetSystemMetrics, HTCAPTION,
                IsWindow, IsWindowVisible, PostQuitMessage, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
                SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
                SW_SHOWNA, SendMessageW, SetCursorPos, SetForegroundWindow, ShowWindow,
                WM_NCHITTEST,
            },
        },
    };

    use super::{flush_pending_normal_rect, is_window_arranged, sync_frame_mode};
    use crate::{WindowsPlatform, WindowsWindowInner, window_from_hwnd};

    struct SolidView;

    impl Render for SolidView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(rgb(0x243654)).child(
                div()
                    .w_full()
                    .h(px(40.))
                    .window_control_area(WindowControlArea::Drag),
            )
        }
    }

    struct QuitOnDrop;

    impl Drop for QuitOnDrop {
        fn drop(&mut self) {
            unsafe { PostQuitMessage(0) };
        }
    }

    fn window_hwnd(window: &Window) -> Result<HWND, String> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| format!("window handle failed: {error}"))?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Ok(HWND(win32.hwnd.get() as *mut _)),
            other => Err(format!("expected Win32 handle, got {other:?}")),
        }
    }

    fn client_origin_and_size(hwnd: HWND) -> Result<((i32, i32), (i32, i32)), String> {
        let mut rect = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            GetClientRect(hwnd, &mut rect)
                .map_err(|error| format!("GetClientRect failed: {error}"))?;
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return Err("ClientToScreen failed".to_string());
            }
        }
        Ok((
            (origin.x, origin.y),
            (rect.right - rect.left, rect.bottom - rect.top),
        ))
    }

    fn assert_bounds_close(
        actual: Bounds<gpui::Pixels>,
        expected: Bounds<gpui::Pixels>,
        context: &str,
    ) -> Result<(), String> {
        let close = |a: gpui::Pixels, b: gpui::Pixels| (f32::from(a) - f32::from(b)).abs() <= 1.0;
        if close(actual.origin.x, expected.origin.x)
            && close(actual.origin.y, expected.origin.y)
            && close(actual.size.width, expected.size.width)
            && close(actual.size.height, expected.size.height)
        {
            Ok(())
        } else {
            Err(format!(
                "{context}: actual {actual:?} != expected {expected:?}"
            ))
        }
    }

    async fn wait_until(
        cx: &AsyncApp,
        description: &str,
        predicate: impl Fn() -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !predicate() {
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for {description}"));
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        Ok(())
    }

    fn run_with_window<F>(options: WindowOptions, body: F)
    where
        F: FnOnce(
                AnyWindowHandle,
                HWND,
                Rc<WindowsWindowInner>,
                AsyncApp,
            ) -> Pin<Box<dyn Future<Output = Result<(), String>>>>
            + 'static,
    {
        let result: Rc<RefCell<Option<Result<(), String>>>> = Rc::new(RefCell::new(None));
        let platform = Rc::new(WindowsPlatform::new(false).expect("WindowsPlatform::new"));
        Application::with_platform(platform).run({
            let result = result.clone();
            move |cx| {
                let window_task = cx.open_window(options, |_, cx| cx.new(|_| SolidView));
                cx.spawn(async move |cx| {
                    let _quit = QuitOnDrop;
                    let outcome = async {
                        let window = window_task
                            .await
                            .map_err(|error| format!("open_window failed: {error:#}"))?;
                        let hwnd = window
                            .update(cx, |_, window, _| window_hwnd(window))
                            .map_err(|error| format!("window update failed: {error:#}"))??;
                        let inner = window_from_hwnd(hwnd)
                            .ok_or_else(|| "window_from_hwnd returned None".to_string())?;

                        // Closing the last window quits the app, which can end this
                        // task before the teardown wait returns: record the result first.
                        let body_result = body(window.into(), hwnd, inner, cx.clone()).await;
                        *result.borrow_mut() = Some(body_result);

                        let _ = window.update(cx, |_, window, _| window.remove_window());
                        let teardown_deadline = Instant::now() + Duration::from_secs(5);
                        while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                            if Instant::now() >= teardown_deadline {
                                return Err("test window HWND was not destroyed".to_string());
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(10))
                                .await;
                        }
                        Ok::<(), String>(())
                    }
                    .await;
                    if let Err(error) = outcome {
                        *result.borrow_mut() = Some(Err(error));
                    }
                })
                .detach();
            }
        });

        match result.borrow_mut().take() {
            Some(Ok(())) => {}
            Some(Err(message)) => panic!("{message}"),
            None => panic!("backdrop native test exited without producing a result"),
        }
    }

    fn custom_titlebar_options(bounds: WindowBounds, show: bool) -> WindowOptions {
        WindowOptions {
            window_bounds: Some(bounds),
            titlebar: Some(TitlebarOptions {
                appears_transparent: true,
                ..Default::default()
            }),
            show,
            focus: false,
            ..Default::default()
        }
    }

    fn focused_custom_titlebar_options(bounds: WindowBounds) -> WindowOptions {
        WindowOptions {
            focus: true,
            ..custom_titlebar_options(bounds, true)
        }
    }

    struct RestoreCursorOnDrop(Option<POINT>);

    impl RestoreCursorOnDrop {
        fn capture() -> Self {
            let mut point = POINT::default();
            let saved = unsafe { GetCursorPos(&mut point) }.is_ok().then_some(point);
            Self(saved)
        }
    }

    impl Drop for RestoreCursorOnDrop {
        fn drop(&mut self) {
            if let Some(point) = self.0 {
                let _ = unsafe { SetCursorPos(point.x, point.y) };
            }
        }
    }

    fn send_key_event(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(format!("SendInput sent {sent}/{} events", inputs.len()));
        }
        Ok(())
    }

    fn send_win_arrow(arrow: VIRTUAL_KEY) -> Result<(), String> {
        send_inputs(&[
            send_key_event(VK_LWIN, KEYEVENTF_EXTENDEDKEY),
            send_key_event(arrow, KEYEVENTF_EXTENDEDKEY),
            send_key_event(arrow, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
            send_key_event(VK_LWIN, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        ])
    }

    fn send_escape() -> Result<(), String> {
        send_inputs(&[
            send_key_event(VK_ESCAPE, KEYBD_EVENT_FLAGS(0)),
            send_key_event(VK_ESCAPE, KEYEVENTF_KEYUP),
        ])
    }

    fn send_mouse_input(x: i32, y: i32, flags: MOUSE_EVENT_FLAGS) -> Result<(), String> {
        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) } as i64;
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) } as i64;
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1) as i64;
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1) as i64;
        let dx = (((x as i64 - vx) * 65536 + vw / 2) / vw) as i32;
        let dy = (((y as i64 - vy) * 65536 + vh / 2) / vh) as i32;
        send_inputs(&[INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ..Default::default()
                },
            },
        }])
    }

    async fn bring_to_foreground(hwnd: HWND, cx: &AsyncApp) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut sent_escape = false;
        while unsafe { GetForegroundWindow() } != hwnd {
            let _ = unsafe { SetForegroundWindow(hwnd) };
            if unsafe { GetForegroundWindow() } == hwnd {
                break;
            }
            if !sent_escape && Instant::now() + Duration::from_millis(4700) <= deadline {
                // Dismiss Snap Assist if it holds focus after a snap chord.
                let _ = send_escape();
                sent_escape = true;
            }
            if Instant::now() >= deadline {
                return Err("timed out waiting for test window foreground focus".to_string());
            }
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
        Ok(())
    }

    async fn snap_window_left(hwnd: HWND, cx: &AsyncApp) -> Result<(), String> {
        bring_to_foreground(hwnd, cx).await?;
        send_win_arrow(VK_LEFT)?;
        wait_until(cx, "window arranged after Win+Left", || {
            is_window_arranged(hwnd)
        })
        .await?;
        // Give Windows 11 Snap Assist a brief beat, then return focus to `hwnd`.
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        if unsafe { GetForegroundWindow() } != hwnd {
            let _ = send_escape();
            let _ = bring_to_foreground(hwnd, cx).await;
        }
        Ok(())
    }

    async fn unsnap_via_restore(hwnd: HWND, cx: &AsyncApp) -> Result<(), String> {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let deadline = Instant::now() + Duration::from_millis(400);
        while is_window_arranged(hwnd) && Instant::now() < deadline {
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        if is_window_arranged(hwnd) {
            bring_to_foreground(hwnd, cx).await?;
            send_win_arrow(VK_RIGHT)?;
            wait_until(cx, "window unsnapped via Win+Right", || {
                !is_window_arranged(hwnd)
            })
            .await?;
        }
        Ok(())
    }

    async fn unsnap_via_titlebar_drag(
        hwnd: HWND,
        inner: &WindowsWindowInner,
        cx: &AsyncApp,
    ) -> Result<(), String> {
        bring_to_foreground(hwnd, cx).await?;
        let ((origin_x, origin_y), (client_w, client_h)) = client_origin_and_size(hwnd)?;
        let scale = inner.state.scale_factor.get().max(1.0);
        let grab_x = origin_x + (client_w / 2).clamp(40, 200);
        let grab_y = origin_y + (20.0 * scale).round() as i32;
        let drop_x = grab_x + (client_w / 2).clamp(120, 220);
        let drop_y = grab_y + (client_h / 3).clamp(120, 220);

        let _restore_cursor = RestoreCursorOnDrop::capture();
        let hit_lparam = |x: i32, y: i32| {
            LPARAM((((y as u16 as u32) << 16) | (x as u16 as u32)) as usize as isize)
        };
        let mut wiggle = 0i32;
        let hit_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let x = grab_x + (wiggle & 1);
            wiggle += 1;
            send_mouse_input(x, grab_y, MOUSEEVENTF_MOVE)?;
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
            let hit =
                unsafe { SendMessageW(hwnd, WM_NCHITTEST, None, Some(hit_lparam(x, grab_y))) }.0;
            if hit == HTCAPTION as isize {
                break;
            }
            if Instant::now() >= hit_deadline {
                return Err(format!(
                    "timed out waiting for HTCAPTION at ({x}, {grab_y}), last hit={hit}"
                ));
            }
        }

        // Drive the real Win32 modal move loop from a worker thread so the UI
        // thread can stay inside `DefWindowProcW`'s drag loop until mouse-up.
        let drag_done = Arc::new(AtomicBool::new(false));
        let worker_done = drag_done.clone();
        let worker = std::thread::spawn(move || -> Result<(), String> {
            struct ReleaseOnExit {
                x: i32,
                y: i32,
                pressed: bool,
                done: Arc<AtomicBool>,
            }
            impl Drop for ReleaseOnExit {
                fn drop(&mut self) {
                    if self.pressed {
                        let _ = send_mouse_input(self.x, self.y, MOUSEEVENTF_LEFTUP);
                    }
                    self.done.store(true, Ordering::Release);
                }
            }
            let mut guard = ReleaseOnExit {
                x: grab_x,
                y: grab_y,
                pressed: false,
                done: worker_done,
            };
            send_mouse_input(grab_x, grab_y, MOUSEEVENTF_MOVE)?;
            std::thread::sleep(Duration::from_millis(20));
            send_mouse_input(grab_x, grab_y, MOUSEEVENTF_LEFTDOWN)?;
            guard.pressed = true;
            std::thread::sleep(Duration::from_millis(20));
            let steps = 12;
            for step in 1..=steps {
                let x = grab_x + (drop_x - grab_x) * step / steps;
                let y = grab_y + (drop_y - grab_y) * step / steps;
                guard.x = x;
                guard.y = y;
                send_mouse_input(x, y, MOUSEEVENTF_MOVE)?;
                std::thread::sleep(Duration::from_millis(15));
            }
            std::thread::sleep(Duration::from_millis(20));
            send_mouse_input(drop_x, drop_y, MOUSEEVENTF_LEFTUP)?;
            guard.pressed = false;
            Ok(())
        });

        wait_until(cx, "titlebar drag unsnap completion", || {
            drag_done.load(Ordering::Acquire)
                && !is_window_arranged(hwnd)
                && !inner.state.fast_backdrop.in_size_move.get()
        })
        .await?;

        worker
            .join()
            .map_err(|_| "titlebar drag worker thread panicked".to_string())??;
        Ok(())
    }

    #[test]
    fn hidden_maximized_window_preserves_bounds_and_restored_size() {
        let requested = Bounds::new(point(px(120.), px(100.)), size(px(480.), px(320.)));
        run_with_window(
            custom_titlebar_options(WindowBounds::Maximized(requested), false),
            move |window, hwnd, inner, mut cx| {
                Box::pin(async move {
                    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                        return Err("window opened with show=false should start hidden".to_string());
                    }
                    if !inner.state.is_maximized() {
                        return Err(
                            "window opened maximized should report is_maximized".to_string()
                        );
                    }

                    let baseline_bounds = window
                        .update(&mut cx, |_, window, _| window.window_bounds())
                        .map_err(|error| format!("baseline window_bounds failed: {error:#}"))?;
                    let WindowBounds::Maximized(expected_rect) = baseline_bounds else {
                        return Err(format!(
                            "expected Maximized bounds, got {baseline_bounds:?}"
                        ));
                    };

                    // Simulate `set_background_appearance(Blurred)` on a pre-22621 build while hidden.
                    sync_frame_mode(&inner, true);

                    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                        return Err("sync_frame_mode must not show a hidden window".to_string());
                    }

                    let hidden_bounds = window
                        .update(&mut cx, |_, window, _| window.window_bounds())
                        .map_err(|error| format!("hidden window_bounds failed: {error:#}"))?;
                    let WindowBounds::Maximized(hidden_rect) = hidden_bounds else {
                        return Err(format!(
                            "expected Maximized bounds while hidden, got {hidden_bounds:?}"
                        ));
                    };
                    assert_bounds_close(hidden_rect, expected_rect, "hidden maximized bounds")?;

                    // Show the window and flush its deferred `rcNormalPosition` inset.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWNA);
                    }
                    let _ = flush_pending_normal_rect(&inner);
                    wait_until(&cx, "maximized window visibility", || {
                        unsafe { IsWindowVisible(hwnd) }.as_bool()
                    })
                    .await?;

                    let visible_bounds = window
                        .update(&mut cx, |_, window, _| window.window_bounds())
                        .map_err(|error| format!("visible window_bounds failed: {error:#}"))?;
                    let WindowBounds::Maximized(visible_rect) = visible_bounds else {
                        return Err(format!(
                            "expected Maximized bounds after show, got {visible_bounds:?}"
                        ));
                    };
                    assert_bounds_close(visible_rect, expected_rect, "visible maximized bounds")?;

                    // Restoring from maximized must land on the exact client size.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    wait_until(&cx, "window restore from maximized", || {
                        !inner.state.is_maximized()
                    })
                    .await?;

                    let scale = inner.state.scale_factor.get();
                    let expected_size = expected_rect.size.to_device_pixels(scale);
                    let (_, (actual_w, actual_h)) = client_origin_and_size(hwnd)?;
                    if (actual_w - expected_size.width.0).abs() > 1
                        || (actual_h - expected_size.height.0).abs() > 1
                    {
                        return Err(format!(
                            "restored client size ({actual_w}x{actual_h}) != expected ({}x{})",
                            expected_size.width.0, expected_size.height.0
                        ));
                    }

                    Ok(())
                })
            },
        );
    }

    #[test]
    fn opened_fullscreen_window_preserves_restored_client_size() {
        let requested = Bounds::new(point(px(120.), px(100.)), size(px(480.), px(320.)));
        run_with_window(
            custom_titlebar_options(WindowBounds::Fullscreen(requested), true),
            move |window, hwnd, inner, mut cx| {
                Box::pin(async move {
                    if !inner.state.is_fullscreen() {
                        return Err(
                            "window opened fullscreen should report is_fullscreen".to_string()
                        );
                    }
                    let expected_rect = match window
                        .update(&mut cx, |_, window, _| window.window_bounds())
                        .map_err(|error| format!("window_bounds failed: {error:#}"))?
                    {
                        WindowBounds::Fullscreen(bounds) => bounds,
                        other => return Err(format!("expected Fullscreen bounds, got {other:?}")),
                    };

                    // Simulate `set_background_appearance(Blurred)` on a pre-22621 build.
                    sync_frame_mode(&inner, true);
                    wait_until(&cx, "fullscreen window visibility", || {
                        unsafe { IsWindowVisible(hwnd) }.as_bool()
                    })
                    .await?;

                    window
                        .update(&mut cx, |_, window, _| window.toggle_fullscreen())
                        .map_err(|error| format!("leave fullscreen failed: {error:#}"))?;
                    wait_until(&cx, "leaving fullscreen", || !inner.state.is_fullscreen()).await?;

                    let scale = inner.state.scale_factor.get();
                    let expected_size = expected_rect.size.to_device_pixels(scale);
                    let (_, (actual_w, actual_h)) = client_origin_and_size(hwnd)?;
                    if (actual_w - expected_size.width.0).abs() > 1
                        || (actual_h - expected_size.height.0).abs() > 1
                    {
                        return Err(format!(
                            "restored client size ({actual_w}x{actual_h}) != expected ({}x{})",
                            expected_size.width.0, expected_size.height.0
                        ));
                    }

                    Ok(())
                })
            },
        );
    }

    #[test]
    fn fullscreen_appearance_toggle_preserves_restored_client_bounds() {
        let requested = Bounds::new(point(px(120.), px(100.)), size(px(480.), px(320.)));
        run_with_window(
            custom_titlebar_options(WindowBounds::Windowed(requested), true),
            move |window, hwnd, inner, mut cx| {
                Box::pin(async move {
                    wait_until(&cx, "windowed visibility", || {
                        unsafe { IsWindowVisible(hwnd) }.as_bool()
                    })
                    .await?;

                    // 1. Blurred -> fullscreen -> Opaque -> leave fullscreen.
                    sync_frame_mode(&inner, true);
                    let before_opaque = client_origin_and_size(hwnd)?;

                    window
                        .update(&mut cx, |_, window, _| window.toggle_fullscreen())
                        .map_err(|error| format!("enter fullscreen failed: {error:#}"))?;
                    wait_until(&cx, "entering fullscreen (1)", || {
                        inner.state.is_fullscreen()
                    })
                    .await?;

                    sync_frame_mode(&inner, false);

                    window
                        .update(&mut cx, |_, window, _| window.toggle_fullscreen())
                        .map_err(|error| format!("leave fullscreen failed: {error:#}"))?;
                    wait_until(&cx, "leaving fullscreen (1)", || {
                        !inner.state.is_fullscreen()
                    })
                    .await?;

                    let after_opaque = client_origin_and_size(hwnd)?;
                    if after_opaque != before_opaque {
                        return Err(format!(
                            "Blurred->fullscreen->Opaque->leave drifted: {after_opaque:?} != {before_opaque:?}"
                        ));
                    }

                    // 2. Opaque -> fullscreen -> Blurred -> leave fullscreen.
                    let before_blurred = after_opaque;
                    window
                        .update(&mut cx, |_, window, _| window.toggle_fullscreen())
                        .map_err(|error| format!("enter fullscreen (2) failed: {error:#}"))?;
                    wait_until(&cx, "entering fullscreen (2)", || {
                        inner.state.is_fullscreen()
                    })
                    .await?;

                    sync_frame_mode(&inner, true);

                    window
                        .update(&mut cx, |_, window, _| window.toggle_fullscreen())
                        .map_err(|error| format!("leave fullscreen (2) failed: {error:#}"))?;
                    wait_until(&cx, "leaving fullscreen (2)", || {
                        !inner.state.is_fullscreen()
                    })
                    .await?;

                    let after_blurred = client_origin_and_size(hwnd)?;
                    if after_blurred != before_blurred {
                        return Err(format!(
                            "Opaque->fullscreen->Blurred->leave drifted: {after_blurred:?} != {before_blurred:?}"
                        ));
                    }

                    Ok(())
                })
            },
        );
    }

    #[test]
    fn minimized_fullscreen_over_maximized_toggle_preserves_restored_client_bounds() {
        let requested = Bounds::new(point(px(120.), px(100.)), size(px(480.), px(320.)));
        run_with_window(
            custom_titlebar_options(WindowBounds::Windowed(requested), true),
            move |window, hwnd, inner, mut cx| {
                Box::pin(async move {
                    wait_until(&cx, "windowed visibility", || {
                        unsafe { IsWindowVisible(hwnd) }.as_bool()
                    })
                    .await?;
                    let show = |command| unsafe {
                        let _ = ShowWindow(hwnd, command);
                    };

                    for borderless in [true, false] {
                        let before = client_origin_and_size(hwnd)?;

                        show(SW_MAXIMIZE);
                        window
                            .update(&mut cx, |_, window, _| window.toggle_fullscreen())
                            .map_err(|error| format!("enter fullscreen failed: {error:#}"))?;
                        wait_until(&cx, "entering fullscreen", || inner.state.is_fullscreen())
                            .await?;
                        show(SW_MINIMIZE);

                        sync_frame_mode(&inner, borderless);

                        show(SW_RESTORE);
                        window
                            .update(&mut cx, |_, window, _| window.toggle_fullscreen())
                            .map_err(|error| format!("leave fullscreen failed: {error:#}"))?;
                        wait_until(&cx, "leaving fullscreen", || inner.state.is_maximized())
                            .await?;
                        show(SW_RESTORE);

                        let after = client_origin_and_size(hwnd)?;
                        if after != before {
                            return Err(format!(
                                "borderless={borderless} drifted: {after:?} != {before:?}"
                            ));
                        }
                    }

                    Ok(())
                })
            },
        );
    }

    #[test]
    fn snapped_window_appearance_toggle_preserves_bounds_and_restored_size() {
        let requested = Bounds::new(point(px(120.), px(100.)), size(px(480.), px(320.)));
        run_with_window(
            focused_custom_titlebar_options(WindowBounds::Windowed(requested)),
            move |window, hwnd, inner, mut cx| {
                Box::pin(async move {
                    wait_until(&cx, "windowed visibility", || {
                        unsafe { IsWindowVisible(hwnd) }.as_bool()
                    })
                    .await?;

                    // Test both directions:
                    // 1) Blurred -> snap -> Opaque -> restore
                    // 2) Opaque  -> snap -> Blurred -> restore
                    for (initial_borderless, snapped_borderless) in [(true, false), (false, true)] {
                        sync_frame_mode(&inner, initial_borderless);
                        let before_client = client_origin_and_size(hwnd)?;
                        let WindowBounds::Windowed(before_bounds) = window
                            .update(&mut cx, |_, window, _| window.window_bounds())
                            .map_err(|error| format!("before window_bounds failed: {error:#}"))?
                        else {
                            return Err("expected Windowed bounds before snap".to_string());
                        };

                        snap_window_left(hwnd, &cx).await?;
                        sync_frame_mode(&inner, snapped_borderless);

                        if !is_window_arranged(hwnd) {
                            return Err(format!(
                                "sync_frame_mode({snapped_borderless}) ended the window snap"
                            ));
                        }

                        let WindowBounds::Windowed(snapped_bounds) = window
                            .update(&mut cx, |_, window, _| window.window_bounds())
                            .map_err(|error| format!("snapped window_bounds failed: {error:#}"))?
                        else {
                            return Err("expected Windowed bounds while snapped".to_string());
                        };
                        assert_bounds_close(
                            snapped_bounds,
                            before_bounds,
                            &format!(
                                "snapped window_bounds ({initial_borderless}->{snapped_borderless})"
                            ),
                        )?;

                        unsnap_via_restore(hwnd, &cx).await?;
                        let after_client = client_origin_and_size(hwnd)?;
                        if after_client != before_client {
                            return Err(format!(
                                "snapped restore ({initial_borderless}->{snapped_borderless}) drifted: {after_client:?} != {before_client:?}"
                            ));
                        }
                        let WindowBounds::Windowed(after_bounds) = window
                            .update(&mut cx, |_, window, _| window.window_bounds())
                            .map_err(|error| format!("after window_bounds failed: {error:#}"))?
                        else {
                            return Err("expected Windowed bounds after restore".to_string());
                        };
                        assert_bounds_close(
                            after_bounds,
                            before_bounds,
                            &format!(
                                "restored window_bounds ({initial_borderless}->{snapped_borderless})"
                            ),
                        )?;
                    }

                    Ok(())
                })
            },
        );
    }

    #[test]
    fn snapped_window_titlebar_drag_unsnap_preserves_restored_size() {
        let requested = Bounds::new(point(px(120.), px(100.)), size(px(480.), px(320.)));
        run_with_window(
            focused_custom_titlebar_options(WindowBounds::Windowed(requested)),
            move |window, hwnd, inner, mut cx| {
                Box::pin(async move {
                    wait_until(&cx, "windowed visibility", || {
                        unsafe { IsWindowVisible(hwnd) }.as_bool()
                    })
                    .await?;

                    for (initial_borderless, snapped_borderless) in [(true, false), (false, true)] {
                        sync_frame_mode(&inner, initial_borderless);
                        let (_, before_size) = client_origin_and_size(hwnd)?;
                        let WindowBounds::Windowed(before_bounds) = window
                            .update(&mut cx, |_, window, _| window.window_bounds())
                            .map_err(|error| format!("before window_bounds failed: {error:#}"))?
                        else {
                            return Err("expected Windowed bounds before snap".to_string());
                        };

                        snap_window_left(hwnd, &cx).await?;
                        sync_frame_mode(&inner, snapped_borderless);

                        if !is_window_arranged(hwnd) {
                            return Err(format!(
                                "sync_frame_mode({snapped_borderless}) ended the window snap"
                            ));
                        }

                        unsnap_via_titlebar_drag(hwnd, &inner, &cx).await?;

                        let (_, after_size) = client_origin_and_size(hwnd)?;
                        if after_size != before_size {
                            return Err(format!(
                                "titlebar drag unsnap ({initial_borderless}->{snapped_borderless}) drifted: {after_size:?} != {before_size:?}"
                            ));
                        }
                        let WindowBounds::Windowed(after_bounds) = window
                            .update(&mut cx, |_, window, _| window.window_bounds())
                            .map_err(|error| format!("after window_bounds failed: {error:#}"))?
                        else {
                            return Err("expected Windowed bounds after drag unsnap".to_string());
                        };
                        let close = |a: gpui::Pixels, b: gpui::Pixels| {
                            (f32::from(a) - f32::from(b)).abs() <= 1.0
                        };
                        if !close(after_bounds.size.width, before_bounds.size.width)
                            || !close(after_bounds.size.height, before_bounds.size.height)
                        {
                            return Err(format!(
                                "titlebar drag unsnap ({initial_borderless}->{snapped_borderless}) window_bounds size drifted: {:?} != {:?}",
                                after_bounds.size, before_bounds.size
                            ));
                        }
                    }

                    Ok(())
                })
            },
        );
    }
}
