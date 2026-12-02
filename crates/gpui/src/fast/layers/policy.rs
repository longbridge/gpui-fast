//! Which scroll containers get a layer: eligibility, promotion, demotion
//! and drop (M4).
//!
//! A scroll container is looked at every frame it prepaints its children.
//! It gets a layer once it has scrolled on two frames in a row (a container
//! that never scrolls never pays for one); from then on the layer is
//! composited on frames that only scrolled it and painted again on the
//! others. A layer is demoted — dropped, the container kept on today's path
//! until its content has been stable for a while — when its content keeps
//! changing, when a list row draws over the paths of a row before it (see
//! [`crate::fast::layers::overlay`]), or when its visible tiles alone
//! exceed the budget. Content holding what a layer cannot composite otherwise
//! (spec §6.5) keeps the container on today's path only while it does: the
//! layer is dropped and painted again a few frames later, to see whether it
//! still does, and twice as long after each time it does. Layers are dropped
//! when the window is resized or rescaled, and when they have not been
//! composited for long.

use crate::fast::layers::invalidate::OwnerWatch;
use crate::fast::layers::record::LayerRecord;
use crate::fast::layers::work::WorkBudget;
use crate::fast::layers::{Layer, WindowLayers, input, invalidate, lists, scene::LayerKey};
use crate::{
    App, Bounds, ContentMask, EntityId, FocusId, GlobalElementId, Pixels, Point, Size, TextStyle,
    Window,
};

/// What a scroll container does with its content this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Today's path: the content is prepainted and painted into the frame.
    Bypass,
    /// The content is painted into the container's layer, whose tiles are
    /// composited.
    Repaint,
    /// The content is left as the layer holds it; its tiles are composited
    /// at the new offset.
    Composite,
}

impl Decision {
    /// The decision's name in the layers log.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Decision::Bypass => "bypass",
            Decision::Repaint => "repaint",
            Decision::Composite => "composite",
        }
    }
}

/// How many frames in a row a container must scroll on to get a layer.
const PROMOTE_AFTER_SCROLLED_FRAMES: u8 = 2;
/// A layer whose content changed on at least this many of the last 16
/// frames is demoted. Include the halfway boundary at 120 Hz.
const DEMOTE_AFTER_CHANGED_FRAMES: u32 = 8;
/// A list's layer whose content changed on at least this many of the last 16
/// frames is demoted. A list changing on every other frame, as a feed of 60
/// updates a second does at 120 Hz, composites the frames between and keeps
/// its layer; one changing on every frame, as a list following its tail or
/// moving its selection does, composites none, and painting its rows afresh
/// costs more than drawing them without the layer (see
/// [`crate::fast::layers::work::REPAINT_COST`]).
const LIST_DEMOTE_AFTER_CHANGED_FRAMES: u32 = 14;
/// A list's layer painted afresh for a change of its content on this many
/// scrolled frames in a row is demoted, whatever the changes came out as. A
/// reason that lasts (the view holding the list reads its offset as it
/// renders, rows that change on every frame) makes every scrolled frame a
/// repaint, which with the layer costs more than the list drawn without it:
/// the rows are recorded and hashed on top of being painted, and in tile mode
/// the strips are rasterized again. The count of
/// [`LIST_DEMOTE_AFTER_CHANGED_FRAMES`] does not see it: it leaves out a
/// repaint that came out as the layer held its rows
/// ([`note_unchanged_repaint`]), which is what this one is. A frame that
/// composites ends the run, a change now and then (a page of items arriving)
/// does not reach it. The demotion is the ordinary one: the container stays
/// off its layer for [`REPROMOTE_AFTER_STABLE_FRAMES`] frames, doubling each
/// time up to [`MAX_COOLDOWN_DOUBLINGS`], and the wait starts again by the
/// frame whenever the content still changes as it is scrolled without the
/// layer (`invalidate::changed_without_layer`), so a layer is tried again only
/// once the reason has been gone for a while.
const LIST_DEMOTE_AFTER_REPAINT_STREAK: u8 = 3;
/// From this many frames in a row of such repaints a list's rows are replayed
/// into the frame instead of composited from tile strips: the strips of a
/// layer repainted every frame are rasterized again every frame, which
/// costs the GPU and the main thread's submit what the replay does not (see
/// `LayerPolicy::tiles_held_back`).
const LIST_NO_TILES_AFTER_REPAINT_STREAK: u8 = 2;
/// How many frames a demoted container's content must be stable for before
/// it may get a layer again.
const REPROMOTE_AFTER_STABLE_FRAMES: u64 = 60;
/// Repeatedly unprofitable caches wait longer, up to this many doublings.
const MAX_COOLDOWN_DOUBLINGS: u8 = 5;
/// How many frames a container whose content held what a layer cannot
/// composite waits before its content is painted into a layer again. Only
/// painting it tells whether it still holds it, and a repaint that finds it
/// does is paid for nothing: the wait doubles each time, up to
/// [`MAX_COOLDOWN_DOUBLINGS`] times, until the layer is composited.
const RETRY_AFTER_INELIGIBLE_FRAMES: u64 = 8;
/// A layer not composited for this many frames is dropped.
const DROP_AFTER_FRAMES: u64 = 120;
/// The tile textures a window's layers may use, in bytes.
const TILE_BUDGET_BYTES: u64 = 64 << 20;
/// The side of a tile, in device pixels (spec §3).
const TILE_SIZE: u64 = 512;
/// Layer keys stay below this, as tile texture ids require.
const LAYER_KEY_LIMIT: u32 = 0x0100_0000;

/// A scroll container's standing with its layer.
#[derive(Default)]
pub(crate) struct LayerPolicy {
    /// How many frames in a row, up to the last one looked at, the container
    /// scrolled on.
    pub(crate) scrolled_streak: u8,
    /// How many scrolled frames in a row, up to the last one looked at, a
    /// list's layer was painted afresh for a change of its content (see
    /// [`LIST_DEMOTE_AFTER_REPAINT_STREAK`]).
    repaint_streak: u8,
    /// Whether the content changed, one bit per frame, the last frame looked
    /// at in the lowest bit.
    pub(crate) change_history: u16,
    /// The last frame the content was seen to change on, while demoted.
    pub(crate) stable_since: u64,
    /// While demoted, the first frame the container may get a layer again.
    pub(crate) demoted_until: Option<u64>,
    /// After its content held what a layer cannot composite, the first frame
    /// the container may get a layer again.
    retry_at: Option<u64>,
    /// How many times in a row its content, painted into a layer, held what
    /// a layer cannot composite.
    retry_doublings: u8,
    /// The focus the window had when its content last handled text input:
    /// once the focus has moved, the input no longer keeps it off its layer.
    retry_focus: Option<FocusId>,
    /// The last frame the container scrolled on.
    last_scrolled_frame: Option<u64>,
    /// The last frame the container was looked at.
    last_seen_frame: u64,
    /// The offset the container had then.
    last_offset: Option<Point<Pixels>>,
    /// Where the content in the layer was painted and what it inherited.
    painted_in: Option<LayerContext>,
    /// What was decided the last time the container was looked at.
    last_decision: Option<Decision>,
    /// Counts the notifications of the view holding the container.
    owner: Option<OwnerWatch>,
    /// How often that view had been notified when the container was last
    /// looked at.
    owner_notifies_at: u64,
    /// Whether the content, as last painted into the layer, prepainted an
    /// anchored element.
    content_anchored: bool,
    /// How many surfaces the window had placed when the container was last
    /// looked at, before its content was prepainted. See
    /// [`note_surfaces_placed`].
    surfaces_placed: u64,
    /// Whether the content, last prepainted without a layer, placed a
    /// native or external GPU surface. A layer is not tried while it does:
    /// the frame trying it prepaints the content under the layer's wider
    /// mask, which a web view takes for its clip and would show outside the
    /// container for that frame. See [`note_surfaces_without_layer`].
    surfaces_without_layer: bool,
    /// Recent rebuilding work, relative to drawing the visible content.
    work: WorkBudget,
    /// Backoff survives dropping the record and its cached rows.
    cooldown_doublings: u8,
    cooldown_frames: u64,
    last_content_change: u64,
}

impl LayerPolicy {
    /// Whether the list's layer, painted afresh for a change of its content
    /// on frame after frame, is to be replayed into the frame instead of
    /// composited from strips (see [`LIST_NO_TILES_AFTER_REPAINT_STREAK`]).
    pub(crate) fn tiles_held_back(&self) -> bool {
        self.repaint_streak >= LIST_NO_TILES_AFTER_REPAINT_STREAK
    }

    /// How often `owner` was notified since the container was last looked
    /// at, if it held the container then.
    pub(crate) fn owner_notifies_since(&self, owner: EntityId) -> Option<u64> {
        let watch = self.owner.as_ref().filter(|watch| watch.view() == owner)?;
        Some(watch.notifies().saturating_sub(self.owner_notifies_at))
    }
}

/// What a container's content is painted with besides what it reads: where
/// the container is and what it inherits. A layer painted in one context is
/// not composited in another.
#[derive(Clone, PartialEq)]
struct LayerContext {
    composition_surface: Option<crate::fast::composition::CompositionSurfaceId>,
    bounds: Bounds<Pixels>,
    content_size: Size<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    opacity: f32,
    rem_size: Pixels,
    scale_factor: f32,
}

/// How the context a list's rows are composited in differs from the one they
/// were painted in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextChange {
    /// It does not.
    Same,
    /// Only where the list is clipped and placed differs: the content mask
    /// and, for a `list`, the origin and height of its bounds. The rows the
    /// layer holds are painted in their own space and kept with the masks
    /// they were painted with, apart from the viewport's (see
    /// [`crate::fast::layers::lists`]), so they are still good: the frame
    /// composites them at the new place and clip, rendering only the rows
    /// that come to show.
    Moved,
    /// Anything else: the rows are painted afresh.
    Other,
}

impl LayerContext {
    /// How this context, the one the layer's rows were painted in, differs
    /// from `new`, the one they are about to be composited in.
    ///
    /// Only a virtual list's layer can take [`ContextChange::Moved`]: it
    /// replays its rows' operations moved and clipped to the viewport as the
    /// frame has it, and carries their hitboxes the same way, where a `div`'s
    /// tiles are painted for the viewport and its covered region. A
    /// `uniform_list` places the rows it renders by its bounds without
    /// recording where they lie relative to them, so only its clip may move;
    /// a `list` records each row's slot, and finds where the rows it holds lie
    /// now from where it places its first row shown, which a move of its
    /// bounds changes by whole device pixels or else repaints the rows shown
    /// (`lists::end_list`). The width, the text style, opacity, rem size and
    /// scale are what the rows were laid out and painted with, and may not
    /// differ.
    fn compare(&self, new: &LayerContext, layer: &Layer) -> ContextChange {
        if self == new {
            return ContextChange::Same;
        }
        if !layer.rows.list {
            return ContextChange::Other;
        }
        let fixed = self.composition_surface == new.composition_surface
            && self.bounds.size.width == new.bounds.size.width
            && self.content_size.width == new.content_size.width
            && self.text_style == new.text_style
            && self.opacity == new.opacity
            && self.rem_size == new.rem_size
            && self.scale_factor == new.scale_factor;
        if !fixed {
            return ContextChange::Other;
        }
        let placed_alike = self.bounds == new.bounds && self.content_size == new.content_size;
        if layer.rows.repaints_shown_rows || placed_alike {
            ContextChange::Moved
        } else {
            ContextChange::Other
        }
    }

    fn current(window: &Window, bounds: Bounds<Pixels>, content_size: Size<Pixels>) -> Self {
        LayerContext {
            composition_surface: crate::fast::composition::input_surface(window),
            bounds,
            content_size,
            content_mask: window.content_mask(),
            text_style: window.text_style(),
            opacity: window.element_opacity,
            rem_size: window.rem_size(),
            scale_factor: window.scale_factor(),
        }
    }
}

/// Decides what the scroll container `id`, prepainted at `bounds` with
/// children spanning `content_size` and scrolled by `scroll_offset`, does
/// with its children this frame, and keeps its standing up to date.
///
/// Called where the container prepaints its children, before it does.
///
/// A container is given an entry in `layers` the first frame it scrolls, to
/// count its scrolls towards promotion; it has a layer only once the entry
/// holds a record.
pub(crate) fn decide(
    window: &mut Window,
    cx: &mut App,
    id: &GlobalElementId,
    bounds: Bounds<Pixels>,
    content_size: Size<Pixels>,
    scroll_offset: Point<Pixels>,
) -> Decision {
    decide_why(window, cx, id, bounds, content_size, scroll_offset).0
}

/// [`decide`], and why: a short static reason for the decision, which a list
/// logs when `GPUI_SCROLL_LAYERS_LOG=1` (see
/// [`crate::fast::layers::decision_log`]). Nothing else uses the reason, and
/// the diagnosis of a change, the only part that costs anything, is made only
/// when logging.
pub(crate) fn decide_why(
    window: &mut Window,
    cx: &mut App,
    id: &GlobalElementId,
    bounds: Bounds<Pixels>,
    content_size: Size<Pixels>,
    scroll_offset: Point<Pixels>,
) -> (Decision, &'static str) {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(decision) = window.fast_layers.forced_decision {
        return (decision, "forced");
    }
    window.fast_layers.scrolls.take_offsets_set();
    drop_layers_on_resize(window);
    // A scroll container inside a layer is painted into it (spec §6.6).
    if let Some(why) = super::inactive_reason(window, cx) {
        return (Decision::Bypass, why);
    }
    if window.fast_layers.painting.is_some() {
        return (Decision::Bypass, "inside_layer");
    }
    let frame = window.fast_layers.frame;
    let noted = invalidate::scrolled(window, id);
    if !window.fast_layers.layers.contains_key(id) {
        if !noted {
            return (Decision::Bypass, "not_promoted:no_scroll_yet");
        }
        let key = LayerKey(window.fast_layers.next_key);
        window.fast_layers.next_key = (window.fast_layers.next_key + 1) % LAYER_KEY_LIMIT;
        window
            .fast_layers
            .layers
            .insert(id.clone(), new_layer(key, frame));
    }
    let context = LayerContext::current(window, bounds, content_size);
    let layer = &window.fast_layers.layers[id];
    let policy = &layer.policy;
    // How the context the rows were painted in differs from this frame's. A
    // list whose clip or place only moved composites its rows at the new
    // clip and place instead of painting them afresh (see
    // [`ContextChange::Moved`]).
    let context_change = match policy.painted_in.as_ref() {
        Some(painted) => painted.compare(&context, layer),
        None => ContextChange::Other,
    };
    let context_kept = context_change != ContextChange::Other;
    // A wheel moves the offset of every `div` under the pointer, and one that
    // cannot scroll that far puts it back when it is prepainted: it only
    // scrolled if its offset moved. A list clamps a wheel's scroll itself.
    let scrolled =
        noted && (invalidate::is_list(window, id) || policy.last_offset != Some(scroll_offset));

    // A scroll past everything the layer holds shows none of it: the frame
    // would render all it shows, as without a layer, and the layer's upkeep
    // on top. A scrollbar's thumb dragged fast, or a jump to an item, is
    // drawn without the layer, which is painted again on the next frame.
    let jumped = layer
        .record
        .as_ref()
        .is_some_and(|record| !shows_any(record, scroll_offset));
    // Nor is a layer promoted while a scroll leaps by its viewport's
    // extent a frame.
    let leapt = policy
        .last_offset
        .is_some_and(|last| leaps(last, scroll_offset, bounds.size));
    let streak = if !scrolled || leapt {
        0
    } else if policy
        .last_scrolled_frame
        .is_some_and(|last| last + 1 == frame)
    {
        policy.scrolled_streak.saturating_add(1)
    } else {
        1
    };
    // A list's layer replays its rows (see
    // [`crate::fast::layers::paint::replays`]): a frame that keeps them costs
    // no more than drawing the list without it, so it is not demoted for its
    // estimated work, and has no tiles to keep within budget. It is demoted
    // for content that changes on nearly every frame (see
    // [`LIST_DEMOTE_AFTER_CHANGED_FRAMES`]).
    let replayed = layer.rows.list;
    let mut demoted_until = policy.demoted_until;
    let changed_while_demoted =
        demoted_until.is_some() && invalidate::changed_without_layer(window, cx, id);
    if changed_while_demoted {
        // The cooldown runs from the demotion; a change while it runs only
        // asks the content to stay as it is a while before the layer is
        // tried again, so that one changed now and then, as a view notified
        // every few seconds, is not kept off its layer for good.
        demoted_until = demoted_until.map(|until| until.max(frame + REPROMOTE_AFTER_STABLE_FRAMES));
    }
    if demoted_until.is_some_and(|until| frame >= until) {
        demoted_until = None;
    }
    // The focus left the input that kept the content off its layer: the
    // wait to paint it into one again is over.
    let focus = window.focus;
    let unfocused = policy.retry_focus.is_some_and(|input| focus != Some(input));
    let retry_at = if unfocused { None } else { policy.retry_at };

    // Whether the content changed this frame, whether the layer is demoted
    // for it, and whether it is dropped for holding what it cannot
    // composite.
    let mut changed = false;
    let mut rerendered = false;
    let mut demote = layer.record.is_some() && !replayed && policy.work.over_budget();
    // What the decision is for, and, if the layer is dropped, what for.
    let reason: &'static str;
    let mut demote_reason: &'static str = "demoted:work_over_budget";
    let ineligible_why = std::cell::Cell::new(None);
    let mut ineligible = false;
    let mut handles_input = false;
    let mut owner_animating = false;
    let decision = match &layer.record {
        _ if demoted_until.is_some() => {
            // A content that still changes as it scrolls without the layer
            // keeps pushing the end of the wait.
            reason = if changed_while_demoted {
                "demoted:cooldown_extended"
            } else {
                "demoted:cooldown"
            };
            Decision::Bypass
        }
        _ if jumped => {
            reason = "jumped";
            Decision::Bypass
        }
        _ if invalidate::owner_animating(window, id) => {
            owner_animating = true;
            reason = "owner_animating";
            Decision::Bypass
        }
        Some(record) if !replayed && !fits(window, record) => {
            demote = true;
            demote_reason = "demoted:no_fit";
            reason = demote_reason;
            Decision::Bypass
        }
        Some(record)
            if {
                ineligible_why.set(ineligible_reason(window, id, policy, record));
                ineligible_why.get().is_some()
            } =>
        {
            ineligible = true;
            reason = ineligible_why.get().unwrap_or("ineligible");
            let paint = &record.paint_range;
            handles_input = paint.start.input_handlers_index != paint.end.input_handlers_index;
            Decision::Bypass
        }
        Some(record) if context_kept && invalidate::scroll_only(window, cx, id, record) => {
            // Only scrolled; painted again if the scroll exposes what was
            // not painted, which is not a change of the content. A list's
            // layer is extended by the rows it exposes instead.
            if layer.rows.list || covers(record, bounds, content_size, scroll_offset) {
                reason = if context_change == ContextChange::Moved {
                    "composite:context_moved"
                } else {
                    "composite:scroll_only"
                };
                Decision::Composite
            } else {
                reason = "repaint:uncovered";
                Decision::Repaint
            }
        }
        Some(record)
            if context_kept
                && layer.rows.repaints_shown_rows
                && !layer.rows.items_changed
                && invalidate::owner_rerendered_only(window, cx, id, record) =>
        {
            // Only the view holding a `list` renders again: the rows it shows
            // are rendered again, and the rows the layer holds besides as
            // they come to show (see `lists::LayerRows::rerendered`).
            rerendered = true;
            reason = "composite:owner_rerendered";
            Decision::Composite
        }
        Some(record) => {
            changed = true;
            reason = if window.fast_layers.decision_log.enabled() {
                why_changed(window, cx, id, policy, layer, &context, record)
            } else {
                "changed"
            };
            Decision::Repaint
        }
        None if streak >= PROMOTE_AFTER_SCROLLED_FRAMES
            && retry_at.is_none_or(|at| frame >= at)
            && !policy.surfaces_without_layer =>
        {
            reason = "promote";
            Decision::Repaint
        }
        None => {
            reason = if streak < PROMOTE_AFTER_SCROLLED_FRAMES {
                "not_promoted:scroll_streak"
            } else if policy.surfaces_without_layer {
                "not_promoted:native_surface"
            } else {
                "not_promoted:retry_wait"
            };
            Decision::Bypass
        }
    };
    // The run of scrolled frames a list's layer was painted afresh for a
    // change of its content, which ends with a composite.
    let repaint_streak = if layer.rows.list && changed && scrolled {
        policy.repaint_streak.saturating_add(1)
    } else if decision == Decision::Composite {
        0
    } else {
        policy.repaint_streak
    };
    if repaint_streak >= LIST_DEMOTE_AFTER_REPAINT_STREAK && !demote {
        demote = true;
        demote_reason = "demoted:repaint_streak";
    }
    let elapsed = frame.saturating_sub(policy.last_seen_frame).min(16) as u32;
    let mut history = policy
        .change_history
        .checked_shl(elapsed)
        .unwrap_or_default();
    if changed {
        history |= 1;
        let changed_frames = if replayed {
            LIST_DEMOTE_AFTER_CHANGED_FRAMES
        } else {
            DEMOTE_AFTER_CHANGED_FRAMES
        };
        if history.count_ones() >= changed_frames && !demote {
            demote_reason = "demoted:changing_often";
        }
        demote |= history.count_ones() >= changed_frames;
    }
    let decision = if demote { Decision::Bypass } else { decision };
    let reason = if demote { demote_reason } else { reason };

    // A list composited at another clip or place: the rows are as painted,
    // and what the next frame is compared with is where they show now.
    let moved = context_change == ContextChange::Moved && decision == Decision::Composite;
    let starting_cache = decision == Decision::Repaint && layer.record.is_none();
    let owner = invalidate::owner_view(window);
    let surfaces_placed = crate::fast::composition::surfaces_placed(window);
    let layer = window.fast_layers.layers.get_mut(id).unwrap();
    layer.rows.rerendered = rerendered && decision == Decision::Composite;
    let policy = &mut layer.policy;
    if policy.owner.as_ref().map(OwnerWatch::view) != owner {
        policy.owner = owner.map(OwnerWatch::new);
    }
    policy.owner_notifies_at = policy.owner.as_ref().map_or(0, OwnerWatch::notifies);
    policy.scrolled_streak = streak;
    policy.repaint_streak = repaint_streak;
    if scrolled {
        policy.last_scrolled_frame = Some(frame);
    }
    policy.last_seen_frame = frame;
    policy.surfaces_placed = surfaces_placed;
    policy.last_offset = Some(scroll_offset);
    policy.last_decision = Some(decision);
    policy.change_history = history;
    policy.demoted_until = demoted_until;
    if unfocused {
        policy.retry_at = None;
        policy.retry_doublings = 0;
        policy.retry_focus = None;
    }
    if starting_cache {
        policy.work = WorkBudget::default();
    }
    if frame.saturating_sub(policy.last_content_change)
        >= REPROMOTE_AFTER_STABLE_FRAMES << MAX_COOLDOWN_DOUBLINGS
    {
        policy.cooldown_doublings = 0;
    }
    if changed || changed_while_demoted {
        policy.last_content_change = frame;
    }
    if demote {
        layer.record = None;
        layer.rows = lists::LayerRows::default();
        policy.work = WorkBudget::default();
        policy.painted_in = None;
        policy.change_history = 0;
        policy.scrolled_streak = 0;
        policy.repaint_streak = 0;
        policy.stable_since = frame;
        policy.cooldown_frames = REPROMOTE_AFTER_STABLE_FRAMES << policy.cooldown_doublings;
        policy.cooldown_doublings = (policy.cooldown_doublings + 1).min(MAX_COOLDOWN_DOUBLINGS);
        policy.demoted_until = Some(frame + policy.cooldown_frames);
        if let Some(engine) = window.layout_engine.as_mut() {
            engine.retention.stats.layers_demoted += 1;
        }
        return (decision, reason);
    }
    if changed_while_demoted {
        policy.stable_since = frame;
    }
    if ineligible || owner_animating || jumped {
        layer.record = None;
        policy.painted_in = None;
        if ineligible {
            policy.retry_at =
                Some(frame + (RETRY_AFTER_INELIGIBLE_FRAMES << policy.retry_doublings));
            policy.retry_doublings = (policy.retry_doublings + 1).min(MAX_COOLDOWN_DOUBLINGS);
            policy.retry_focus = if handles_input { focus } else { None };
        }
        return (decision, reason);
    }
    match decision {
        Decision::Repaint => {
            policy.painted_in = Some(context);
            layer.last_composited_frame = frame;
        }
        Decision::Composite => {
            layer.last_composited_frame = frame;
            policy.retry_doublings = 0;
            policy.retry_focus = None;
            if moved {
                policy.painted_in = Some(context);
            }
        }
        Decision::Bypass => {}
    }
    (decision, reason)
}

/// Whether a scroll from `from` to `to` moved the content of a viewport of
/// `size` by at least the viewport's extent on an axis.
fn leaps(from: Point<Pixels>, to: Point<Pixels>, size: Size<Pixels>) -> bool {
    let moved = |from: Pixels, to: Pixels, extent: Pixels| {
        extent > Pixels::ZERO && (to - from).abs() >= extent
    };
    moved(from.x, to.x, size.width) || moved(from.y, to.y, size.height)
}

/// Whether any of what `record` painted shows in its viewport with the
/// content scrolled by `scroll_offset`.
fn shows_any(record: &LayerRecord, scroll_offset: Point<Pixels>) -> bool {
    let painted = Bounds {
        origin: record.painted_region.origin + scroll_offset - record.scroll_offset,
        size: record.painted_region.size,
    };
    painted.intersects(&record.viewport)
}

/// Notes that the layer of `id`, painted afresh this frame for a change of
/// its content, came out as it was: the frame does not count as one its
/// content changed on (see [`DEMOTE_AFTER_CHANGED_FRAMES`]).
pub(crate) fn note_unchanged_repaint(window: &mut Window, id: &GlobalElementId) {
    let frame = window.fast_layers.frame;
    if let Some(layer) = window.fast_layers.layers.get_mut(id)
        && layer.policy.last_seen_frame == frame
    {
        layer.policy.change_history &= !1;
    }
}

/// Notes that the content of the container `id`, prepainted into its layer
/// since the container was looked at, placed a native or external GPU
/// surface (a web view), if it did. A composited frame does not prepaint the
/// content and would leave the surface where it was, so the container is
/// kept off its layer as for an anchored element.
pub(crate) fn note_surfaces_placed(window: &mut Window, id: &GlobalElementId) {
    let placed = crate::fast::composition::surfaces_placed(window);
    let layers = &mut window.fast_layers;
    if layers
        .layers
        .get(id)
        .is_some_and(|layer| layer.policy.surfaces_placed != placed)
    {
        layers.scrolls.anchored.push(id.clone());
    }
}

/// Notes whether the content of the container `id`, prepainted without its
/// layer since the container was looked at this frame, placed a native or
/// external GPU surface. Called where such a prepaint ends; the container
/// is not promoted while its content holds one (see
/// [`LayerPolicy::surfaces_without_layer`]).
pub(crate) fn note_surfaces_without_layer(window: &mut Window, id: &GlobalElementId) {
    let placed = crate::fast::composition::surfaces_placed(window);
    let frame = window.fast_layers.frame;
    if let Some(layer) = window.fast_layers.layers.get_mut(id)
        && layer.record.is_none()
        && layer.policy.last_seen_frame == frame
        && layer.policy.last_decision == Some(Decision::Bypass)
    {
        layer.policy.surfaces_without_layer = layer.policy.surfaces_placed != placed;
    }
}

/// Records work completed for the layer in this frame. One unit is the
/// work of drawing its visible content directly; overscan and rows rebuilt
/// for hover count too. The next prepaint can fall back before doing more.
pub(crate) fn note_work(window: &mut Window, id: &GlobalElementId, work: f32) {
    let frame = window.fast_layers.frame;
    if let Some(layer) = window.fast_layers.layers.get_mut(id) {
        layer.policy.work.note(frame, work);
        if layer.policy.last_seen_frame == frame
            && layer.policy.last_decision == Some(Decision::Repaint)
            && layer.policy.last_content_change == frame
        {
            layer.policy.work.note_refresh(frame, work);
        }
    }
}

/// Whether the content `record` holds can ever be composited from a layer:
/// its overlay can be drawn over its tiles (see [`LayerRecord::has_paths`]),
/// and the tiles covering its viewport fit the budget.
/// A layer whose content does not is demoted.
fn fits(window: &Window, record: &LayerRecord) -> bool {
    let scale_factor = window.scale_factor();
    // A viewport straddles one more tile than it spans on each axis.
    let tiles = |extent: Pixels| (extent.0 * scale_factor / TILE_SIZE as f32).ceil() as u64 + 1;
    let viewport = record.viewport.size;
    let tile_bytes = TILE_SIZE * TILE_SIZE * 4;
    !record.has_paths
        && tiles(viewport.width) * tiles(viewport.height) * tile_bytes <= TILE_BUDGET_BYTES
}

/// What keeps the content `record` holds of the scroll container `id` from
/// being composited from a layer this frame (spec §5.6, §6.5), if anything:
/// it deferred draws (anchored popovers), placed an anchored element or
/// native surface, handles text input (a focused input is inside), or
/// something in it asked for an animation frame. Checked in this order.
fn ineligible_reason(
    window: &Window,
    id: &GlobalElementId,
    policy: &LayerPolicy,
    record: &LayerRecord,
) -> Option<&'static str> {
    let prepaint = &record.prepaint_range;
    let paint = &record.paint_range;
    if prepaint.start.deferred_draws_index != prepaint.end.deferred_draws_index {
        Some("ineligible:deferred_draws")
    } else if paint.start.input_handlers_index != paint.end.input_handlers_index {
        Some("ineligible:input_handler")
    } else if policy.content_anchored {
        Some("ineligible:anchored")
    } else if invalidate::animation_frame_requested(window, id) {
        Some("ineligible:animation_frame")
    } else {
        None
    }
}

/// Why a layer whose content is not as it was is painted again, for the
/// decision log: the part of what makes a frame a scroll only that failed.
/// Only called while logging.
fn why_changed(
    window: &Window,
    cx: &App,
    id: &GlobalElementId,
    policy: &LayerPolicy,
    layer: &Layer,
    context: &LayerContext,
    record: &LayerRecord,
) -> &'static str {
    let kept = policy
        .painted_in
        .as_ref()
        .is_some_and(|painted| painted.compare(context, layer) != ContextChange::Other);
    if !kept {
        return "changed:context";
    }
    match invalidate::scroll_only_why(window, cx, id, record) {
        // The owner renders again, which a list's layer takes only while it
        // still holds the same items.
        Some("owner_notified" | "owner_deps_changed") => {
            if !layer.rows.repaints_shown_rows {
                "changed:owner_rerendered_not_a_list"
            } else if layer.rows.items_changed {
                "changed:owner_rerendered_items_changed"
            } else {
                "changed:owner_rerendered"
            }
        }
        Some(why) => match why {
            "content_deps_changed" => "changed:content_deps_changed",
            "hover_changed" => "changed:hover_changed",
            "nested_container_scrolled" => "changed:nested_container_scrolled",
            "content_view_notified" => "changed:content_view_notified",
            "content_view_dirty" => "changed:content_view_dirty",
            "owner_render_read_offset" => "changed:owner_render_read_offset",
            "owner_offset_read_changed" => "changed:owner_offset_read_changed",
            "owner_not_retained" => "changed:owner_not_retained",
            _ => "changed:other",
        },
        None => "changed:unknown",
    }
}

/// Drops every layer when the window's size or scale factor changed since
/// they were painted: their tiles no longer fit it.
pub(crate) fn drop_layers_on_resize(window: &mut Window) {
    let size = (window.viewport_size(), window.scale_factor());
    let layers = &mut window.fast_layers;
    if layers.window_size != Some(size) {
        layers.layers.clear();
        layers.window_size = Some(size);
    }
}

/// Ends the frame being drawn for the layers painted in it: notes whether
/// their content placed an anchored element.
pub(crate) fn finish_frame(layers: &mut WindowLayers) {
    let frame = layers.frame;
    let anchored = &layers.scrolls.anchored;
    for (id, layer) in &mut layers.layers {
        let policy = &mut layer.policy;
        if layer.record.is_some() && policy.last_seen_frame == frame {
            // An element without an id of its own has the id of the
            // nearest one around it with one: the container's, when it is
            // directly inside it.
            let found = anchored.iter().any(|element| element.starts_with(id));
            match policy.last_decision {
                Some(Decision::Repaint) => policy.content_anchored = found,
                // A list's layer adds the rows a scroll uncovers.
                Some(Decision::Composite) => policy.content_anchored |= found,
                _ => {}
            }
        }
    }
}

/// Whether the layer is kept at the end of `frame`: it was composited
/// lately, or it is demoted and remembers until when. Keep the lightweight
/// policy briefly after cooldown too, so re-promotion does not lose backoff,
/// and while content that keeps holding what a layer cannot composite waits
/// longer than a layer not composited is kept for.
pub(crate) fn keep(layer: &Layer, frame: u64) -> bool {
    frame < layer.last_composited_frame + DROP_AFTER_FRAMES
        || (layer.policy.retry_doublings > 0
            && layer
                .policy
                .retry_at
                .is_some_and(|at| frame < at.saturating_add(DROP_AFTER_FRAMES)))
        || (layer.policy.cooldown_doublings > 0
            && frame
                < layer
                    .policy
                    .last_seen_frame
                    .saturating_add(DROP_AFTER_FRAMES))
        || layer
            .policy
            .demoted_until
            .is_some_and(|until| frame < until.saturating_add(DROP_AFTER_FRAMES))
}

/// Whether the part of the content `record` painted still covers the
/// viewport at `bounds`, scrolled by `scroll_offset`, with a margin of a
/// quarter of the overscan — a quarter of the viewport's extent — around
/// it, as far as the content reaches (spec §5.4). The margin is kept only on
/// the axes overscan was painted on, those the container scrolls on.
fn covers(
    record: &LayerRecord,
    bounds: Bounds<Pixels>,
    content_size: Size<Pixels>,
    scroll_offset: Point<Pixels>,
) -> bool {
    let translation = scroll_offset - record.scroll_offset;
    let painted = Bounds {
        origin: record.painted_region.origin + translation,
        size: record.painted_region.size,
    };
    let margin = |painted: Pixels, viewport: Pixels| {
        if painted > viewport {
            viewport / 4.
        } else {
            Pixels::ZERO
        }
    };
    let margin = Point {
        x: margin(record.painted_region.size.width, record.viewport.size.width),
        y: margin(
            record.painted_region.size.height,
            record.viewport.size.height,
        ),
    };
    let viewport = record.viewport;
    let wanted = Bounds::from_corners(viewport.origin - margin, viewport.bottom_right() + margin);
    let content = Bounds {
        origin: bounds.origin + scroll_offset,
        size: content_size,
    };
    let wanted = wanted.intersect(&content);
    if wanted.size.width <= Pixels::ZERO || wanted.size.height <= Pixels::ZERO {
        return true;
    }
    wanted.origin.x >= painted.origin.x
        && wanted.origin.y >= painted.origin.y
        && wanted.right() <= painted.right()
        && wanted.bottom() <= painted.bottom()
}

/// Keeps the container `id`, whose background could not be baked into its
/// tiles, on today's path for a while: a background that cannot be baked
/// (a translucent window, a gradient) seldom becomes one that can, and
/// painting a layer every scrolled frame that cannot be composited costs a
/// repaint for nothing.
pub(crate) fn defer_unbaked(window: &mut Window, id: &GlobalElementId) {
    let frame = window.fast_layers.frame;
    if let Some(layer) = window.fast_layers.layers.get_mut(id) {
        layer.record = None;
        layer.policy.painted_in = None;
        layer.policy.retry_at = Some(frame + REPROMOTE_AFTER_STABLE_FRAMES);
    }
}

impl Layer {
    pub(crate) fn invalidate_content(&mut self) {
        self.record = None;
        self.rows = lists::LayerRows::default();
        self.policy.painted_in = None;
    }
}

fn new_layer(key: LayerKey, frame: u64) -> Layer {
    Layer {
        key,
        generation: 0,
        record: None,
        policy: LayerPolicy {
            last_seen_frame: frame,
            ..LayerPolicy::default()
        },
        input: input::LayerInput::default(),
        rows: lists::LayerRows::default(),
        last_composited_frame: frame,
        prepainted: None,
    }
}

/// What the scroll container `id` decided in the last frame drawn, if it
/// was looked at in it.
#[cfg(test)]
pub(crate) fn last_decision(window: &Window, id: &GlobalElementId) -> Option<Decision> {
    let policy = &window.fast_layers.layers.get(id)?.policy;
    (policy.last_seen_frame + 1 == window.fast_layers.frame)
        .then_some(policy.last_decision)
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, px, size};

    /// A context of a list `height` tall whose top lies at `top`, `width`
    /// wide, clipped from `clip_top` down, at scale 2.
    fn context(clip_top: f32, top: f32, height: f32, width: f32) -> LayerContext {
        let bounds = Bounds {
            origin: point(px(0.), px(top)),
            size: size(px(width), px(height)),
        };
        LayerContext {
            composition_surface: None,
            bounds,
            content_size: bounds.size,
            content_mask: ContentMask {
                bounds: Bounds {
                    origin: point(px(0.), px(clip_top)),
                    size: size(px(width), px(760. - clip_top)),
                },
            },
            text_style: TextStyle::default(),
            opacity: 1.,
            rem_size: px(16.),
            scale_factor: 2.,
        }
    }

    /// The layer of a `list` (`lists::LayerRows::repaints_shown_rows`) or of a
    /// `uniform_list`.
    fn list_layer(uniform: bool) -> Layer {
        let mut layer = new_layer(LayerKey(0), 0);
        layer.rows.list = true;
        layer.rows.repaints_shown_rows = !uniform;
        layer
    }

    #[test]
    fn the_same_context_is_the_same() {
        let layer = list_layer(false);
        let painted = context(201.5, 0., 720., 360.);
        assert_eq!(
            painted.compare(&context(201.5, 0., 720., 360.), &layer),
            ContextChange::Same
        );
    }

    #[test]
    fn a_clip_that_moves_a_pixel_a_frame_is_moved_for_a_list() {
        // The header's collapse moves the clip's top (to a half dp too) while
        // the list stays where it is.
        for uniform in [false, true] {
            let layer = list_layer(uniform);
            let mut top = 201.5;
            for _ in 0..10 {
                let painted = context(top, 0., 720., 360.);
                top -= 1.;
                assert_eq!(
                    painted.compare(&context(top, 0., 720., 360.), &layer),
                    ContextChange::Moved,
                    "uniform: {uniform}"
                );
            }
        }
    }

    #[test]
    fn a_list_that_moves_or_resizes_is_moved_and_a_uniform_list_is_not() {
        let painted = context(0., 0., 720., 360.);
        let moved = context(0., 12., 700., 360.);
        assert_eq!(
            painted.compare(&moved, &list_layer(false)),
            ContextChange::Moved
        );
        // A uniform list places its rows by its bounds without recording
        // where they lie.
        assert_eq!(
            painted.compare(&moved, &list_layer(true)),
            ContextChange::Other
        );
    }

    #[test]
    fn what_the_rows_were_laid_out_and_painted_with_is_not_moved() {
        let layer = list_layer(false);
        let painted = context(0., 0., 720., 360.);
        // Another width lays the rows out again.
        assert_eq!(
            painted.compare(&context(0., 0., 720., 340.), &layer),
            ContextChange::Other
        );
        let mut scaled = context(0., 0., 720., 360.);
        scaled.scale_factor = 3.;
        assert_eq!(painted.compare(&scaled, &layer), ContextChange::Other);
        let mut faded = context(0., 0., 720., 360.);
        faded.opacity = 0.5;
        assert_eq!(painted.compare(&faded, &layer), ContextChange::Other);
        let mut rem = context(0., 0., 720., 360.);
        rem.rem_size = px(18.);
        assert_eq!(painted.compare(&rem, &layer), ContextChange::Other);
    }

    #[test]
    fn a_div_layer_is_painted_again_for_any_change_of_context() {
        let layer = new_layer(LayerKey(0), 0);
        let painted = context(0., 0., 720., 360.);
        assert_eq!(
            painted.compare(&context(1., 0., 720., 360.), &layer),
            ContextChange::Other
        );
    }
}
