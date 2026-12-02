//! Logging what a list's scroll layer decides, and why (for
//! measuring whether a list composites on a device).
//!
//! Off unless `GPUI_SCROLL_LAYERS_LOG` is `1` (an Android application sets it
//! from a system property of its choosing at startup). Then every
//! change of what a `list` or `uniform_list` does with its rows
//! ([`Decision`](super::policy::Decision), and the short reason
//! [`policy::decide_why`](super::policy::decide_why) and
//! [`input::decide_why`](super::input::decide_why) give for it) is logged at
//! Info, at most [`MAX_LINES_PER_SECOND`] lines a second: a change that comes
//! while the limit is used up is not lost, the next line says how many were
//! left out. A decision that stays as it is logs nothing, so a list that
//! composites on every frame of a fling is one line, and a list that
//! alternates shows each alternation.
//!
//! ```text
//! scroll-layers: list frame=412 repaint (changed:owner_render_read_offset)
//! scroll-layers: list frame=431 composite (composite:scroll_only) [+3 not logged]
//! ```
//!
//! The reasons, by decision:
//!
//! - `bypass`: `inactive:<off|window_off|no_view_retention|refreshing|drag|
//!   a11y_stale|fonts_stale|inspector|a11y>` (layers may not be used this frame),
//!   `inside_layer`, `not_promoted:<no_scroll_yet|scroll_streak|native_surface|
//!   retry_wait>` (not promoted yet: it must scroll on two frames in a row,
//!   and not hold a native surface), `demoted:<cooldown|cooldown_extended|no_fit|
//!   work_over_budget|changing_often|repaint_streak>` (`repaint_streak`: a list
//!   painted afresh for a change of its content on three scrolled frames in a
//!   row, whatever the view holding it reads or changes, is dropped; the wait
//!   before it is tried again is `cooldown`, and `cooldown_extended` while the
//!   content still changes as it scrolls without the layer), `jumped`, `owner_animating` (the view
//!   holding the list asks for animation frames), `ineligible:<deferred_draws|
//!   input_handler|anchored|animation_frame>` (a list's rows animating through
//!   views of their own, up to two at once, are not `animation_frame`: they
//!   render again alone).
//! - `repaint`: `promote`, `repaint:<uncovered|input_rebuild|no_record|
//!   ranges_gap>`, `changed:<context|content_deps_changed|hover_changed|
//!   nested_container_scrolled|content_view_notified|content_view_dirty|
//!   owner_render_read_offset|owner_offset_read_changed|owner_not_retained|
//!   owner_rerendered_not_a_list|owner_rerendered_items_changed|other>`.
//! - `composite`: `composite:scroll_only`, `composite:owner_rerendered`,
//!   `composite:context_moved` (a list's clip, or the origin and height of its
//!   bounds, moved since its rows were painted, and nothing else did: the rows
//!   are composited at the new clip and place).

use collections::FxHashMap;
use scheduler::Instant;
use std::time::Duration;

use crate::{GlobalElementId, fast::layers::policy::Decision};

/// The most lines logged in a second.
const MAX_LINES_PER_SECOND: u32 = 4;

/// The level `GPUI_SCROLL_LAYERS_LOG` asks for: `0` off, `1` the changes of
/// what each list decides.
pub(crate) fn level_from_env() -> u8 {
    match std::env::var("GPUI_SCROLL_LAYERS_LOG").as_deref() {
        Ok("1") => 1,
        _ => 0,
    }
}

/// What was last logged for each list, and the rate limit.
pub(crate) struct DecisionLog {
    enabled: bool,
    /// The decision and reason each list was last seen with, logged or not.
    last: FxHashMap<GlobalElementId, (Decision, &'static str)>,
    /// When the second the limit counts in began, and the lines logged in it.
    window_start: Option<Instant>,
    used: u32,
    /// Changes left out since the last line.
    left_out: u32,
}

impl DecisionLog {
    /// On when `GPUI_SCROLL_LAYERS_LOG` is `1`.
    pub(crate) fn from_env() -> Self {
        Self {
            enabled: level_from_env() >= 1,
            last: FxHashMap::default(),
            window_start: None,
            used: 0,
            left_out: 0,
        }
    }

    /// Whether anything is logged: callers skip work that only the log needs.
    #[inline]
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    /// Notes that the list `id` decided `decision` for `reason` on `frame`,
    /// and logs it if that differs from what it last decided.
    pub(crate) fn note(
        &mut self,
        id: &GlobalElementId,
        frame: u64,
        decision: Decision,
        reason: &'static str,
    ) {
        if !self.enabled {
            return;
        }
        if self.last.get(id) == Some(&(decision, reason)) {
            return;
        }
        // A window's layers are forgotten with the lists; this only keeps the
        // map from growing when ids come and go.
        if self.last.len() > 256 {
            self.last.clear();
        }
        self.last.insert(id.clone(), (decision, reason));
        let now = Instant::now();
        let in_window = self
            .window_start
            .is_some_and(|start| now.saturating_duration_since(start) < Duration::from_secs(1));
        if !in_window {
            self.window_start = Some(now);
            self.used = 0;
        }
        if self.used >= MAX_LINES_PER_SECOND {
            self.left_out += 1;
            return;
        }
        self.used += 1;
        let name = decision.name();
        let left_out = std::mem::take(&mut self.left_out);
        if left_out > 0 {
            log::info!(
                "scroll-layers: list frame={frame} {name} ({reason}) [+{left_out} not logged]"
            );
        } else {
            log::info!("scroll-layers: list frame={frame} {name} ({reason})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ElementId, GlobalElementId};

    fn id(name: &'static str) -> GlobalElementId {
        GlobalElementId::new(&[ElementId::Name(name.into())])
    }

    fn log(enabled: bool) -> DecisionLog {
        DecisionLog {
            enabled,
            last: FxHashMap::default(),
            window_start: None,
            used: 0,
            left_out: 0,
        }
    }

    #[test]
    fn nothing_is_kept_while_off() {
        let mut log = log(false);
        log.note(&id("a"), 1, Decision::Composite, "composite:scroll_only");
        assert!(log.last.is_empty());
    }

    #[test]
    fn only_a_change_of_decision_or_reason_counts() {
        let mut log = log(true);
        let a = id("a");
        log.note(&a, 1, Decision::Repaint, "changed:context");
        assert_eq!(log.used, 1);
        // The same again: nothing.
        log.note(&a, 2, Decision::Repaint, "changed:context");
        assert_eq!(log.used, 1);
        // Another reason, or another decision, is a change.
        log.note(&a, 3, Decision::Repaint, "changed:other");
        log.note(&a, 4, Decision::Composite, "composite:scroll_only");
        assert_eq!(log.used, 3);
        // Another list has its own.
        log.note(&id("b"), 4, Decision::Composite, "composite:scroll_only");
        assert_eq!(log.used, 4);
    }

    #[test]
    fn at_most_a_few_lines_a_second_and_the_rest_are_counted() {
        let mut log = log(true);
        let a = id("a");
        for frame in 0..10u64 {
            let (decision, reason) = if frame % 2 == 0 {
                (Decision::Composite, "composite:scroll_only")
            } else {
                (Decision::Repaint, "changed:other")
            };
            log.note(&a, frame, decision, reason);
        }
        assert_eq!(log.used, MAX_LINES_PER_SECOND);
        assert_eq!(log.left_out, 10 - MAX_LINES_PER_SECOND);
    }
}
