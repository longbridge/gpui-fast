//! Raw touches for elements that want them, such as a touch screen in a car.
//!
//! Every touch is routed when it starts: to the gesture recognizer, which turns
//! it into mouse, click, scroll and long-press events, or to one element that
//! claimed it with [`Interactivity::on_touch`]. The deepest element under the
//! touch that handles touches, taps or scrolls decides, like Flutter's gesture
//! arena: bubble order visits the frontmost element first.

use crate::{
    App, DispatchPhase, GlobalElementId, Hitbox, Interactivity, MouseEvent, TouchEvent, TouchId,
    TouchPhase, Window,
};
use gpui_util::collections::FxHashMap;
use std::mem;

pub(crate) type TouchListener = Box<dyn Fn(&TouchEvent, &mut Window, &mut App) + 'static>;

/// Where each touch in progress goes, decided when it started.
#[derive(Default)]
pub(crate) struct Routes {
    touches: FxHashMap<TouchId, TouchRoute>,
    /// The elements following a touch in every phase while the gesture
    /// recognizer still handles it.
    shared: FxHashMap<TouchId, Vec<GlobalElementId>>,
}

/// Where one touch's events go. Decided while its [`TouchPhase::Started`] is
/// dispatched: the first listener to decide wins.
#[derive(Clone, Debug, PartialEq)]
enum TouchRoute {
    /// Its started event is being dispatched and nobody has decided yet.
    Deciding,
    /// The gesture recognizer, which turns it into mouse and scroll events.
    Gestures,
    /// The element that claimed it: every later phase goes to its touch
    /// listeners wherever it is drawn now, and no events are synthesized.
    Claimed(GlobalElementId),
}

impl MouseEvent for TouchEvent {}

impl Routes {
    /// The one transition out of [`TouchRoute::Deciding`]; decided routes stay.
    fn decide(&mut self, touch: TouchId, decided: TouchRoute) {
        if let Some(route @ TouchRoute::Deciding) = self.touches.get_mut(&touch) {
            *route = decided;
        }
    }

    fn is_claimed(&self, touch: TouchId) -> bool {
        matches!(self.touches.get(&touch), Some(TouchRoute::Claimed(_)))
    }
}

impl Window {
    /// Claims a touch for `owner` while the touch's [`TouchPhase::Started`] is
    /// dispatched, unless a deeper element decided first. Returns whether
    /// `owner` now owns it: its later phases then reach the touch listeners
    /// that check [`Window::touch_owner`], and never become mouse, click,
    /// scroll or long-press events. `on_touch` does this for you.
    pub fn claim_touch(&mut self, touch: TouchId, owner: &GlobalElementId) -> bool {
        self.fast_touch_routes
            .decide(touch, TouchRoute::Claimed(owner.clone()));
        self.touch_owner(touch) == Some(owner)
    }

    /// The element that claimed this touch with [`Window::claim_touch`], if any.
    pub fn touch_owner(&self, touch: TouchId) -> Option<&GlobalElementId> {
        match self.fast_touch_routes.touches.get(&touch) {
            Some(TouchRoute::Claimed(owner)) => Some(owner),
            Some(TouchRoute::Deciding | TouchRoute::Gestures) | None => None,
        }
    }

    /// Leaves a touch to the gesture recognizer (taps, pans, long presses)
    /// while the touch's [`TouchPhase::Started`] is dispatched, unless a deeper
    /// element decided first. Call it from a `TouchEvent` listener of a custom
    /// element that handles taps or scrolls itself, when the touch starts over
    /// it: an ancestor's `on_touch` then cannot take the touch, as for a div
    /// with `on_click` or `on_scroll` (which calls this for you).
    pub fn leave_touch_to_gestures(&mut self, touch: TouchId) {
        self.fast_touch_routes.decide(touch, TouchRoute::Gestures);
    }
}

impl Interactivity {
    /// Bind the given callback to raw touches that start over this element, opting it out of
    /// touch-to-mouse emulation: such a touch reaches touch listeners in every phase, even
    /// after the element or the finger moves, and is never turned into mouse, click, scroll or
    /// long-press events. A deeper element under the touch that handles touches, taps or
    /// scrolls takes the touch instead. Needs an element id, like `on_click`.
    /// The imperative API equivalent to [`StatefulInteractiveElement::on_touch`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_touch(&mut self, listener: impl Fn(&TouchEvent, &mut Window, &mut App) + 'static) {
        self.fast_touch_listeners.push(Box::new(listener));
    }
}

/// Routes a touch event. Returns whether an element claimed it, in which case
/// the gesture recognizer must not see it.
pub(crate) fn dispatch(window: &mut Window, event: &TouchEvent, cx: &mut App) -> bool {
    if event.phase == TouchPhase::Started {
        window
            .fast_touch_routes
            .touches
            .insert(event.id, TouchRoute::Deciding);
        // Hit-tested where the touch starts; the mouse stays where it was.
        let mouse_position = mem::replace(&mut window.mouse_position, event.position);
        window.dispatch_mouse_event(event, cx);
        window.mouse_position = mouse_position;
        window
            .fast_touch_routes
            .decide(event.id, TouchRoute::Gestures);
    }
    let claimed = window.fast_touch_routes.is_claimed(event.id);
    let shared = window.fast_touch_routes.shared.contains_key(&event.id);
    if (claimed || shared) && event.phase != TouchPhase::Started {
        cx.propagate_event = true;
        window.dispatch_mouse_event(event, cx);
    }
    if matches!(event.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
        window.fast_touch_routes.touches.remove(&event.id);
        window.fast_touch_routes.shared.remove(&event.id);
    }
    if claimed && event.phase == TouchPhase::Ended {
        // The platform's touch-release handler may inspect the input handler as
        // soon as this returns, and input handlers are registered during draw.
        if window.invalidator.is_dirty() {
            window.draw(cx).clear(cx);
        }
    }
    claimed
}

/// Registers the listener that routes touches for this element. With `on_touch`
/// listeners it claims the touches starting over it, unless it also handles taps
/// or scrolls itself: then its touch listeners see them too, and the gesture
/// recognizer still makes the clicks. Without `on_touch` listeners, an element
/// that handles taps or scrolls keeps touches from an ancestor's `on_touch`.
pub(crate) fn paint_listeners(
    interactivity: &mut Interactivity,
    global_id: Option<&GlobalElementId>,
    hitbox: &Hitbox,
    window: &mut Window,
) {
    // To let another handler keep its touches, add it to this list.
    let handles_gestures = !interactivity.click_listeners.is_empty()
        || !interactivity.aux_click_listeners.is_empty()
        || !interactivity.mouse_down_listeners.is_empty()
        || !interactivity.mouse_up_listeners.is_empty()
        || !interactivity.scroll_listeners.is_empty()
        || interactivity.scroll_offset.is_some()
        || interactivity.drag_listener.is_some();
    let touch_listeners = mem::take(&mut interactivity.fast_touch_listeners);
    let hitbox = hitbox.clone();
    if let Some(owner) = global_id.filter(|_| !touch_listeners.is_empty() && !handles_gestures) {
        let owner = owner.clone();
        window.on_mouse_event(move |event: &TouchEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            if event.phase == TouchPhase::Started && hitbox.is_hovered(window) {
                window.claim_touch(event.id, &owner);
            }
            // The claim, not a hit test, routes later phases: the element may have moved.
            if window.touch_owner(event.id) == Some(&owner) {
                for listener in touch_listeners.iter() {
                    listener(event, window, cx);
                }
            }
        })
    } else if let Some(owner) = global_id.filter(|_| !touch_listeners.is_empty()) {
        let owner = owner.clone();
        window.on_mouse_event(move |event: &TouchEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            if event.phase == TouchPhase::Started && hitbox.is_hovered(window) {
                window.leave_touch_to_gestures(event.id);
                let following = window.fast_touch_routes.shared.entry(event.id).or_default();
                following.push(owner.clone());
            }
            let follows = window
                .fast_touch_routes
                .shared
                .get(&event.id)
                .is_some_and(|following| following.contains(&owner));
            if follows {
                for listener in touch_listeners.iter() {
                    listener(event, window, cx);
                }
            }
        })
    } else if handles_gestures {
        window.on_mouse_event(move |event: &TouchEvent, phase, window, _| {
            if phase == DispatchPhase::Bubble
                && event.phase == TouchPhase::Started
                && hitbox.is_hovered(window)
            {
                window.leave_touch_to_gestures(event.id);
            }
        })
    }
}

pub(crate) fn on_touch(
    interactivity: &mut Interactivity,
    listener: impl Fn(&TouchEvent, &mut Window, &mut App) + 'static,
) {
    interactivity.on_touch(listener);
}

pub(crate) fn has_listeners(interactivity: &Interactivity) -> bool {
    !interactivity.fast_touch_listeners.is_empty()
}
