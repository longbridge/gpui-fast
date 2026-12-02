//! The renderer's idle work runs from a timer when the window is at rest
//! (`fast::idle_gpu`): not while frames are
//! drawn, a finger is down or a frame is due, a slice at a time, and nothing
//! is left running once the work says it has no more.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use crate::fast::idle_gpu::{CALM_AFTER, SLICE_GAP};
use crate::{
    AnyWindowHandle, App, AppContext as _, Context, IntoElement, ParentElement as _, PlatformInput,
    Render, Styled as _, TestAppContext, TouchPhase, Window, div, point, px, rgb,
};

/// The registry is the process's: one test at a time registers work.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Work that has `slices` slices to do, counting the ones run on its owner's
/// thread (windows of other tests, on their threads, run it too: they are not
/// counted).
struct Work {
    owner: ThreadId,
    left: AtomicUsize,
    runs: AtomicUsize,
}

impl crate::IdleGpuWork for Work {
    fn run(&self, _budget: Duration) -> bool {
        if std::thread::current().id() != self.owner {
            return true;
        }
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.left.fetch_sub(1, Ordering::SeqCst) > 1
    }
}

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0xffffff))
            .child(div().w(px(10.)).h(px(10.)))
    }
}

fn with_window<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    cx.update_window(window, |_, window, cx| f(window, cx))
        .unwrap()
}

fn draw(cx: &mut TestAppContext, window: AnyWindowHandle) {
    with_window(cx, window, |window, cx| window.draw(cx).clear(cx));
}

fn wait(cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

fn touch(phase: TouchPhase) -> PlatformInput {
    PlatformInput::Touch(crate::TouchEvent {
        id: crate::TouchId(1),
        phase,
        position: point(px(5.), px(5.)),
        predicted_position: None,
        force: None,
    })
}

#[crate::test]
fn idle_work_runs_in_slices_when_the_window_is_at_rest(cx: &mut TestAppContext) {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let window: AnyWindowHandle = cx.add_window(|_, _| Blank).into();
    let work = Arc::new(Work {
        owner: std::thread::current().id(),
        left: AtomicUsize::new(4),
        runs: AtomicUsize::new(0),
    });
    let handle: Arc<dyn crate::IdleGpuWork> = work.clone();
    crate::set_idle_gpu_work(Some(handle.clone()));
    let runs = || work.runs.load(Ordering::SeqCst);
    let slices =
        |cx: &mut TestAppContext| with_window(cx, window, |window, _| window.fast_idle_gpu.slices);
    let has_task = |cx: &mut TestAppContext| {
        with_window(cx, window, |window, _| window.fast_idle_gpu_has_task())
    };

    // A frame with work registered starts the timer; nothing runs before the
    // window has been calm for `CALM_AFTER`.
    draw(cx, window);
    assert!(has_task(cx));
    wait(cx, CALM_AFTER.as_millis() as u64 - 40);
    assert_eq!(runs(), 0, "not before the window has been calm");
    // A frame drawn meanwhile starts the wait again.
    draw(cx, window);
    wait(cx, CALM_AFTER.as_millis() as u64 - 40);
    assert_eq!(runs(), 0, "a frame drawn restarts the wait");

    // A finger on the screen holds it off however long it stays.
    with_window(cx, window, |window, cx| {
        window.dispatch_event(touch(TouchPhase::Started), cx)
    });
    wait(cx, 600);
    assert_eq!(runs(), 0, "not under a finger");
    // Down, then up again: the lift is an input that may have drawn a frame
    // (`run_until_parked` draws a window that is dirty), so the calm starts
    // from there.
    with_window(cx, window, |window, cx| {
        window.dispatch_event(touch(TouchPhase::Ended), cx)
    });
    wait(cx, 600);
    assert!(
        runs() >= 1,
        "it runs once the touch is over and the window is calm"
    );

    // One slice every `SLICE_GAP` until the work has no more.
    wait(cx, SLICE_GAP.as_millis() as u64 * 8);
    assert_eq!(runs(), 4, "every step of the work ran once");
    assert_eq!(slices(cx), 4);
    assert!(!has_task(cx), "the timer is gone when the work is done");
    wait(cx, 5_000);
    assert_eq!(runs(), 4, "nothing runs at rest afterwards");
    assert!(!has_task(cx));

    // Frames drawn with nothing registered cost a flag and start nothing.
    crate::clear_idle_gpu_work(&handle);
    draw(cx, window);
    assert!(!has_task(cx));
    wait(cx, 1_000);
    assert_eq!(runs(), 4);
}

#[crate::test]
fn idle_work_that_is_taken_away_ends_the_timer(cx: &mut TestAppContext) {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let window: AnyWindowHandle = cx.add_window(|_, _| Blank).into();
    let work = Arc::new(Work {
        owner: std::thread::current().id(),
        left: AtomicUsize::new(100),
        runs: AtomicUsize::new(0),
    });
    let handle: Arc<dyn crate::IdleGpuWork> = work.clone();
    crate::set_idle_gpu_work(Some(handle.clone()));
    draw(cx, window);
    wait(cx, 400);
    assert!(work.runs.load(Ordering::SeqCst) >= 2);
    // A renderer that is dropped takes its work away; another's is not taken.
    let other: Arc<dyn crate::IdleGpuWork> = Arc::new(Work {
        owner: std::thread::current().id(),
        left: AtomicUsize::new(1),
        runs: AtomicUsize::new(0),
    });
    crate::clear_idle_gpu_work(&other);
    wait(cx, 200);
    let before = work.runs.load(Ordering::SeqCst);
    wait(cx, 200);
    assert!(
        work.runs.load(Ordering::SeqCst) > before,
        "work that was not cleared goes on"
    );
    crate::clear_idle_gpu_work(&handle);
    wait(cx, 400);
    let after = work.runs.load(Ordering::SeqCst);
    wait(cx, 1_000);
    assert_eq!(
        work.runs.load(Ordering::SeqCst),
        after,
        "cleared work stops"
    );
    assert!(!with_window(cx, window, |window, _| window.fast_idle_gpu_has_task()));
}
