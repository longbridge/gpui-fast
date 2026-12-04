//! Anchored elements shown beyond their window ([`Anchored::beyond_window`]).
//!
//! An opted-in anchored element is fitted to the room the platform gives —
//! the visible area of the window's screen, in window coordinates — instead
//! of the window, and its content mask becomes that room. It stays in the
//! window's element tree: layout, hit testing, focus, actions and
//! accessibility are the window's, at window coordinates. Only its drawing
//! goes elsewhere: it paints into a band of its own ([`bands`]), and
//! presenting a frame hands each band, moved to the popup's origin, to the
//! platform's [`PlatformPopupHost`], which shows it above the window on a
//! surface of its own, while the window draws the rest ([`present`]).
//! Pointer input on a popup comes back to the window as the window's own
//! input. A press the window cannot see — on its title bar, on another
//! application — reaches only the popups' listeners ([`outside_press`]).
//!
//! A window that shows no popup does no more than check an empty table.

pub(crate) mod bands;
pub(crate) mod outside_press;
pub(crate) mod present;
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
pub(crate) mod test_host;

use std::ops::Range;

use collections::{FxHashMap, FxHashSet};

use crate::{Anchored, Bounds, ContentMask, GlobalElementId, Pixels, PlatformInput, Scene, Window};

/// Where a platform shows popups: each on a surface of its own, above the
/// window, drawing the part of the window's scene the popup painted, moved
/// to the popup's origin.
#[doc(hidden)]
pub trait PlatformPopupHost {
    /// The room popups may take, in window coordinates: the visible area of
    /// the screen the window is shown on. `None` while there is none.
    fn popup_room(&self) -> Option<Bounds<Pixels>>;

    /// Shows `popup`, or moves and draws it again, drawing `scene`, whose
    /// origin is the popup's.
    fn present_popup(&self, popup: &PopupFrame, scene: &Scene);

    /// Hides popup `popup`, given by [`PopupFrame::id`].
    fn hide_popup(&self, popup: u64);
}

/// A popup as presented: where it is and what takes input on it.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct PopupFrame {
    id: u64,
    parent: Option<u64>,
    bounds: Bounds<Pixels>,
    input_regions: Vec<Bounds<Pixels>>,
}

impl PopupFrame {
    /// The input a platform hands a window showing popups for a press the
    /// window cannot see (on its title bar, on another window or
    /// application, or the application losing focus), so that the popups'
    /// `on_mouse_down_out` listeners run. Only the popups' mouse listeners
    /// receive it.
    pub fn outside_press() -> PlatformInput {
        outside_press::input()
    }

    /// The popup's identity, the same while it stays shown.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The popup it was opened from, which it is shown above.
    pub fn parent(&self) -> Option<u64> {
        self.parent
    }

    /// Where the popup is, in window coordinates, on whole device pixels.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    /// Where the popup takes pointer input, in window coordinates: what can
    /// be hit there. Elsewhere — a shadow, the room kept around what it
    /// draws — a press belongs to what is below.
    pub fn input_regions(&self) -> &[Bounds<Pixels>] {
        &self.input_regions
    }
}

/// The [`Anchored`] field: whether it was opted in, and the popup it paints
/// into this frame.
#[derive(Default)]
pub(crate) struct AnchoredBeyond {
    enabled: bool,
    scope: Option<Scope>,
}

#[derive(Clone, Copy)]
struct Scope {
    band: u32,
    room: Bounds<Pixels>,
}

impl Anchored {
    /// Lets this element leave its window. Where the platform can show content outside a
    /// window, the element is fitted to the visible area of the screen the window is on
    /// instead of the window, and drawn above the window on a surface of its own; its input,
    /// focus, actions and accessibility stay the window's. Elsewhere, or when an ancestor
    /// clips it (it is not inside `deferred`), it stays in the window, fitted as before.
    ///
    /// A press the window cannot see while the element is shown beyond it — on the window's
    /// title bar, on another window or application — reaches only the mouse listeners
    /// registered inside this element. An element that closes with `on_mouse_down_out` must
    /// register that listener inside this anchored element, or such a press will not close it.
    pub fn beyond_window(mut self) -> Self {
        self.fast_beyond_window.enabled = true;
        self
    }
}

/// What identifies a popup from frame to frame: the element id path its
/// anchored element is prepainted under, and how many popups were
/// prepainted under the same path before it in the frame.
type PopupKey = (GlobalElementId, u32);

/// A popup a window draws.
struct Popup {
    key: PopupKey,
    /// The identity the platform knows it by.
    id: u64,
    /// The band of the popup it was opened from.
    parent: Option<u32>,
    /// The room it was fitted in.
    room: Bounds<Pixels>,
}

/// The [`Window`] field: the popups the window draws and the platform shows.
#[derive(Default)]
pub(crate) struct WindowPopups {
    /// The popups by band, band `b` at `b - 1`.
    popups: Vec<Option<Popup>>,
    pub(crate) by_key: FxHashMap<PopupKey, u32>,
    next_id: u64,
    /// This frame: how many popups were prepainted under each id path.
    ordinals: FxHashMap<GlobalElementId, u32>,
    /// This frame: the room the platform gives, once asked.
    room: Option<Option<Bounds<Pixels>>>,
    /// This frame: the bands of the popups being prepainted, innermost last.
    active: Vec<u32>,
    /// This frame: the deferred draws each popup's content deferred, by
    /// their index, and the popup whose deferred draw is being prepainted.
    deferred_in: Vec<(Range<usize>, u32)>,
    deferred_parent: Option<u32>,
    /// The anchored elements already logged as staying in the window.
    logged: FxHashSet<PopupKey>,
    /// What the platform shows ([`present`]).
    pub(crate) shown: present::Shown,
    /// The scene a popup is handed to the platform in, kept from one present
    /// to the next so that presenting allocates nothing.
    scene: Scene,
    /// How many frames were drawn, this one included.
    pub(crate) frames: u64,
}

impl WindowPopups {
    fn popup(&self, band: u32) -> Option<&Popup> {
        self.popups.get(band as usize - 1)?.as_ref()
    }

    /// The band of the popup `key`, taking a free one for a new popup.
    fn band(&mut self, key: PopupKey, parent: Option<u32>, room: Bounds<Pixels>) -> Option<u32> {
        if let Some(&band) = self.by_key.get(&key) {
            let popup = self.popups[band as usize - 1].as_mut()?;
            popup.room = room;
            popup.parent = parent.or(popup.parent);
            return Some(band);
        }
        let index = match self.popups.iter().position(Option::is_none) {
            Some(index) => index,
            None if (self.popups.len() as u32) < bands::MAX_BANDS => {
                self.popups.push(None);
                self.popups.len() - 1
            }
            None => return None,
        };
        let band = index as u32 + 1;
        self.next_id += 1;
        self.popups[index] = Some(Popup {
            key: key.clone(),
            id: self.next_id,
            parent,
            room,
        });
        self.by_key.insert(key, band);
        Some(band)
    }
}

/// A frame starts prepainting: popups not drawn last frame are let go, and
/// the frame's bookkeeping starts afresh.
pub(crate) fn begin_frame(window: &mut Window) {
    let popups = &mut window.fast_popups;
    popups.frames += 1;
    popups.ordinals.clear();
    popups.room = None;
    popups.active.clear();
    popups.deferred_in.clear();
    popups.deferred_parent = None;
    if popups.by_key.is_empty() {
        return;
    }
    let scene = &window.rendered_frame.scene;
    let drawn: FxHashSet<u32> = scene
        .fast_popups
        .operations
        .popup_ranges(scene.len())
        .map(|(band, _)| band)
        .collect();
    for (index, slot) in popups.popups.iter_mut().enumerate() {
        if slot.is_some() && !drawn.contains(&(index as u32 + 1)) {
            let popup = slot.take().unwrap();
            popups.by_key.remove(&popup.key);
        }
    }
}

/// The deferred draw `deferred_draw_ix` is prepainted: a popup in it opened
/// from the popup that deferred it.
pub(crate) fn begin_deferred_prepaint(window: &mut Window, deferred_draw_ix: usize) {
    let popups = &mut window.fast_popups;
    popups.deferred_parent = popups
        .deferred_in
        .iter()
        .rev()
        .find(|(range, _)| range.contains(&deferred_draw_ix))
        .map(|(_, band)| *band);
}

/// The room `anchored` is fitted in: `limits`, the window, unless it shows
/// beyond the window, when it is the room the platform gives and the element
/// takes its popup's band.
pub(crate) fn limits(
    anchored: &mut AnchoredBeyond,
    window: &mut Window,
    limits: Bounds<Pixels>,
) -> Bounds<Pixels> {
    anchored.scope = None;
    if !anchored.enabled {
        return limits;
    }
    let room = match window.fast_popups.room {
        Some(room) => room,
        None => {
            let room = window
                .platform_window
                .popup_host()
                .and_then(|host| host.popup_room());
            window.fast_popups.room = Some(room);
            room
        }
    };
    let Some(room) = room else {
        return limits;
    };
    let key = key(window);
    let mask = window.content_mask().bounds;
    // Inside a popup, the content mask is the room unless something clips;
    // in the window, it is the window's unless something clips.
    let parent = match window.fast_popups.active.last().copied() {
        Some(band) if mask == room => Some(band),
        _ if mask == limits => window.fast_popups.deferred_parent,
        _ => {
            if window.fast_popups.logged.insert(key) {
                log::debug!(
                    "beyond_window: an ancestor clips this anchored element; it stays in the window"
                );
            }
            return limits;
        }
    };
    let Some(band) = window.fast_popups.band(key, parent, room) else {
        return limits;
    };
    anchored.scope = Some(Scope { band, room });
    room
}

fn key(window: &mut Window) -> PopupKey {
    let path = window.with_global_id("beyond-window".into(), |id, _| id.clone());
    let ordinal = window.fast_popups.ordinals.entry(path.clone()).or_default();
    let key = (path, *ordinal);
    *ordinal += 1;
    key
}

/// Runs `f`, the prepaint of `anchored`'s children, with the room as their
/// content mask when it shows beyond the window.
pub(crate) fn prepaint_scope<R>(
    anchored: &AnchoredBeyond,
    window: &mut Window,
    f: impl FnOnce(&mut Window) -> R,
) -> R {
    let Some(scope) = anchored.scope else {
        return f(window);
    };
    let deferred = window.next_frame.deferred_draws.len();
    window.fast_popups.active.push(scope.band);
    let previous = bands::switch_prepaint_to(window, scope.band);
    // Replaced, not intersected: the window's own mask would clip it.
    window
        .content_mask_stack
        .push(ContentMask { bounds: scope.room });
    let result = f(window);
    window.content_mask_stack.pop();
    bands::switch_prepaint_to(window, previous);
    window.fast_popups.active.pop();
    note_deferred(window, deferred, scope.band);
    result
}

/// The deferred draws from `start` on were deferred inside popup `band`.
fn note_deferred(window: &mut Window, start: usize, band: u32) {
    let deferred = start..window.next_frame.deferred_draws.len();
    if !deferred.is_empty() {
        window.fast_popups.deferred_in.push((deferred, band));
    }
}

/// Runs `f`, the paint of `anchored`'s children, into its popup's band, with
/// the room as their content mask, when it shows beyond the window.
pub(crate) fn paint_scope<R>(
    anchored: &AnchoredBeyond,
    window: &mut Window,
    f: impl FnOnce(&mut Window) -> R,
) -> R {
    let Some(scope) = anchored.scope else {
        return f(window);
    };
    let previous = bands::current(window);
    bands::switch_to(window, scope.band);
    window
        .content_mask_stack
        .push(ContentMask { bounds: scope.room });
    let result = f(window);
    window.content_mask_stack.pop();
    bands::switch_to(window, previous);
    result
}

impl Window {
    /// Has the test platform's window show popups beyond itself, in `room`
    /// (window coordinates), or, with `None`, not at all.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_popup_room(&mut self, room: Option<Bounds<Pixels>>) {
        test_host::set_room(self, room);
    }
}
