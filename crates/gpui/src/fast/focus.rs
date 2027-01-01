//! Which views a move of the focus draws again.
//!
//! Upstream refreshes the window whenever the focus moves, which draws every
//! view from scratch. Only a view that asked about the focus can look
//! different, so the window notes who did and draws those again:
//!
//! - An element that tracks a focus handle asks about that handle alone, for
//!   its focus style and its listeners. Its node in the dispatch tree names
//!   the handle, so the view it is in is found from there and nothing is
//!   noted for it. See [`is_focused`].
//! - Whoever else asks whether one handle is focused is noted with that
//!   handle: the views that asked about the handle the focus left, or the one
//!   it moved to, are drawn again. See [`read_is_focused`].
//! - What depends on where the focus is in the tree, such as
//!   [`crate::FocusHandle::contains_focused`] or [`Window::context_stack`],
//!   may change with any move, and is read as a global is. See
//!   [`crate::fast::dependencies::read_focus`].

use std::cell::{Cell, RefCell};

use gpui_util::collections::FxHashMap;
use slotmap::{Key as _, SecondaryMap};
use smallvec::SmallVec;

use crate::{
    App, EntityId, FocusHandle, FocusId, Window, fast::retained::PaintStatus, window::DrawPhase,
};

/// How many views are noted before those no longer drawn are dropped.
const SWEEP_AT_LEAST: usize = 256;

/// How many views are noted for one handle. A move of the focus to or from a
/// handle that this many asked about refreshes the window: a handle shared by
/// every row of a list would otherwise be searched for each of them.
const MOST_VIEWS: usize = 8;

/// The views that asked whether a focus handle is focused as they were drawn.
#[derive(Default)]
pub(crate) struct FocusReads {
    /// The first view that asked about each handle: most are asked about by
    /// one, frame after frame. A null id once [`MOST_VIEWS`] did, and no more
    /// are noted.
    first: RefCell<SecondaryMap<FocusId, EntityId>>,
    /// The other views, for the few handles that have any.
    others: RefCell<FxHashMap<FocusId, Vec<EntityId>>>,
    /// How many entries both hold, at most. A shared handle is one.
    noted: Cell<usize>,
    /// How many of them to [`sweep`] at, or 0 to sweep before the next frame.
    sweep_at: Cell<usize>,
    /// Whether the focus moved in the middle of a frame, which then holds
    /// elements drawn for either focus. The next move refreshes the window.
    moved_mid_frame: bool,
    /// The views to draw again for the moves of the focus since the last frame,
    /// or `None` when neither the focus nor the modality changed. See
    /// [`refresh_if_most_changed`].
    pub(crate) asked_anew: Option<SmallVec<[EntityId; 8]>>,
}

impl FocusReads {
    #[inline(always)]
    fn knows(&self, id: FocusId, view: EntityId) -> bool {
        let first = self.first.borrow();
        matches!(first.get(id), Some(first) if *first == view || first.is_null())
    }

    /// Notes a view that [`Self::knows`] does not know, which may be one of
    /// the others.
    fn note(&self, id: FocusId, view: EntityId) {
        let mut first = self.first.borrow_mut();
        if let Some(first) = first.get_mut(id) {
            let mut all_others = self.others.borrow_mut();
            let others = all_others.entry(id).or_default();
            if others.contains(&view) {
                return;
            }
            others.push(view);
            let views = 1 + others.len();
            if views == MOST_VIEWS {
                *first = EntityId::null();
                all_others.remove(&id);
                self.noted.set(self.noted.get() + 2 - MOST_VIEWS);
                return;
            }
            // Views no longer drawn must not add up to `MOST_VIEWS`.
            if views > MOST_VIEWS / 2 {
                self.sweep_at.set(0);
            }
        } else {
            first.insert(id, view);
        }
        self.noted.set(self.noted.get() + 1);
    }

    /// Whether `id` is asked about by [`MOST_VIEWS`], which is forgotten: the
    /// window is about to be refreshed, and those still drawn ask again.
    fn forget_if_shared(&mut self, id: FocusId) -> bool {
        let first = self.first.get_mut();
        let shared = first.get(id).is_some_and(|first| first.is_null());
        if shared {
            first.remove(id);
            self.noted.set(self.noted.get() - 1);
        }
        shared
    }
}

/// Whether `handle` is focused, for an element that tracks it.
#[inline(always)]
pub(crate) fn is_focused(handle: &FocusHandle, window: &Window) -> bool {
    window.focus == Some(handle.id)
}

/// Whether `handle` is focused, noting the view being drawn, if one is.
#[inline]
pub(crate) fn read_is_focused(handle: &FocusHandle, window: &Window) -> bool {
    if window.retained_state.view_retention
        && let Some(view) = window.rendered_entity_stack.last()
        && !window.retained_state.focus_reads.knows(handle.id, *view)
    {
        return note_and_answer(handle, window, *view);
    }
    is_focused(handle, window)
}

/// Out of line and returned from, so that [`read_is_focused`] keeps nothing
/// across a call.
#[cold]
#[inline(never)]
fn note_and_answer(handle: &FocusHandle, window: &Window, view: EntityId) -> bool {
    window.retained_state.focus_reads.note(handle.id, view);
    is_focused(handle, window)
}

/// Draws the window again after the focus moved away from `from`. While the
/// window is being drawn this only notes the move, as [`Window::refresh`] does
/// nothing then.
pub(crate) fn moved(window: &mut Window, from: Option<FocusId>, cx: &mut App) {
    cx.ambient_changed::<crate::fast::dependencies::ambient::Focus>();
    let phase = window.invalidator.inner.borrow().draw_phase;
    match phase {
        DrawPhase::None => {}
        // `Window::draw` calls this again for what the focus listeners did, and
        // `moved_when_lost` for the focus-lost listeners.
        DrawPhase::Focus => return,
        DrawPhase::Prepaint | DrawPhase::Paint => {
            window.retained_state.focus_reads.moved_mid_frame = true;
            return;
        }
    }
    let to = window.focus;
    let handles = [from, to.filter(|_| to != from)];
    let mut shared = false;
    for id in handles.into_iter().flatten() {
        shared |= window.retained_state.focus_reads.forget_if_shared(id);
    }
    if shared {
        window.refresh();
    }
    if refresh_if_untold(window) || shared {
        return;
    }
    let mut views = SmallVec::<[EntityId; 8]>::new();
    for id in handles.into_iter().flatten() {
        add_views_reading(window, id, &mut views);
    }
    // The focus also moves when the view that held it is released.
    views.retain(|view| cx.entities.is_alive(*view));
    crate::fast::dependencies::views_changed(&views, cx);
    draw_again(window, &views);
    window
        .invalidator
        .inner
        .borrow_mut()
        .dirty_views
        .extend(views);
}

/// Notes that focus-lost listeners moved the focus away from `from`, which the
/// frame was drawn for. `Window::draw` does not draw again for that, so that a
/// listener focusing something not drawn does not repeat forever.
#[cold]
#[inline(never)]
pub(crate) fn moved_when_lost(window: &mut Window, from: Option<FocusId>) {
    if window.focus != from {
        window.retained_state.focus_reads.moved_mid_frame = true;
    }
}

/// Refreshes the window when which views to draw again is not known: the last
/// frame holds elements drawn for two different focuses, a scroll layer holds
/// content that would be composited as it is, or retention is off.
pub(crate) fn refresh_if_untold(window: &mut Window) -> bool {
    let moved = std::mem::take(&mut window.retained_state.focus_reads.moved_mid_frame);
    let untold =
        moved || !window.fast_layers.layers.is_empty() || !window.retained_state.view_retention;
    if untold {
        window.refresh();
    }
    untold
}

/// Schedules a frame that draws again only the views that changed, `views` and
/// those found as it starts.
pub(crate) fn draw_again(window: &mut Window, views: &[EntityId]) {
    let reads = &mut window.retained_state.focus_reads;
    let asked_anew = reads.asked_anew.get_or_insert_default();
    asked_anew.extend_from_slice(views);
    window.invalidator.set_dirty(
        true,
        #[cfg(feature = "profiler")]
        || window.window_profiler.now(),
    );
}

/// Refreshes the window for a frame that a move of the focus or a change of
/// modality has build views again, those in `asked` and `changed`, when they
/// painted nearly all of the last frame: fitting each into it then costs more
/// than what is kept of it saves. With 50 views of 20 buttons the two are even
/// at nine in ten.
#[cold]
#[inline(never)]
pub(crate) fn refresh_if_most_changed(
    window: &mut Window,
    mut asked: SmallVec<[EntityId; 8]>,
    changed: &[EntityId],
) {
    asked.extend_from_slice(changed);
    asked.sort_unstable();
    let records = &window.rendered_frame.retained.records;
    let painted = |index: usize| {
        let record = &records[index];
        if matches!(record.paint, PaintStatus::Unpainted) {
            return 0;
        }
        record.paint_range.end.scene_index - record.paint_range.start.scene_index
    };
    let mut again = 0usize;
    // Until where each view the walk is in reaches, innermost last, and
    // whether it is built again.
    let mut open = SmallVec::<[(usize, bool); 8]>::new();
    for (index, record) in records.iter().enumerate() {
        let Some(view) = crate::fast::splice::view_entity(&record.id) else {
            continue;
        };
        while open.last().is_some_and(|(until, _)| index > *until) {
            open.pop();
        }
        // What a view paints is not painted by the view around it, whose range
        // holds it unless it is in a deferred draw.
        let around = open.last().is_some_and(|(_, again)| *again);
        let itself = asked.binary_search(&view).is_ok();
        match (around, itself) {
            (false, true) => again += painted(index),
            (true, false) => again = again.saturating_sub(painted(index)),
            _ => {}
        }
        open.push((index + record.nested, itself));
    }
    if again * 10 >= window.rendered_frame.scene.len() * 9 {
        window.refreshing = true;
    }
}

/// Adds to `views` those that asked whether `id` is focused, and those holding
/// an element that tracks it.
fn add_views_reading(window: &Window, id: FocusId, views: &mut SmallVec<[EntityId; 8]>) {
    let reads = &window.retained_state.focus_reads;
    views.extend(reads.first.borrow().get(id).copied());
    if let Some(others) = reads.others.borrow().get(&id) {
        views.extend_from_slice(others);
    }
    let tree = &window.rendered_frame.dispatch_tree;
    for node in tree.nodes.iter().filter(|node| node.focus_id == Some(id)) {
        let view = std::iter::successors(Some(node), |node| Some(tree.node(node.parent?)))
            .find_map(|node| node.view_id);
        views.extend(view);
    }
}

/// Forgets released handles, and views the last frame did not hold, once
/// enough are noted. A view drawn later asks again.
#[inline(always)]
pub(crate) fn sweep(window: &mut Window, cx: &App) {
    let reads = &window.retained_state.focus_reads;
    if reads.noted.get() > reads.sweep_at.get() {
        sweep_noted(window, cx);
    }
}

#[cold]
#[inline(never)]
fn sweep_noted(window: &mut Window, cx: &App) {
    let reads = &mut window.retained_state.focus_reads;
    let (first, others) = (reads.first.get_mut(), reads.others.get_mut());
    let handles = cx.focus_handles.read();
    let drawn = &window.rendered_frame.dispatch_tree.view_node_ids;
    others.retain(|id, views| {
        views.retain(|view| drawn.contains_key(view));
        handles.handles.contains_key(*id)
    });
    first.retain(|id, first| {
        if !handles.handles.contains_key(id) {
            return false;
        }
        if !first.is_null() && !drawn.contains_key(first) {
            let Some(view) = others.get_mut(&id).and_then(Vec::pop) else {
                return false;
            };
            *first = view;
        }
        true
    });
    others.retain(|_, views| !views.is_empty());
    let noted = first.len() + others.values().map(Vec::len).sum::<usize>();
    reads.noted.set(noted);
    reads.sweep_at.set((noted * 2).max(SWEEP_AT_LEAST));
}

/// How many views are noted, over all handles; a shared handle counts as one.
#[cfg(test)]
pub(crate) fn noted(window: &Window) -> usize {
    window.retained_state.focus_reads.noted.get()
}
