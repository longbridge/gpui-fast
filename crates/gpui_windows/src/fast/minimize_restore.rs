//! Keeps the renderer sized to the window across minimize and restore.
//!
//! Upstream's `handle_size_msg` skips `DirectXRenderer::resize` on the first
//! non-minimized `WM_SIZE` after `SIZE_MINIMIZED`, expecting a macOS-style
//! `update_drawable_size_even_if_unchanged` path that Windows does not have.
//! Restoring a window at a different size than it had before minimizing (for
//! example, maximizing or snapping from minimized, or restoring after a
//! display/DPI change) updates `logical_size` and GPUI's `viewport_size` while
//! leaving the DXGI swap chain and `D3D11_VIEWPORT` at the pre-minimize size,
//! clipping the newly exposed region until another resize arrives.
//!
//! It also overwrote `restore_from_minimized` unconditionally on every
//! `SIZE_MINIMIZED`, so a duplicate `SIZE_MINIMIZED` replaced the saved
//! `request_frame` callback with `None`.

use crate::WindowsWindowInner;

/// Forwarded to by `WindowsWindowInner::handle_size_msg` on `SIZE_MINIMIZED`.
/// Saves `request_frame` only when one is present, so a second `SIZE_MINIMIZED`
/// before restore cannot overwrite it with `None`.
pub(crate) fn on_minimized(window: &WindowsWindowInner) {
    if let Some(request_frame) = window.state.callbacks.request_frame.take() {
        window.state.restore_from_minimized.set(Some(request_frame));
    }
}

/// Forwarded to by `WindowsWindowInner::handle_size_msg` on non-minimized
/// `WM_SIZE`. Restores `request_frame` when leaving the minimized state and
/// always lets `handle_size_change` resize the renderer (`D3D11Renderer::try_resize`
/// already short-circuits when the physical size is unchanged).
pub(crate) fn on_restored(window: &WindowsWindowInner) -> bool {
    if let Some(request_frame) = window.state.restore_from_minimized.take() {
        window
            .state
            .callbacks
            .request_frame
            .set(Some(request_frame));
    }
    true
}

#[cfg(all(test, feature = "d3d11"))]
mod tests {
    use std::{
        cell::RefCell,
        rc::Rc,
        time::{Duration, Instant},
    };

    use gpui::{
        AppContext, Application, Bounds, Context, IntoElement, Render, Styled, Window,
        WindowBounds, WindowOptions, div, point, px, rgb, size,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::{
            PostQuitMessage, SIZE_MINIMIZED, SIZE_RESTORED, SendMessageW, WM_SIZE,
        },
    };

    use crate::{WindowsPlatform, window_from_hwnd};

    struct SolidView;

    impl Render for SolidView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(rgb(0x243654))
        }
    }

    fn make_wm_size_lparam(width: u32, height: u32) -> LPARAM {
        LPARAM((((height & 0xFFFF) << 16) | (width & 0xFFFF)) as usize as isize)
    }

    fn window_hwnd(window: &Window) -> HWND {
        let handle = HasWindowHandle::window_handle(window).expect("window handle");
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => HWND(win32.hwnd.get() as *mut _),
            other => panic!("expected Win32 handle, got {other:?}"),
        }
    }

    fn run_minimize_restore_case(
        duplicate_minimize: bool,
        width_delta: u32,
    ) -> ((u32, u32), (u32, u32), bool) {
        let result: Rc<RefCell<Option<((u32, u32), (u32, u32), bool)>>> =
            Rc::new(RefCell::new(None));
        let platform = Rc::new(WindowsPlatform::new(false).unwrap());
        Application::with_platform(platform).run({
            let result = result.clone();
            move |cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(120.), px(120.)),
                        size(px(320.), px(200.)),
                    ))),
                    focus: false,
                    ..Default::default()
                };
                let window = cx.open_window(options, |_, cx| cx.new(|_| SolidView));
                cx.spawn(async move |cx| {
                    let window = window.await.unwrap();
                    let hwnd = window
                        .update(cx, |_, window, _| window_hwnd(window))
                        .unwrap();
                    let inner = window_from_hwnd(hwnd).expect("window inner");
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let initial_size = loop {
                        if let Some(sz) =
                            gpui_d3d11::fast::swap_chain_size(&inner.state.renderer.borrow())
                            && sz.0 > 1
                            && sz.1 > 1
                        {
                            break sz;
                        }
                        assert!(
                            Instant::now() < deadline,
                            "initial swap chain was not sized"
                        );
                        cx.background_executor()
                            .timer(Duration::from_millis(10))
                            .await;
                    };

                    let target_size = (initial_size.0 + width_delta, initial_size.1);
                    unsafe {
                        SendMessageW(
                            hwnd,
                            WM_SIZE,
                            Some(WPARAM(SIZE_MINIMIZED as usize)),
                            Some(LPARAM(0)),
                        );
                        if duplicate_minimize {
                            SendMessageW(
                                hwnd,
                                WM_SIZE,
                                Some(WPARAM(SIZE_MINIMIZED as usize)),
                                Some(LPARAM(0)),
                            );
                        }
                        SendMessageW(
                            hwnd,
                            WM_SIZE,
                            Some(WPARAM(SIZE_RESTORED as usize)),
                            Some(make_wm_size_lparam(target_size.0, target_size.1)),
                        );
                    }

                    let actual_size =
                        gpui_d3d11::fast::swap_chain_size(&inner.state.renderer.borrow())
                            .expect("swap chain size after restore");
                    let has_request_frame = {
                        let cb = inner.state.callbacks.request_frame.take();
                        let present = cb.is_some();
                        inner.state.callbacks.request_frame.set(cb);
                        present
                    };

                    *result.borrow_mut() = Some((target_size, actual_size, has_request_frame));
                    unsafe { PostQuitMessage(0) };
                })
                .detach();
            }
        });

        result
            .borrow_mut()
            .take()
            .expect("minimize/restore test did not complete")
    }

    #[test]
    fn restoring_at_a_different_size_resizes_the_renderer() {
        let (target_size, actual_size, has_request_frame) = run_minimize_restore_case(false, 160);
        assert!(has_request_frame, "request_frame callback must be restored");
        assert_eq!(
            actual_size, target_size,
            "swap chain stayed at pre-minimize size instead of resizing to restored dimensions"
        );
    }

    #[test]
    fn duplicate_size_minimized_preserves_request_frame_callback() {
        let (target_size, actual_size, has_request_frame) = run_minimize_restore_case(true, 0);
        assert!(
            has_request_frame,
            "duplicate SIZE_MINIMIZED must not overwrite restore_from_minimized with None"
        );
        assert_eq!(actual_size, target_size);
    }
}
