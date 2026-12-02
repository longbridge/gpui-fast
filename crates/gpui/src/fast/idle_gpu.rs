//! GPU work that waits for the window to have time to spare.
//!
//! The renderer can have work that is not needed by the frame being drawn but
//! costs more than a frame has: on GL, where there is no pipeline cache and
//! the driver's binary cache is gone after every install, the render
//! pipelines the first frames do not use take 150-300 ms each to make. The
//! renderer ([`crate::IdleGpuWork`]) registers that work here
//! ([`set_idle_gpu_work`]); a window that has drawn nothing for
//! [`CALM_AFTER`], has no finger down (or fling) and no drag, and has no frame
//! due, runs one slice of it from a timer (a pipeline, or a few quick ones, up
//! to [`SLICE_BUDGET`]), and again [`SLICE_GAP`] later, until none remains.
//! Nothing is drawn for it, no frame is asked for, and when no work is
//! registered a draw costs one relaxed load.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scheduler::Instant;

use crate::{App, Task, Window};

/// Work the renderer has for a moment when the window is idle.
pub trait IdleGpuWork: Send + Sync + 'static {
    /// Does a slice of the work, one step or as many as take about `budget`
    /// (the first step is always done, whatever it costs). Returns whether
    /// more remains.
    fn run(&self, budget: Duration) -> bool;
}

/// How long nothing has to have been drawn before a slice runs: an animation
/// draws every vsync, a list that scrolls draws, a tap draws.
pub(crate) const CALM_AFTER: Duration = Duration::from_millis(120);

/// How long after a slice the next one is tried: what the main thread does
/// between two (a touch, a network response) waits for the slice in flight and
/// no longer.
pub(crate) const SLICE_GAP: Duration = Duration::from_millis(30);

/// How long a slice goes on making quick steps for.
pub(crate) const SLICE_BUDGET: Duration = Duration::from_millis(20);

static REGISTERED: Mutex<Option<Arc<dyn IdleGpuWork>>> = Mutex::new(None);
/// Whether any work is registered: the only thing a draw reads.
static PENDING: AtomicBool = AtomicBool::new(false);

/// Registers (or, with `None`, forgets) the renderer's idle work.
pub fn set_idle_gpu_work(work: Option<Arc<dyn IdleGpuWork>>) {
    let mut registered = REGISTERED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    PENDING.store(work.is_some(), Ordering::Release);
    *registered = work;
}

/// Forgets the idle work `work` if it is the one registered: a renderer that
/// is dropped after another registered its own does not take the other's.
pub fn clear_idle_gpu_work(work: &Arc<dyn IdleGpuWork>) {
    let mut registered = REGISTERED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if registered
        .as_ref()
        .is_some_and(|current| std::ptr::addr_eq(Arc::as_ptr(current), Arc::as_ptr(work)))
    {
        *registered = None;
        PENDING.store(false, Ordering::Release);
    }
}

fn registered() -> Option<Arc<dyn IdleGpuWork>> {
    REGISTERED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// What the window keeps for running the idle work.
#[derive(Default)]
pub(crate) struct IdleGpu {
    /// The timer that runs the slices, while work is registered.
    task: Option<Task<()>>,
    /// When the last frame was drawn.
    last_draw: Option<Instant>,
    /// Slices run, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) slices: usize,
}

impl Window {
    /// Whether the timer that runs the idle work is running (tests).
    #[cfg(test)]
    pub(crate) fn fast_idle_gpu_has_task(&self) -> bool {
        self.fast_idle_gpu.task.is_some()
    }
}

/// Called once a frame has been drawn: notes it, and starts the timer when
/// work is registered and none runs.
pub(crate) fn after_draw(window: &mut Window, cx: &mut App) {
    if !PENDING.load(Ordering::Acquire) {
        return;
    }
    window.fast_idle_gpu.last_draw = Some(cx.background_executor().now());
    if window.fast_idle_gpu.task.is_some() {
        return;
    }
    let task = window.spawn(cx, async move |cx| {
        let mut wait = CALM_AFTER;
        loop {
            cx.background_executor.timer(wait).await;
            match cx.update(|window, cx| step(window, cx)) {
                Ok(Some(next)) => wait = next,
                _ => break,
            }
        }
    });
    window.fast_idle_gpu.task = Some(task);
}

/// The timer fired: runs a slice if the window is at rest, and says how long
/// to wait before looking again, or `None` when there is nothing more.
fn step(window: &mut Window, cx: &mut App) -> Option<Duration> {
    let Some(work) = registered() else {
        window.fast_idle_gpu.task = None;
        return None;
    };
    if let Some(last) = window.fast_idle_gpu.last_draw {
        let since = cx
            .background_executor()
            .now()
            .saturating_duration_since(last);
        if since < CALM_AFTER {
            return Some(CALM_AFTER - since);
        }
    }
    // A finger on the screen or a fling in flight is about to move something,
    // and a frame already on its way draws before a slice could.
    if window.touch_active() || cx.has_active_drag() || window.invalidator.is_dirty() {
        return Some(CALM_AFTER);
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        window.fast_idle_gpu.slices += 1;
    }
    if work.run(SLICE_BUDGET) {
        Some(SLICE_GAP)
    } else {
        window.fast_idle_gpu.task = None;
        None
    }
}
