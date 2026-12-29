//! Handling of the `NonRudeHWND` window property on Windows.
//!
//! `RemovePropW` returns `NULL` both on genuine errors and when the property is
//! absent. In the absent-property case `GetLastError()` is `ERROR_SUCCESS` (0),
//! which `windows-rs` turns into `Err(Error { code: HRESULT(0) })`. Logging
//! that with `.log_err()` emits spurious
//! `ERROR: The operation completed successfully. (0x00000000)` lines whenever a
//! fullscreen window removes a property that was never set.

use windows::{
    Win32::{
        Foundation::{ERROR_SUCCESS, HANDLE, HWND, SetLastError},
        UI::WindowsAndMessaging::RemovePropW,
    },
    core::w,
};

/// Sets `NonRudeHWND` during window creation only for non-fullscreen windows.
///
/// Freshly created fullscreen windows never have the property, so calling
/// `RemovePropW` on them is unnecessary.
pub(crate) fn set_on_create(hwnd: HWND, fullscreen: bool) {
    if should_set_on_create(fullscreen) {
        crate::window::set_non_rude_hwnd(hwnd, true);
    }
}

/// Returns whether `NonRudeHWND` should be set during `WindowsWindow::new`.
pub(crate) fn should_set_on_create(fullscreen: bool) -> bool {
    !fullscreen
}

/// Removes `NonRudeHWND`, ignoring `ERROR_SUCCESS` when the property is absent.
///
/// Clears the calling thread's last error first so a stale error cannot mask an
/// absent-property return from `RemovePropW`.
pub(crate) fn remove_prop(hwnd: HWND) -> windows::core::Result<()> {
    unsafe { SetLastError(ERROR_SUCCESS) };
    let result = unsafe { RemovePropW(hwnd, w!("NonRudeHWND")) };
    ignore_absent_property(result)
}

/// Returns whether a `RemovePropW` error code means the property was absent
/// (`ERROR_SUCCESS` / `HRESULT(0)`).
pub(crate) fn is_absent_property_error(code: windows::core::HRESULT) -> bool {
    code == ERROR_SUCCESS.to_hresult()
}

/// Treats `RemovePropW` returning `NULL` with `ERROR_SUCCESS` as success while
/// preserving genuine non-zero Win32 errors for callers to log.
pub(crate) fn ignore_absent_property(
    result: windows::core::Result<HANDLE>,
) -> windows::core::Result<()> {
    match result {
        Ok(_) => Ok(()),
        Err(error) if is_absent_property_error(error.code()) => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::{ignore_absent_property, is_absent_property_error, should_set_on_create};
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_WINDOW_HANDLE, ERROR_SUCCESS, HANDLE,
    };

    #[test]
    fn sets_non_rude_on_create_only_when_not_fullscreen() {
        assert!(should_set_on_create(false));
        assert!(!should_set_on_create(true));
    }

    #[test]
    fn ignores_absent_property_error_success() {
        let error = windows::core::Error::from_hresult(ERROR_SUCCESS.to_hresult());
        assert!(is_absent_property_error(error.code()));
        assert!(ignore_absent_property(Err(error)).is_ok());
    }

    #[test]
    fn preserves_handle_ok() {
        assert!(ignore_absent_property(Ok(HANDLE(1 as _))).is_ok());
    }

    #[test]
    fn preserves_nonzero_win32_errors() {
        for win32 in [ERROR_INVALID_WINDOW_HANDLE, ERROR_ACCESS_DENIED] {
            let error = windows::core::Error::from_hresult(win32.to_hresult());
            assert!(!is_absent_property_error(error.code()));
            let preserved =
                ignore_absent_property(Err(error)).expect_err("non-zero Win32 error must survive");
            assert_eq!(preserved.code(), win32.to_hresult());
        }
    }
}
