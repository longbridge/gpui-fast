//! `Window::start_window_move`: hands the window to the window server, which
//! then moves it with the pointer.
//!
//! The window server keeps the pointer over the place in the window of the
//! event it is handed. An app starts the move once a drag passes a slop, and
//! from that drag the window would stay behind by the way from the press: the
//! slop, and with a busy main thread, whose drags AppKit coalesces, up to all
//! of a quick drag. So the drag is handed over at the place of its press.

use std::rc::Rc;

use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSEvent, NSEventType};
use objc2_foundation::NSOperatingSystemVersion;
use parking_lot::Mutex;

use super::clear_pointer_capture;
use crate::window::{MacWindowState, is_macos_version_at_least};

pub(crate) fn start(state: &Rc<Mutex<MacWindowState>>) {
    let (window, press) = {
        let state = state.lock();
        if state.simple_fullscreen_state.is_some() {
            return;
        }
        (
            state.native_window,
            state.last_left_mouse_down_event.clone(),
        )
    };
    clear_pointer_capture(state);
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let current: Option<Retained<NSEvent>> = msg_send![app, currentEvent];
        let press = press.map(|press| Retained::cast_unchecked::<NSEvent>(press));
        let event = event_to_move_from(current, press.as_deref(), takes_made_events());
        let _: () = msg_send![window, performWindowDragWithEvent: event.as_deref()];
    }
}

/// Whether the window server moves a window from an event the app made. Tried
/// on macOS 27.2.1 only, so older systems keep getting the current event.
fn takes_made_events() -> bool {
    is_macos_version_at_least(NSOperatingSystemVersion {
        majorVersion: 27,
        minorVersion: 0,
        patchVersion: 0,
    })
}

fn event_to_move_from(
    current: Option<Retained<NSEvent>>,
    press: Option<&NSEvent>,
    takes_made_events: bool,
) -> Option<Retained<NSEvent>> {
    let at_press = match (&current, press) {
        (Some(current), Some(press)) if takes_made_events => drag_at_press(current, press),
        _ => None,
    };
    at_press.or(current)
}

/// `drag` at the place in the window where `press` was, if it is a left drag
/// in the window of `press`.
///
/// The window keeps each left press on its content until the release, so
/// `press` is the one `drag` goes on from. Their event numbers cannot tell:
/// the system matches those of a press and its release only.
fn drag_at_press(drag: &NSEvent, press: &NSEvent) -> Option<Retained<NSEvent>> {
    if drag.r#type() != NSEventType::LeftMouseDragged || drag.windowNumber() != press.windowNumber()
    {
        return None;
    }
    unsafe {
        msg_send![
            class!(NSEvent),
            mouseEventWithType: drag.r#type(),
            location: press.locationInWindow(),
            modifierFlags: drag.modifierFlags(),
            timestamp: drag.timestamp(),
            windowNumber: drag.windowNumber(),
            context: None::<&AnyObject>,
            eventNumber: drag.eventNumber(),
            clickCount: drag.clickCount(),
            pressure: drag.pressure()
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::{drag_at_press, event_to_move_from};
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
    use objc2_foundation::{NSInteger, NSPoint};

    /// The system numbers a press and its release, and gives a drag 0.
    fn event(kind: NSEventType, x: f64, window: NSInteger, number: NSInteger) -> Retained<NSEvent> {
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                class!(NSEvent),
                mouseEventWithType: kind,
                location: NSPoint::new(x, 20.),
                modifierFlags: NSEventModifierFlags::Shift,
                timestamp: x * 2.,
                windowNumber: window,
                context: None::<&AnyObject>,
                eventNumber: number,
                clickCount: 1 as NSInteger,
                pressure: 0.5f32
            ]
        };
        event.expect("mouse event")
    }

    #[test]
    fn a_drag_moves_the_window_from_the_place_of_its_press() {
        let press = event(NSEventType::LeftMouseDown, 10., 7, 41);
        let drag = event(NSEventType::LeftMouseDragged, 130., 7, 0);
        let made = event_to_move_from(Some(drag.clone()), Some(&press), true).unwrap();
        assert_eq!(made.locationInWindow(), press.locationInWindow());
        // All else is the drag's.
        assert_eq!(made.r#type(), NSEventType::LeftMouseDragged);
        assert_eq!(made.modifierFlags(), drag.modifierFlags());
        assert_eq!(made.timestamp(), drag.timestamp());
        assert_eq!(made.windowNumber(), 7);
        assert_eq!(made.eventNumber(), 0);
        assert_eq!(made.clickCount(), 1);
        assert_eq!(made.pressure(), 0.5);
    }

    #[test]
    fn any_other_move_starts_from_the_current_event() {
        let press = event(NSEventType::LeftMouseDown, 10., 7, 41);
        let drag = event(NSEventType::LeftMouseDragged, 130., 7, 0);
        let same = |current: &Retained<NSEvent>, press: Option<&NSEvent>, takes_made_events| {
            let event = event_to_move_from(Some(current.clone()), press, takes_made_events);
            assert_eq!(
                event.as_ref().map(Retained::as_ptr),
                Some(Retained::as_ptr(current))
            );
        };
        // An older system.
        same(&drag, Some(&press), false);
        // No press kept, or one in another window.
        same(&drag, None, true);
        same(
            &event(NSEventType::LeftMouseDragged, 130., 8, 0),
            Some(&press),
            true,
        );
        // Not a left drag.
        same(&press, Some(&press), true);
        same(
            &event(NSEventType::RightMouseDragged, 130., 7, 0),
            Some(&press),
            true,
        );
        assert!(drag_at_press(&press, &press).is_none());
        assert!(event_to_move_from(None, Some(&press), true).is_none());
    }
}
