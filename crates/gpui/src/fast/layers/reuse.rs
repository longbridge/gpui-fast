//! Carrying a layer's non-scene records (hitboxes, listeners, dispatch
//! nodes) through frames that composite it (M5).
//!
//! On a frame that composites a layer, its content is neither prepainted nor
//! painted, but what prepainting and painting it added to the last frame
//! besides the scene is still wanted: its hitboxes, for hit testing, its
//! dispatch nodes, for focus and key and action dispatch, and its mouse
//! listeners, cursor styles and tab stops. [`carry_prepaint`] and
//! [`carry_paint`] copy them from the rendered frame where the container's
//! children would add them, as [`Window::reuse_prepaint`] and
//! [`Window::reuse_paint`] do for a reused view, but without replaying the
//! scene, which the layer's tiles stand for, and with the hitboxes moved by
//! the scroll since the content was painted and clipped to the viewport.

use std::{ops::Range, rc::Rc};

use crate::{
    App, Bounds, EntityId, GlobalElementId, Hitbox, LayoutId, PaintIndex, Pixels, Point,
    PrepaintStateIndex, Window,
    fast::{
        dependencies::RenderDependencies,
        layers::{
            Layer, WindowLayers,
            input::LayerInput,
            invalidate::{OwnerWatch, PaintedContainer},
            lists::{LayerRows, Measured},
            policy::{LayerContext, PolicyScalars},
            record::LayerRecord,
            work::WorkBudget,
        },
        retained::RetainedLayout,
    },
};

/// Rare, non-copyable state displaced during a speculative splice's
/// `policy::decide` or `input::decide`, boxed only when actually mutated.
pub(crate) struct ContainerRareUndo {
    policy_owner: Option<Option<OwnerWatch>>,
    policy_work: Option<WorkBudget>,
    policy_painted_in: Option<Option<LayerContext>>,
    record: Option<Option<LayerRecord>>,
    rows: Option<LayerRows>,
    input_owner: Option<Option<GlobalElementId>>,
}

/// Snapshot of one existing scroll container's pre-decision state, stored
/// inline in `RetainedState::splice_layer_undo` with no heap allocation on the
/// hot path.
pub(crate) struct ContainerUndo {
    pub(crate) id: GlobalElementId,
    policy: PolicyScalars,
    last_composited_frame: u64,
    input_rebuild: bool,
    input_stale: Point<Pixels>,
    rows_rerendered: bool,
    rows_item_count: Option<usize>,
    rows_items_changed: bool,
    carried_rows: Range<usize>,
    rare: Option<Box<ContainerRareUndo>>,
}

/// Restores scroll-layer state after a speculative splice discards its prepaint.
/// Stored directly in the reused `RetainedState::splice_layer_undo` vector so
/// succeeding splices avoid per-container `Box<dyn FnOnce>` allocations.
pub(crate) enum UndoPrepaint {
    CreatedLayer {
        id: GlobalElementId,
        prev_next_key: u32,
    },
    Container(ContainerUndo),
    CarryDiv {
        id: GlobalElementId,
        source: Range<PrepaintStateIndex>,
        stale: Point<Pixels>,
        scrolled: Point<Pixels>,
        viewport: Bounds<Pixels>,
        handle_offset: Point<Pixels>,
    },
    CarryRows {
        id: GlobalElementId,
        rows: Range<usize>,
    },
    FollowList {
        id: GlobalElementId,
        from: PrepaintStateIndex,
        to: PrepaintStateIndex,
        followed: Option<u64>,
    },
    RowsVisible {
        id: GlobalElementId,
        previous: Option<(u64, Range<usize>)>,
    },
    Measured {
        id: GlobalElementId,
        previous: Option<Box<Measured>>,
    },
    ScrollContainer {
        id: GlobalElementId,
        previous: Option<Box<PaintedContainer>>,
    },
}

impl UndoPrepaint {
    pub(crate) fn restore(
        self,
        layers: &mut WindowLayers,
        row_prepaints: &[(usize, Range<PrepaintStateIndex>)],
    ) {
        match self {
            UndoPrepaint::CreatedLayer { id, prev_next_key } => {
                layers.layers.remove(&id);
                layers.next_key = prev_next_key;
            }
            UndoPrepaint::Container(undo) => {
                let Some(layer) = layers.layers.get_mut(&undo.id) else {
                    return;
                };
                if let Some(rare) = undo.rare {
                    layer.policy.restore_rare(
                        rare.policy_owner,
                        rare.policy_work,
                        rare.policy_painted_in,
                    );
                    if let Some(record) = rare.record {
                        layer.record = record;
                    }
                    if let Some(rows) = rare.rows {
                        layer.rows = rows;
                    }
                    if let Some(input_owner) = rare.input_owner {
                        layer.input.owner = input_owner;
                    }
                }
                layer.policy.restore_scalars(undo.policy);
                layer.last_composited_frame = undo.last_composited_frame;
                layer.input.rebuild = undo.input_rebuild;
                layer.input.stale = undo.input_stale;
                layer.rows.restore_scalars(
                    undo.rows_rerendered,
                    undo.rows_item_count,
                    undo.rows_items_changed,
                );
                if !undo.carried_rows.is_empty() {
                    layer
                        .rows
                        .restore_carried_prepaints(&row_prepaints[undo.carried_rows]);
                }
            }
            UndoPrepaint::CarryDiv {
                id,
                source,
                stale,
                scrolled,
                viewport,
                handle_offset,
            } => {
                if let Some(layer) = layers.layers.get_mut(&id) {
                    if let Some(record) = &mut layer.record {
                        record.prepaint_range = source;
                    }
                    layer.input.stale = stale;
                    layer.input.scrolled = scrolled;
                    layer.input.viewport = viewport;
                    layer.input.handle_offset.set(handle_offset);
                }
            }
            UndoPrepaint::CarryRows { id, rows } => {
                if let Some(layer) = layers.layers.get_mut(&id) {
                    layer.rows.restore_carried_prepaints(&row_prepaints[rows]);
                }
            }
            UndoPrepaint::FollowList {
                id,
                from,
                to,
                followed,
            } => {
                if let Some(layer) = layers.layers.get_mut(&id) {
                    shift_list_prepaint(layer, &from, &to, followed);
                }
            }
            UndoPrepaint::RowsVisible { id, previous } => {
                if let Some(layer) = layers.layers.get_mut(&id) {
                    layer.rows.restore_visible(previous);
                }
            }
            UndoPrepaint::Measured { id, previous } => {
                if let Some(layer) = layers.layers.get_mut(&id) {
                    layer.rows.restore_measured(previous.map(|m| *m));
                }
            }
            UndoPrepaint::ScrollContainer { id, previous } => {
                layers.scrolls.restore_container(id, previous.map(|p| *p));
            }
        }
    }
}

/// Snapshots an existing layer's lightweight scalar state before a scroll
/// container runs `policy::decide` and `input::decide` during a retryable
/// splice. No-op when not in a retryable splice or when `id` has no layer yet.
#[inline(always)]
pub(crate) fn begin_container_undo(window: &mut Window, id: &GlobalElementId) {
    if !window.retained_state.retryable_splice || window.fast_layers.layers.is_empty() {
        return;
    }
    push_container_undo(window, id);
}

#[inline(never)]
fn push_container_undo(window: &mut Window, id: &GlobalElementId) {
    let Some(layer) = window.fast_layers.layers.get(id) else {
        return;
    };
    let (rows_item_count, rows_items_changed) = layer.rows.item_count_state();
    window
        .retained_state
        .splice_layer_undo
        .push(UndoPrepaint::Container(ContainerUndo {
            id: id.clone(),
            policy: layer.policy.snapshot_scalars(),
            last_composited_frame: layer.last_composited_frame,
            input_rebuild: layer.input.rebuild,
            input_stale: layer.input.stale,
            rows_rerendered: layer.rows.rerendered,
            rows_item_count,
            rows_items_changed,
            carried_rows: 0..0,
            rare: None,
        }));
}

fn rare_container_undo<'a>(
    window: &'a mut Window,
    id: &GlobalElementId,
) -> Option<&'a mut ContainerRareUndo> {
    let Some(UndoPrepaint::Container(entry)) = window.retained_state.splice_layer_undo.last_mut()
    else {
        return None;
    };
    if entry.id != *id {
        return None;
    }
    Some(entry.rare.get_or_insert_with(|| {
        Box::new(ContainerRareUndo {
            policy_owner: None,
            policy_work: None,
            policy_painted_in: None,
            record: None,
            rows: None,
            input_owner: None,
        })
    }))
}

#[cold]
#[inline(never)]
pub(crate) fn record_rare_policy_owner(
    window: &mut Window,
    id: &GlobalElementId,
    policy_owner: Option<OwnerWatch>,
) {
    if let Some(rare) = rare_container_undo(window, id) {
        rare.policy_owner = Some(policy_owner);
    }
}

#[cold]
#[inline(never)]
pub(crate) fn record_rare_policy_work(
    window: &mut Window,
    id: &GlobalElementId,
    policy_work: WorkBudget,
) {
    if let Some(rare) = rare_container_undo(window, id) {
        rare.policy_work.get_or_insert(policy_work);
    }
}

#[cold]
#[inline(never)]
pub(crate) fn record_rare_policy_painted_in(
    window: &mut Window,
    id: &GlobalElementId,
    policy_painted_in: Option<LayerContext>,
) {
    if let Some(rare) = rare_container_undo(window, id) {
        rare.policy_painted_in = Some(policy_painted_in);
    }
}

#[cold]
#[inline(never)]
pub(crate) fn record_rare_policy_drop(
    window: &mut Window,
    id: &GlobalElementId,
    record: Option<LayerRecord>,
    policy_painted_in: Option<LayerContext>,
) {
    if let Some(rare) = rare_container_undo(window, id) {
        rare.record = Some(record);
        rare.policy_painted_in = Some(policy_painted_in);
    }
}

#[cold]
#[inline(never)]
pub(crate) fn record_rare_policy_demote(
    window: &mut Window,
    id: &GlobalElementId,
    record: Option<LayerRecord>,
    rows: LayerRows,
    policy_work: WorkBudget,
    policy_painted_in: Option<LayerContext>,
) {
    if let Some(rare) = rare_container_undo(window, id) {
        rare.record = Some(record);
        rare.rows = Some(rows);
        rare.policy_work.get_or_insert(policy_work);
        rare.policy_painted_in = Some(policy_painted_in);
    }
}

#[cold]
#[inline(never)]
pub(crate) fn record_rare_input_owner_undo(
    window: &mut Window,
    id: &GlobalElementId,
    input_owner: Option<GlobalElementId>,
) {
    if let Some(rare) = rare_container_undo(window, id) {
        rare.input_owner = Some(input_owner);
    }
}

/// Attaches a carried-rows range in `RetainedState::splice_row_prepaints` to
/// the container's existing `UndoPrepaint::Container` entry when possible,
/// avoiding a second entry and `GlobalElementId` clone on the common path.
#[inline]
pub(crate) fn record_carried_rows_undo(
    window: &mut Window,
    id: &GlobalElementId,
    rows: Range<usize>,
) {
    if let Some(UndoPrepaint::Container(entry)) = window.retained_state.splice_layer_undo.last_mut()
        && entry.id == *id
        && entry.carried_rows.is_empty()
    {
        entry.carried_rows = rows;
        return;
    }
    window
        .retained_state
        .splice_layer_undo
        .push(UndoPrepaint::CarryRows {
            id: id.clone(),
            rows,
        });
}

#[inline]
pub(crate) fn record_rows_visible_undo(
    window: &mut Window,
    id: &GlobalElementId,
    previous: Option<(u64, Range<usize>)>,
) {
    if !window.retained_state.retryable_splice {
        return;
    }
    window
        .retained_state
        .splice_layer_undo
        .push(UndoPrepaint::RowsVisible {
            id: id.clone(),
            previous,
        });
}

/// Carries the prepaint records of the content of the layer of the
/// container `id`, composited at `scroll_offset` in `viewport`, into the
/// frame being drawn, where prepainting the content would add them.
pub(crate) fn carry_prepaint(
    window: &mut Window,
    id: &GlobalElementId,
    viewport: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
) {
    let Some(layer) = window.fast_layers.layers.get_mut(id) else {
        return;
    };
    let Some(record) = layer.record.as_mut() else {
        return;
    };
    let delta = scroll_offset - record.scroll_offset;
    let range = record.prepaint_range.clone();
    let a11y = record.a11y.clone();
    let input = &mut layer.input;
    if window.retained_state.retryable_splice {
        window
            .retained_state
            .splice_layer_undo
            .push(UndoPrepaint::CarryDiv {
                id: id.clone(),
                source: range.clone(),
                stale: input.stale,
                scrolled: input.scrolled,
                viewport: input.viewport,
                handle_offset: input.handle_offset.get(),
            });
    }
    let moved = delta != input.stale;
    input.scrolled = delta - input.stale;
    input.stale = delta;
    input.viewport = viewport;
    input.handle_offset.set(delta);
    // The hitboxes are the layer's, lent to the carry while it runs.
    let hitboxes = std::mem::take(&mut input.hitboxes);
    let carried = carry_prepaint_records(
        window,
        &range,
        &hitboxes,
        a11y.as_deref(),
        delta,
        viewport,
        !moved,
        true,
    );
    if let Some(layer) = window.fast_layers.layers.get_mut(id) {
        layer.input.hitboxes = hitboxes;
        if let Some(record) = layer.record.as_mut() {
            record.prepaint_range = carried;
        }
    }
}

/// Carries the prepaint records the rendered frame holds over `range` into
/// the frame being drawn, where prepainting what added them would add them
/// again, returning where they lie in it: `hitboxes`, which stand for those
/// of the range, moved by `delta` and clipped to `viewport`; its tooltips if
/// `tooltips`, a tooltip showing where its element was when it was
/// requested; its element states if `element_states`, which are dropped
/// otherwise; its line layouts and dispatch nodes; and the accessibility
/// nodes `a11y` kept of it, moved by `delta`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn carry_prepaint_records(
    window: &mut Window,
    range: &Range<PrepaintStateIndex>,
    hitboxes: &[Hitbox],
    a11y: Option<&crate::fast::a11y::A11yStretch>,
    delta: Point<Pixels>,
    viewport: Bounds<Pixels>,
    tooltips: bool,
    element_states: bool,
) -> Range<PrepaintStateIndex> {
    let start = window.prepaint_index();
    let next = &mut window.next_frame;
    let rendered = &mut window.rendered_frame;
    next.hitboxes
        .extend(LayerInput::hitboxes_at(hitboxes, delta, viewport));
    // A scroll hides tooltips (spec §7, rule 5).
    let requests =
        &mut rendered.tooltip_requests[range.start.tooltips_index..range.end.tooltips_index];
    if tooltips {
        next.tooltip_requests
            .extend(requests.iter_mut().map(|request| request.take()));
    }
    if element_states {
        next.accessed_element_states.extend(
            rendered.accessed_element_states[range.start.accessed_element_states_index
                ..range.end.accessed_element_states_index]
                .iter()
                .cloned(),
        );
    }
    window
        .text_system
        .reuse_layouts(range.start.line_layout_index.clone()..range.end.line_layout_index.clone());
    let subtree = next.dispatch_tree.reuse_subtree(
        range.start.dispatch_tree_index..range.end.dispatch_tree_index,
        &mut rendered.dispatch_tree,
        window.focus,
    );
    if subtree.contains_focus() {
        next.focus = window.focus;
    }
    window.keep_splice_replay_source(range, &start);
    crate::fast::a11y::carry(window, a11y, delta);
    // Content that deferred draws is never composited (spec §6.5).
    debug_assert_eq!(
        range.start.deferred_draws_index,
        range.end.deferred_draws_index
    );
    start..window.prepaint_index()
}

/// Carries the paint records of the content of the layer of the container
/// `id` into the frame being drawn, where painting the content would add
/// them: what [`carry_prepaint`] carried the prepaint records of.
pub(crate) fn carry_paint(window: &mut Window, id: &GlobalElementId) {
    let frame = window.fast_layers.frame;
    let Some(layer) = window.fast_layers.layers.get_mut(id) else {
        return;
    };
    let Some(record) = layer.record.as_ref() else {
        return;
    };
    let range = record.paint_range.clone();
    let delta = layer.input.stale;
    let scrolled = layer.input.scrolled;
    let viewport = layer.input.viewport;
    let mut carried = carry_paint_records(window, &range, delta, scrolled, viewport, true);
    let Some(layer) = window.fast_layers.layers.get_mut(id) else {
        return;
    };
    if let Some(record) = layer.record.as_mut() {
        // The content's scene is the layer's, which is not carried.
        carried.start.scene_index = record.paint_range.start.scene_index;
        carried.end.scene_index = record.paint_range.end.scene_index;
        record.paint_range = carried;
    }
    layer.input.ranges_frame = Some(frame);
}

/// Carries the paint records the rendered frame holds over `range` into
/// the frame being drawn, where painting what added them would add them
/// again, returning where they lie in it: its window control hitboxes,
/// moved by `delta` and clipped to `viewport`, cursor styles, input
/// handlers, mouse listeners, element states if `element_states`, tab stops,
/// line layouts and, for tests, debug bounds, moved by `scrolled`: the
/// rendered frame holds them where it showed what added them, which has
/// scrolled by as much since. The scene is not carried.
#[inline]
pub(crate) fn carry_paint_records(
    window: &mut Window,
    range: &Range<PaintIndex>,
    delta: Point<Pixels>,
    scrolled: Point<Pixels>,
    viewport: Bounds<Pixels>,
    element_states: bool,
) -> Range<PaintIndex> {
    let start = window.paint_index();
    let next = &mut window.next_frame;
    let rendered = &mut window.rendered_frame;
    next.window_control_hitboxes.extend(
        rendered.window_control_hitboxes
            [range.start.fast.window_control_hitboxes..range.end.fast.window_control_hitboxes]
            .iter()
            .map(|(area, hitbox)| {
                let moved = LayerInput::hitboxes_at(std::slice::from_ref(hitbox), delta, viewport)
                    .next()
                    .expect("one hitbox");
                (*area, moved)
            }),
    );
    next.cursor_styles.extend(
        rendered.cursor_styles[range.start.cursor_styles_index..range.end.cursor_styles_index]
            .iter()
            .cloned(),
    );
    next.painted_images.extend_from_slice(
        &rendered.painted_images[range.start.painted_images_index..range.end.painted_images_index],
    );
    next.input_handlers.extend(
        rendered.input_handlers[range.start.input_handlers_index..range.end.input_handlers_index]
            .iter_mut()
            .map(|handler| handler.take()),
    );
    next.mouse_listeners.extend(
        rendered.mouse_listeners
            [range.start.mouse_listeners_index..range.end.mouse_listeners_index]
            .iter_mut()
            .map(|listener| listener.take()),
    );
    if element_states {
        next.accessed_element_states.extend(
            rendered.accessed_element_states[range.start.accessed_element_states_index
                ..range.end.accessed_element_states_index]
                .iter()
                .cloned(),
        );
    }
    next.tab_stops.replay(
        &rendered.tab_stops.insertion_history
            [range.start.tab_handle_index..range.end.tab_handle_index],
    );
    crate::fast::a11y::reuse_paint(window, range);
    // The debug records only exist in test builds, so their carry takes its
    // borrows here rather than before the call above.
    #[cfg(any(test, feature = "test-support"))]
    {
        let next = &mut window.next_frame;
        let rendered = &mut window.rendered_frame;
        for (selector, bounds) in &rendered.debug_bounds_records
            [range.start.debug_bounds_index..range.end.debug_bounds_index]
        {
            let moved = Bounds::new(bounds.origin + scrolled, bounds.size);
            next.record_debug_bounds(selector.clone(), moved);
        }
    }
    let _ = scrolled;
    window
        .text_system
        .reuse_layouts(range.start.line_layout_index.clone()..range.end.line_layout_index.clone());
    start..window.paint_index()
}

/// Follows, in the records of the virtual lists' layers whose rows lie
/// inside a retained subtree the frame being drawn copies from the last
/// one, the copy of its prepaint records: those the rendered frame held over
/// `from` land from `to` on. A frame drawing the view holding a list from
/// the last one neither prepaints nor paints the list, but carries its rows'
/// records along, so that the next frame can carry them in turn.
///
/// A `div`'s layer is painted again after such a frame instead: whether its
/// content's hovers changed is told from the last frame's hit test, which a
/// scroll since leaves behind, while a list's rows foretell theirs (see
/// [`crate::fast::layers::lists`]).
pub(crate) fn follow_prepaint(
    window: &mut Window,
    from: &Range<PrepaintStateIndex>,
    to: &PrepaintStateIndex,
) {
    if window.fast_layers.layers.is_empty() {
        return;
    }
    let frame = window.fast_layers.frame;
    let inside = |range: &Range<PrepaintStateIndex>| {
        let (a, b) = (&range.start, &range.end);
        let (c, d) = (&from.start, &from.end);
        a.hitboxes_index >= c.hitboxes_index
            && b.hitboxes_index <= d.hitboxes_index
            && a.tooltips_index >= c.tooltips_index
            && b.tooltips_index <= d.tooltips_index
            && a.deferred_draws_index >= c.deferred_draws_index
            && b.deferred_draws_index <= d.deferred_draws_index
            && a.dispatch_tree_index >= c.dispatch_tree_index
            && b.dispatch_tree_index <= d.dispatch_tree_index
            && a.accessed_element_states_index >= c.accessed_element_states_index
            && b.accessed_element_states_index <= d.accessed_element_states_index
            && a.line_layout_index.lines_index >= c.line_layout_index.lines_index
            && b.line_layout_index.lines_index <= d.line_layout_index.lines_index
    };
    for (id, layer) in &mut window.fast_layers.layers {
        let current = layer
            .input
            .ranges_frame
            .is_some_and(|painted| painted + 1 == frame);
        let Some(record) = layer.record.as_ref() else {
            continue;
        };
        if !current || !layer.rows.list || !inside(&record.prepaint_range) {
            continue;
        }
        if window.retained_state.retryable_splice {
            window
                .retained_state
                .splice_layer_undo
                .push(UndoPrepaint::FollowList {
                    id: id.clone(),
                    from: to.clone(),
                    to: from.start.clone(),
                    followed: layer.input.prepaint_followed,
                });
        }
        shift_list_prepaint(layer, &from.start, to, Some(frame));
    }
}

fn shift_list_prepaint(
    layer: &mut Layer,
    from: &PrepaintStateIndex,
    to: &PrepaintStateIndex,
    followed: Option<u64>,
) {
    if let Some(record) = &mut layer.record {
        let range = &record.prepaint_range;
        record.prepaint_range = range.start.shifted(from, to)..range.end.shifted(from, to);
        layer
            .rows
            .follow_prepaint(&|range: &Range<PrepaintStateIndex>| {
                range.start.shifted(from, to)..range.end.shifted(from, to)
            });
    }
    layer.input.prepaint_followed = followed;
}

/// Follows, as [`follow_prepaint`] does, the copy of the paint records the
/// rendered frame held over `from` to `to` on. The scene index of a layer's
/// paint range is its own scene's, which is not copied.
pub(crate) fn follow_paint(window: &mut Window, from: &Range<PaintIndex>, to: &PaintIndex) {
    if window.fast_layers.layers.is_empty() {
        return;
    }
    let frame = window.fast_layers.frame;
    let inside = |range: &Range<PaintIndex>| {
        let (a, b) = (&range.start, &range.end);
        let (c, d) = (&from.start, &from.end);
        a.fast.window_control_hitboxes >= c.fast.window_control_hitboxes
            && b.fast.window_control_hitboxes <= d.fast.window_control_hitboxes
            && a.mouse_listeners_index >= c.mouse_listeners_index
            && b.mouse_listeners_index <= d.mouse_listeners_index
            && a.input_handlers_index >= c.input_handlers_index
            && b.input_handlers_index <= d.input_handlers_index
            && a.cursor_styles_index >= c.cursor_styles_index
            && b.cursor_styles_index <= d.cursor_styles_index
            && a.painted_images_index >= c.painted_images_index
            && b.painted_images_index <= d.painted_images_index
            && a.accessed_element_states_index >= c.accessed_element_states_index
            && b.accessed_element_states_index <= d.accessed_element_states_index
            && a.tab_handle_index >= c.tab_handle_index
            && b.tab_handle_index <= d.tab_handle_index
            && a.line_layout_index.lines_index >= c.line_layout_index.lines_index
            && b.line_layout_index.lines_index <= d.line_layout_index.lines_index
    };
    // A layer's scene index counts from its own scene, so it can lie before
    // the window's, where shifting it would underflow: it is shifted by none.
    let from_start = PaintIndex {
        scene_index: 0,
        ..from.start.clone()
    };
    let to = PaintIndex {
        scene_index: 0,
        ..to.clone()
    };
    let shift = |range: &Range<PaintIndex>| {
        range.start.shifted(&from_start, &to)..range.end.shifted(&from_start, &to)
    };
    for layer in window.fast_layers.layers.values_mut() {
        if layer.input.prepaint_followed != Some(frame) {
            continue;
        }
        let Some(record) = layer.record.as_mut() else {
            continue;
        };
        let mut paint_range = record.paint_range.clone();
        // Only its scene index can lie outside what was copied.
        paint_range.start.scene_index = from.start.scene_index;
        paint_range.end.scene_index = from.start.scene_index;
        if !inside(&paint_range) {
            continue;
        }
        record.paint_range = shift(&record.paint_range);
        layer.rows.follow_paint(&shift);
        layer.input.ranges_frame = Some(frame);
    }
}

/// How a view drawn inside a layer's content was laid out when the content
/// was painted, for frames that composite the layer to lay it out again
/// without rendering it.
///
/// Views inside a layer's content keep no retained record of their own (the
/// layer is their retention, see [`crate::fast::layers::paint::inside_layer`]),
/// and a frame that composites the layer neither prepaints nor paints them;
/// but the view holding the container renders it again, and lays out its
/// children, a child view among them (pattern A). Without a record to reuse,
/// the child view would render every frame; its layer keeps its layout
/// instead.
pub(crate) struct KeptLayout {
    pub(crate) layout: Rc<RetainedLayout>,
    /// Everything laying the view out and prepainting it read.
    pub(crate) dependencies: RenderDependencies,
}

/// Keeps how the view `id`, prepainted inside the content of the layer being
/// painted, was laid out, and what laying it out and prepainting it read.
pub(crate) fn keep_view_layout(
    window: &mut Window,
    id: GlobalElementId,
    layout: Rc<RetainedLayout>,
    dependencies: RenderDependencies,
) {
    if let Some(painting) = window.fast_layers.painting.as_mut() {
        painting.view_layouts.insert(
            id,
            KeptLayout {
                layout,
                dependencies,
            },
        );
    }
}

/// Lays out the view `id`, of entity `entity`, which is not dirty, as the
/// layer whose content it is drawn in kept it, if one kept it and nothing it
/// read changed since, returning its node and the layout: the frame is then
/// expected to composite the layer, and if it paints the content afresh
/// after all, the view is rendered at that layout where it is prepainted.
pub(crate) fn reuse_kept_layout(
    window: &mut Window,
    id: &GlobalElementId,
    entity: EntityId,
    cx: &mut App,
) -> Option<(LayoutId, Rc<RetainedLayout>)> {
    if window.fast_layers.layers.is_empty()
        || crate::fast::layers::paint::inside_layer(window)
        || !crate::fast::layers::active(window, cx)
        || window.retained_state.notified_entities.contains(&entity)
        || window.retained_state.dirty_subtrees.contains(id)
    {
        return None;
    }
    let kept = window.fast_layers.layers.values().find_map(|layer| {
        let record = layer.record.as_ref()?;
        record.view_layouts.get(id)
    })?;
    let layout = kept.layout.clone();
    // A layout over no keys cannot keep its root.
    if layout.keys.is_empty() {
        return None;
    }
    if layout.rem_size != window.rem_size()
        || layout.text_style != window.text_style()
        || cx.dependencies_changed(&kept.dependencies, window.inside_notified_view())
        || crate::fast::layers::invalidate::offset_read_changed(window, &kept.dependencies)
    {
        return None;
    }
    let dependencies = kept.dependencies.clone();
    if !window
        .layout_engine
        .as_mut()
        .unwrap()
        .try_keep_retained(&layout.keys)
    {
        return None;
    }
    window
        .next_frame
        .accessed_element_states
        .extend(layout.element_states.iter().cloned());
    cx.replay_dependencies(&dependencies);
    Some((layout.root, layout))
}
