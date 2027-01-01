//! What a window is made from, handed to its window procedure.
//!
//! `CreateWindowExW` can carry a pointer to it in `lpCreateParams`, but a
//! `WM_NCCREATE` need not come from `CreateWindowExW`: any program on the
//! desktop can send one to a window that exists already, with a pointer of its
//! choosing. So the context waits on this thread instead, and no address in a
//! message is ever used.

use std::{
    any::{Any, TypeId},
    cell::Cell,
    ffi::c_void,
};

use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GWLP_USERDATA};

use crate::get_window_long;

thread_local! {
    static CREATING: Cell<Option<(TypeId, *mut c_void)>> = const { Cell::new(None) };
}

/// Keeps a context waiting for the window made next on this thread. Dropping it
/// puts back what an outer creation left waiting.
pub(crate) struct Creating(Option<(TypeId, *mut c_void)>);

impl Creating {
    /// The `WM_NCCREATE` of the window made next gets `context` from
    /// [`take_context`].
    ///
    /// # Safety
    ///
    /// `context` must outlive this value, and nothing else may use it while the
    /// window is made.
    pub(crate) unsafe fn from<C: Any>(context: *mut C) -> Self {
        Self(CREATING.replace(Some((TypeId::of::<C>(), context.cast()))))
    }
}

impl Drop for Creating {
    fn drop(&mut self) {
        CREATING.set(self.0.take());
    }
}

/// The context waiting for the new window `hwnd`, once, on its `WM_NCCREATE`.
///
/// `None` when no window is being made from a `C`, or `hwnd` has its data
/// already: then the message is not `CreateWindowExW`'s.
///
/// # Safety
///
/// The reference must not outlive the message being handled.
pub(crate) unsafe fn take_context<'a, C: Any>(hwnd: HWND) -> Option<&'a mut C> {
    if get_window_long(hwnd, GWLP_USERDATA) != 0 {
        return None;
    }
    let (_, context) = CREATING
        .get()
        .filter(|(kind, _)| *kind == TypeId::of::<C>())?;
    CREATING.set(None);
    // SAFETY: a live `Creating` on this thread put it there for a `C`, and
    // clearing the slot makes this the only use.
    Some(unsafe { &mut *context.cast::<C>() })
}

#[cfg(test)]
mod tests {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::{
            CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
            RegisterClassW, SendMessageW, WM_NCCREATE, WNDCLASSW,
        },
    };
    use windows::core::w;

    use super::{Creating, take_context};
    use crate::set_window_long;

    struct Context(Vec<HWND>);

    unsafe extern "system" fn procedure(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            let Some(context) = (unsafe { take_context::<Context>(hwnd) }) else {
                return LRESULT(0);
            };
            context.0.push(hwnd);
            unsafe { set_window_long(hwnd, GWLP_USERDATA, 1) };
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_with<C: 'static, R>(context: &mut C, create: impl FnOnce() -> R) -> R {
        // SAFETY: the borrow lasts until `create` has returned.
        let _creating = unsafe { Creating::from(context) };
        create()
    }

    fn create() -> windows::core::Result<HWND> {
        unsafe {
            CreateWindowExW(
                Default::default(),
                w!("gpui_fast_creation"),
                None,
                Default::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
    }

    #[test]
    fn only_the_window_being_made_gets_the_context() {
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: w!("gpui_fast_creation"),
            ..Default::default()
        };
        unsafe { RegisterClassW(&class) };
        // An address nothing is mapped at, as one from another program.
        let sent = CREATESTRUCTW {
            lpCreateParams: 0x10 as *mut _,
            ..Default::default()
        };
        let send = |hwnd| unsafe {
            SendMessageW(
                hwnd,
                WM_NCCREATE,
                None,
                Some(LPARAM(&raw const sent as isize)),
            )
        };

        let mut context = Context(Vec::new());
        let window = create_with(&mut context, create).unwrap();
        assert_eq!(context.0, [window]);

        // With nothing being made, and while another window is.
        assert_eq!(send(window), LRESULT(0));
        let mut other = Context(Vec::new());
        let second = create_with(&mut other, || {
            assert_eq!(send(window), LRESULT(0));
            create()
        })
        .unwrap();
        assert_eq!(context.0, [window]);
        assert_eq!(other.0, [second]);

        // A context of another kind is not taken for this one, and is kept.
        let kept = create_with(&mut 7u32, || {
            assert!(create().is_err());
            unsafe { take_context::<u32>(HWND::default()) }.copied()
        });
        assert_eq!(kept, Some(7));
        assert!(create().is_err());

        unsafe {
            DestroyWindow(window).unwrap();
            DestroyWindow(second).unwrap();
        }
    }
}
