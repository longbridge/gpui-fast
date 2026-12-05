//! Deferred layers shown beyond their window ([`Deferred::beyond_window`]).
//!
//! An opted-in layer's content is placed in the room the platform gives —
//! the visible area of the window's screen, in window coordinates — instead
//! of the window ([`Window::beyond_window_area`]), and its content mask
//! becomes that room. It stays in the window's element tree: layout, hit
//! testing, focus, actions and accessibility are the window's, at window
//! coordinates. Only its drawing goes elsewhere: it paints into a band of its
//! own ([`bands`]), and presenting a frame hands each band, moved to the
//! popup's origin, to the platform's [`PlatformPopupHost`], which shows it
//! above the window on a surface of its own, while the window draws the rest
//! ([`present`]). Pointer input on a popup comes back to the window as the
//! window's own input. A press the window cannot see — on its title bar, on
//! another application — reaches only the popups' listeners
//! ([`outside_press`]).
//!
//! A window that shows no popup does no more than check an empty table.

pub(crate) mod bands;
pub(crate) mod outside_press;
pub(crate) mod present;
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
pub(crate) mod test_host;

use std::ops::Range;

use collections::{FxHashMap, FxHashSet};

use crate::{
    Anchor, Anchored, AnchoredFitMode, AnchoredPositionMode, Bounds, ContentMask, Deferred,
    GlobalElementId, Pixels, PlatformInput, Point, Scene, Window, elements::Placement, px, size,
    window::DrawPhase,
};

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

    /// Whether the platform places popups itself, the application knowing
    /// nothing of the screen (Wayland). [`Self::popup_room`] is then not
    /// asked: a popup placed by `anchored` is laid out as if nothing
    /// constrained it and described to the platform
    /// ([`PopupFrame::anchored`]), which may move it into view; any other
    /// popup is shown exactly where it is.
    fn places_popups(&self) -> bool {
        false
    }

    /// Where the platform placed popup `popup` since last asked: the frame
    /// GPUI laid it out at (the frame presented, less
    /// [`AnchoredPlacement::shift`]) and the one it got, in window
    /// coordinates. In the next frame, the popup's content is drawn that far
    /// from where it is laid out.
    fn take_popup_placement(&self, popup: u64) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let _ = popup;
        None
    }
}

/// How `anchored` placed a popup, for a platform that places popups itself
/// ([`PlatformPopupHost::places_popups`]): in window coordinates.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchoredPlacement {
    /// What it is attached to: a point, for an element placed at one.
    pub target: Bounds<Pixels>,
    /// The point of `target` it is attached at.
    pub target_anchor: Anchor,
    /// Its own point attached there.
    pub anchor: Anchor,
    /// How far it is moved from there.
    pub offset: Point<Pixels>,
    /// Whether it slides along an edge it would cross (`snap_to_window*`)
    /// rather than switching to the other side.
    pub slide: bool,
    /// How far its content is drawn from where it is laid out, following
    /// the platform's last placement: the frame presented, less this, is
    /// where GPUI laid it out, which the platform places it from.
    pub shift: Point<Pixels>,
    /// Where it laid itself out (before [`Self::shift`]): the box the
    /// platform places, the rest of the frame (shadows, room for motion)
    /// going along around it.
    pub bounds: Bounds<Pixels>,
}

/// A popup as presented: where it is and what takes input on it.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct PopupFrame {
    id: u64,
    parent: Option<u64>,
    bounds: Bounds<Pixels>,
    input_regions: Vec<Bounds<Pixels>>,
    anchored: Option<AnchoredPlacement>,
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

    /// How `anchored` placed the popup, where the platform places popups
    /// itself; `None` for a popup to show exactly at [`Self::bounds`].
    pub fn anchored(&self) -> Option<&AnchoredPlacement> {
        self.anchored.as_ref()
    }
}

/// The [`DeferredDraw`](crate::window::DeferredDraw) field: whether the
/// layer was opted in, and, once prepainted, the popup it paints into.
#[derive(Clone, Copy, Default)]
pub(crate) struct DeferredBeyond {
    enabled: bool,
    scope: Option<Scope>,
}

#[derive(Clone, Copy)]
struct Scope {
    band: u32,
    room: Bounds<Pixels>,
}

impl Deferred {
    /// Lets this layer leave its window. Where the platform can show content outside a
    /// window, the layer is drawn above the window on a surface of its own and may be placed
    /// anywhere in [`Window::beyond_window_area`], the visible area of the screen the window
    /// is on; its input, focus, actions and accessibility stay the window's. Elsewhere it is
    /// drawn in the window as before.
    ///
    /// The layer's content places itself in that area: an [`anchored`](crate::anchored)
    /// element in it is fitted to the area instead of the window (so `snap_to_window` and
    /// `snap_to_window_with_margin` snap to the area's edges), and a positioning element of
    /// the application's own reads [`Window::beyond_window_area`] while it prepaints, using
    /// the viewport when that is `None`. A `deferred(..).beyond_window()` drawn inside such a
    /// layer is shown on a surface of its own above it; a plain `deferred` stays in it.
    ///
    /// A press the window cannot see while the layer is shown beyond it — on the window's
    /// title bar, on another window or application, or the application losing focus —
    /// reaches only the mouse listeners registered inside the deferred layer. A layer that
    /// closes with `on_mouse_down_out` must register that listener inside it, or such a press
    /// will not close it.
    pub fn beyond_window(mut self) -> Self {
        self.fast_beyond_window = true;
        self
    }
}

impl Window {
    /// While prepainting or painting a layer shown beyond the window (see
    /// [`Deferred::beyond_window`]): the area it may be placed in, the visible part of the
    /// screen the window is on, in window coordinates, which may start at negative
    /// coordinates. `None` anywhere else, on platforms that cannot show content outside a
    /// window, and where the platform does not tell the application the screen's geometry
    /// (Wayland): a layer placed there by its own positioning element is shown exactly where
    /// it is.
    pub fn beyond_window_area(&self) -> Option<Bounds<Pixels>> {
        let popup = self.fast_popups.popup(current_band(self))?;
        (!popup.placed_by_platform).then_some(popup.room)
    }
}

/// The popup band what is drawn now goes in.
fn current_band(window: &Window) -> u32 {
    match window.invalidator.inner.borrow().draw_phase {
        DrawPhase::Prepaint => bands::prepaint_band(window),
        DrawPhase::Paint => bands::current(window),
        _ => 0,
    }
}

/// The room popups get where the platform places them: none is known, so
/// `anchored` lays out as if nothing constrained it.
const UNCONSTRAINED: Bounds<Pixels> = Bounds {
    origin: Point {
        x: Pixels(-1_000_000.),
        y: Pixels(-1_000_000.),
    },
    size: crate::Size {
        width: Pixels(2_000_000.),
        height: Pixels(2_000_000.),
    },
};

/// Forwarded to by `Anchored::prepaint`: the area it is fitted in, `limits`
/// (the window) unless it is in a layer shown beyond the window. Where the
/// platform places popups, it lays out unconstrained, and its placement is
/// noted for the platform.
pub(crate) fn fit_anchored(
    anchored: &Anchored,
    window: &mut Window,
    bounds: Bounds<Pixels>,
    limits: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let band = bands::prepaint_band(window);
    let Some(popup) = window.fast_popups.popup_mut(band) else {
        return limits;
    };
    if popup.placed_by_platform && popup.anchored.is_none() {
        popup.anchored = Some(placement(anchored, bounds));
    }
    popup.room
}

fn placement(anchored: &Anchored, bounds: Bounds<Pixels>) -> AnchoredPlacement {
    let local = matches!(anchored.position_mode, AnchoredPositionMode::Local);
    let origin = if local {
        bounds.origin
    } else {
        Point::default()
    };
    let (target, target_anchor) = match anchored.placement {
        Placement::Attached { target, corner } => {
            (Bounds::new(target.origin + origin, target.size), corner)
        }
        Placement::At(position) => (
            Bounds::new(position + origin, size(px(0.), px(0.))),
            Anchor::TopLeft,
        ),
        Placement::InPlace => (
            Bounds::new(bounds.origin, size(px(0.), px(0.))),
            Anchor::TopLeft,
        ),
    };
    AnchoredPlacement {
        target,
        target_anchor,
        anchor: anchored.anchor,
        offset: anchored.offset.unwrap_or_default(),
        shift: Point::default(),
        bounds: Bounds::default(),
        slide: matches!(
            anchored.fit_mode,
            AnchoredFitMode::SnapToWindow | AnchoredFitMode::SnapToWindowWithMargin(_)
        ),
    }
}

/// Forwarded to by `Anchored::prepaint` once it placed itself: where the
/// platform places popups, where it laid itself out is noted for the
/// platform, and if the platform put it elsewhere, it moves there.
pub(crate) fn placed(window: &mut Window, desired: &mut Bounds<Pixels>) {
    let band = bands::prepaint_band(window);
    if let Some(popup) = window.fast_popups.popup_mut(band)
        && popup.placed_by_platform
    {
        if let Some(anchored) = &mut popup.anchored
            && anchored.bounds == Bounds::default()
        {
            anchored.bounds = *desired;
        }
        desired.origin += popup.shift;
    }
}

/// Forwarded to by [`Deferred`]'s prepaint once it deferred its child: the
/// deferred draw it made may leave the window.
pub(crate) fn opt_in(window: &mut Window, enabled: bool) {
    if enabled && let Some(draw) = window.next_frame.deferred_draws.last_mut() {
        draw.fast_beyond_window.enabled = true;
    }
}

/// What identifies a popup from frame to frame: the element id path its
/// deferred layer is prepainted under, and how many popups were prepainted
/// under the same path before it in the frame.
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
    /// The platform places it ([`PlatformPopupHost::places_popups`]).
    placed_by_platform: bool,
    /// How `anchored` placed it this frame, for such a platform.
    anchored: Option<AnchoredPlacement>,
    /// How far such a platform placed it from where it was laid out.
    shift: Point<Pixels>,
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
    /// This frame: the room the platform gives, once asked, and whether it
    /// places popups itself.
    room: Option<(Option<Bounds<Pixels>>, bool)>,
    /// This frame: the deferred draws each popup's content deferred, by
    /// their index.
    deferred_in: Vec<(Range<usize>, u32)>,
    /// What each deferred draw being prepainted or painted changed, innermost
    /// last, for [`finish_deferred`] to put back.
    entered: Vec<Entered>,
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
        self.popups.get((band as usize).checked_sub(1)?)?.as_ref()
    }

    fn popup_mut(&mut self, band: u32) -> Option<&mut Popup> {
        self.popups
            .get_mut((band as usize).checked_sub(1)?)?
            .as_mut()
    }

    /// The band of the popup `key`, taking a free one for a new popup.
    fn band(
        &mut self,
        key: PopupKey,
        parent: Option<u32>,
        room: Bounds<Pixels>,
        placed_by_platform: bool,
    ) -> Option<u32> {
        if let Some(&band) = self.by_key.get(&key) {
            let popup = self.popups[band as usize - 1].as_mut()?;
            popup.room = room;
            popup.parent = parent.or(popup.parent);
            popup.placed_by_platform = placed_by_platform;
            popup.anchored = None;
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
            placed_by_platform,
            anchored: None,
            shift: Point::default(),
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
    popups.deferred_in.clear();
    popups.entered.clear();
    if popups.by_key.is_empty() {
        return;
    }
    // Where the platform placed the popups it places since last frame.
    if let Some(host) = window.platform_window.popup_host()
        && host.places_popups()
    {
        for popup in window.fast_popups.popups.iter_mut().flatten() {
            if let Some((laid_out, placed)) = host.take_popup_placement(popup.id) {
                popup.shift = placed.origin - laid_out.origin;
            }
        }
    }
    let popups = &mut window.fast_popups;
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

/// What [`begin_prepaint`] or [`begin_paint`] changed.
enum Entered {
    Nothing,
    Prepaint {
        band: u32,
        previous: u32,
        deferred: usize,
    },
    Paint {
        previous: u32,
    },
}

/// The room the platform gives popups this frame, asked once a frame, and
/// whether it places them itself.
fn room(window: &mut Window) -> (Option<Bounds<Pixels>>, bool) {
    if let Some(room) = window.fast_popups.room {
        return room;
    }
    let room = match window.platform_window.popup_host() {
        Some(host) if host.places_popups() => (Some(UNCONSTRAINED), true),
        Some(host) => (host.popup_room(), false),
        None => (None, false),
    };
    window.fast_popups.room = Some(room);
    room
}

/// The deferred draw `deferred_draw_ix` starts prepainting, under its own
/// element id path. An opted-in layer gets a popup of its own, opened from
/// the popup it was deferred in, if any; any other layer deferred inside a
/// popup stays in it. Either way, until [`finish_deferred`], what it
/// prepaints goes in the popup's band, with the room as its content mask:
/// replaced, not intersected, since the window's own mask would clip it.
pub(crate) fn begin_prepaint(window: &mut Window, deferred_draw_ix: usize) {
    let parent = window
        .fast_popups
        .deferred_in
        .iter()
        .rev()
        .find(|(range, _)| range.contains(&deferred_draw_ix))
        .map(|(_, band)| *band);
    let enabled = window.next_frame.deferred_draws[deferred_draw_ix]
        .fast_beyond_window
        .enabled;
    let own = match enabled.then(|| room(window)) {
        Some((Some(room), placed_by_platform)) => {
            let key = key(window);
            let band = window
                .fast_popups
                .band(key, parent, room, placed_by_platform);
            band.map(|band| Scope { band, room })
        }
        _ => None,
    };
    let scope = own.or_else(|| {
        let band = parent?;
        let room = window.fast_popups.popup(band)?.room;
        Some(Scope { band, room })
    });
    window.next_frame.deferred_draws[deferred_draw_ix]
        .fast_beyond_window
        .scope = scope;
    let entered = match scope {
        Some(scope) => {
            let previous = bands::switch_prepaint_to(window, scope.band);
            window
                .content_mask_stack
                .push(ContentMask { bounds: scope.room });
            Entered::Prepaint {
                band: scope.band,
                previous,
                deferred: window.next_frame.deferred_draws.len(),
            }
        }
        None => Entered::Nothing,
    };
    window.fast_popups.entered.push(entered);
}

/// A deferred draw starts painting: into the band it was prepainted in, with
/// the same content mask, until [`finish_deferred`].
pub(crate) fn begin_paint(window: &mut Window, beyond: DeferredBeyond) {
    let entered = match beyond.scope {
        Some(scope) => {
            let previous = bands::current(window);
            bands::switch_to(window, scope.band);
            window
                .content_mask_stack
                .push(ContentMask { bounds: scope.room });
            Entered::Paint { previous }
        }
        None => Entered::Nothing,
    };
    window.fast_popups.entered.push(entered);
}

/// A deferred draw is prepainted or painted: what its begin changed is put
/// back, and the deferred draws its content deferred are noted as deferred
/// inside its popup.
pub(crate) fn finish_deferred(window: &mut Window) {
    match window.fast_popups.entered.pop() {
        None | Some(Entered::Nothing) => {}
        Some(Entered::Prepaint {
            band,
            previous,
            deferred,
        }) => {
            window.content_mask_stack.pop();
            bands::switch_prepaint_to(window, previous);
            note_deferred(window, deferred, band);
        }
        Some(Entered::Paint { previous }) => {
            window.content_mask_stack.pop();
            bands::switch_to(window, previous);
        }
    }
}

fn key(window: &mut Window) -> PopupKey {
    let path = window.with_global_id("beyond-window".into(), |id, _| id.clone());
    let ordinal = window.fast_popups.ordinals.entry(path.clone()).or_default();
    let key = (path, *ordinal);
    *ordinal += 1;
    key
}

/// The deferred draws from `start` on were deferred inside popup `band`.
pub(crate) fn note_deferred(window: &mut Window, start: usize, band: u32) {
    let deferred = start..window.next_frame.deferred_draws.len();
    if !deferred.is_empty() {
        window.fast_popups.deferred_in.push((deferred, band));
    }
}

impl Window {
    /// Has the test platform's window show popups beyond itself, in `room`
    /// (window coordinates), or, with `None`, not at all.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_popup_room(&mut self, room: Option<Bounds<Pixels>>) {
        test_host::set_room(self, room);
    }
}
