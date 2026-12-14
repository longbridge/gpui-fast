//! Window teardown after the HWND is gone.
//!
//! Closing a window from its title bar runs `DefWindowProc` → `DestroyWindow`
//! before GPUI drops the `WindowsWindow`. Upstream's `Drop` and deferred
//! teardown then call `ShowWindowAsync`, `RevokeDragDrop` and `DestroyWindow`
//! on a handle that no longer exists, and `mouse_position` calls
//! `ScreenToClient` on it, each logging `ERROR_INVALID_WINDOW_HANDLE`.
//! We record when `WM_DESTROY` arrives, revoke the drop target while the
//! handle is still valid, and skip the calls that would run on a dead handle.
//!
//! The drop target is revoked once: removing a window from GPUI revokes it in
//! the deferred teardown right before `DestroyWindow`, whose `WM_DESTROY`
//! would otherwise revoke it again and log `DRAGDROP_E_NOTREGISTERED`.

use std::cell::Cell;

use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ScreenToClient,
    System::Ole::RevokeDragDrop,
};

/// How far a window's teardown has gone.
#[derive(Default)]
pub(crate) struct Teardown {
    /// `WM_DESTROY` has been handled.
    destroyed: Cell<bool>,
    /// The window's drop target has been revoked.
    drop_target_revoked: Cell<bool>,
}

impl Teardown {
    /// The HWND has been destroyed and must not be used any more.
    pub(crate) fn destroyed(&self) -> bool {
        self.destroyed.get()
    }
}

/// Called from `WM_DESTROY`, while the handle is still valid.
pub(crate) fn on_destroy(teardown: &Teardown, hwnd: HWND) {
    teardown.destroyed.set(true);
    crate::fast::popup_host::destroyed(hwnd);
    revoke_drop_target(teardown, hwnd);
}

/// Revokes `hwnd`'s drop target, unless it already was.
pub(crate) fn revoke_drop_target(teardown: &Teardown, hwnd: HWND) {
    if !teardown.drop_target_revoked.replace(true) {
        unsafe { RevokeDragDrop(hwnd).log_err() };
    }
}

/// Converts `point` to client coordinates. After `WM_DESTROY` there is no
/// client area, so `point` is left in screen coordinates.
pub(crate) fn to_client(teardown: &Teardown, hwnd: HWND, point: &mut POINT) {
    if !teardown.destroyed() {
        unsafe { ScreenToClient(hwnd, point).ok().log_err() };
    }
}

#[cfg(all(test, feature = "d3d11"))]
mod tests {
    use std::{
        rc::Rc,
        sync::{Mutex, OnceLock},
        thread::{self, ThreadId},
        time::{Duration, Instant},
    };

    use gpui::{
        AppContext, Application, Bounds, Empty, WindowBounds, WindowOptions, point, px, size,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{IsWindow, PostQuitMessage},
    };

    use crate::WindowsPlatform;

    /// The thread the test's application runs on, the only one captured:
    /// other tests run in parallel in the same process.
    static APP_THREAD: OnceLock<ThreadId> = OnceLock::new();
    /// Every warning and error logged on `APP_THREAD`.
    static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Capture;

    impl log::Log for Capture {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Warn
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) && APP_THREAD.get() == Some(&thread::current().id())
            {
                LOGGED.lock().unwrap().push(format!(
                    "{} {}: {}",
                    record.level(),
                    record.target(),
                    record.args()
                ));
            }
        }

        fn flush(&self) {}
    }

    /// Opens a window, shows it without activating it, removes it from GPUI
    /// and waits for its HWND to be destroyed.
    #[test]
    fn removing_a_window_logs_nothing() {
        static CAPTURE: Capture = Capture;
        APP_THREAD.set(thread::current().id()).unwrap();
        log::set_logger(&CAPTURE).unwrap();
        log::set_max_level(log::LevelFilter::Warn);

        let platform = Rc::new(WindowsPlatform::new(false).unwrap());
        Application::with_platform(platform).run(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(120.), px(120.)),
                    size(px(320.), px(200.)),
                ))),
                focus: false,
                ..Default::default()
            };
            let window = cx.open_window(options, |_, cx| cx.new(|_| Empty));
            cx.spawn(async move |cx| {
                let window = window.await.unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let hwnd = window
                    .update(cx, |_, window, _| {
                        let RawWindowHandle::Win32(handle) =
                            window.window_handle().unwrap().as_raw()
                        else {
                            unreachable!()
                        };
                        window.remove_window();
                        HWND(handle.hwnd.get() as *mut _)
                    })
                    .unwrap();
                let removed = Instant::now();
                while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                    assert!(
                        removed.elapsed() < Duration::from_secs(5),
                        "the window was not destroyed"
                    );
                    cx.background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
                // Let anything still queued for the window arrive.
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                unsafe { PostQuitMessage(0) };
            })
            .detach();
        });

        let logged = LOGGED.lock().unwrap();
        assert!(
            logged.is_empty(),
            "logged while removing a window: {logged:#?}"
        );
    }
}
