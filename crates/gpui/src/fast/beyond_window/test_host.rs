//! The test platform's popup host: off until a test gives a window a room
//! ([`crate::Window::simulate_popup_room`]); then it records what it is
//! asked to show.

use collections::FxHashMap;

use crate::{Bounds, Pixels, Scene, TestWindow, Window};

use super::{PlatformPopupHost, PopupFrame};

/// The [`TestWindow`] field.
#[derive(Default)]
pub(crate) struct TestPopupHost {
    room: Option<Bounds<Pixels>>,
    /// The popups shown, by id, with how many operations each last drew.
    pub(crate) shown: FxHashMap<u64, (PopupFrame, usize)>,
    /// How many times a popup was presented, and hidden.
    pub(crate) presents: usize,
    pub(crate) hides: usize,
}

/// `PlatformWindow::popup_host` of a [`TestWindow`].
pub(crate) fn host(window: &TestWindow) -> Option<&dyn PlatformPopupHost> {
    let simulated = window.0.lock().fast_popup_host.room.is_some();
    simulated.then_some(window as &dyn PlatformPopupHost)
}

pub(crate) fn set_room(window: &mut Window, room: Option<Bounds<Pixels>>) {
    if let Some(test_window) = window.platform_window.as_test() {
        test_window.0.lock().fast_popup_host.room = room;
    }
}

/// What the test platform's host of `window` shows, presented and hid.
#[cfg(test)]
pub(crate) fn with_host<R>(window: &mut Window, f: impl FnOnce(&TestPopupHost) -> R) -> R {
    let test_window = window
        .platform_window
        .as_test()
        .expect("a test platform window");
    f(&test_window.0.lock().fast_popup_host)
}

impl PlatformPopupHost for TestWindow {
    fn popup_room(&self) -> Option<Bounds<Pixels>> {
        self.0.lock().fast_popup_host.room
    }

    fn present_popup(&self, popup: &PopupFrame, scene: &Scene) {
        let mut state = self.0.lock();
        let host = &mut state.fast_popup_host;
        host.presents += 1;
        host.shown
            .insert(popup.id(), (popup.clone(), scene.paint_operations.len()));
    }

    fn hide_popup(&self, popup: u64) {
        let mut state = self.0.lock();
        let host = &mut state.fast_popup_host;
        host.hides += 1;
        host.shown.remove(&popup);
    }
}
