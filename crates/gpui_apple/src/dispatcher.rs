use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use gpui::{ActivityGuard, PlatformDispatcher, Priority, RunnableMeta, RunnableVariant};
use gpui_util::ResultExt;
use mach2::{
    kern_return::KERN_SUCCESS,
    mach_time::mach_timebase_info_data_t,
    thread_policy::{
        THREAD_EXTENDED_POLICY, THREAD_EXTENDED_POLICY_COUNT, THREAD_PRECEDENCE_POLICY,
        THREAD_PRECEDENCE_POLICY_COUNT, THREAD_TIME_CONSTRAINT_POLICY,
        THREAD_TIME_CONSTRAINT_POLICY_COUNT, thread_extended_policy_data_t,
        thread_precedence_policy_data_t, thread_time_constraint_policy_data_t,
    },
};

use async_task::Runnable;
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo, NSString, NSThread};
use std::{ffi::c_void, ptr::NonNull, time::Duration};

pub struct AppleDispatcher;

impl AppleDispatcher {
    pub fn new() -> Self {
        Self
    }
}

impl PlatformDispatcher for AppleDispatcher {
    fn is_main_thread(&self) -> bool {
        NSThread::isMainThread_class()
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        let context = runnable.into_raw().as_ptr() as *mut c_void;

        let queue_priority = match priority {
            Priority::RealtimeAudio => {
                panic!("RealtimeAudio priority should use spawn_realtime, not dispatch")
            }
            Priority::High => DispatchQueueGlobalPriority::High,
            Priority::Medium => DispatchQueueGlobalPriority::Default,
            Priority::Low => DispatchQueueGlobalPriority::Low,
        };

        unsafe {
            DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(queue_priority))
                .exec_async_f(context, trampoline);
        }
    }

    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, _priority: Priority) {
        main_queue::push(runnable);
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        let context = runnable.into_raw().as_ptr() as *mut c_void;
        let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
            DispatchQueueGlobalPriority::High,
        ));
        let when = DispatchTime::NOW.time(duration.as_nanos() as i64);
        unsafe {
            DispatchQueue::exec_after_f(when, &queue, context, trampoline);
        }
    }

    fn spawn_realtime(&self, f: Box<dyn FnOnce() + Send>) {
        std::thread::spawn(move || {
            set_audio_thread_priority().log_err();
            f();
        });
    }

    fn prevent_app_nap(&self, reason: &str) -> ActivityGuard {
        AppleActivity::begin(
            reason,
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        )
    }
}

pub struct AppleActivity {
    activity: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

// The activity token returned by NSProcessInfo is thread-safe
unsafe impl Send for AppleActivity {}

impl AppleActivity {
    pub fn begin(reason: &str, options: NSActivityOptions) -> ActivityGuard {
        let activity = Self {
            activity: NSProcessInfo::processInfo()
                .beginActivityWithOptions_reason(options, &NSString::from_str(reason)),
        };
        ActivityGuard::new(move || drop(activity))
    }
}

impl Drop for AppleActivity {
    fn drop(&mut self) {
        unsafe { NSProcessInfo::processInfo().endActivity(&self.activity) };
    }
}

fn set_audio_thread_priority() -> anyhow::Result<()> {
    // https://chromium.googlesource.com/chromium/chromium/+/master/base/threading/platform_thread_mac.mm#93

    // SAFETY: always safe to call
    let thread_id = unsafe { libc::pthread_self() };

    // SAFETY: thread_id is a valid thread id
    let thread_id = unsafe { libc::pthread_mach_thread_np(thread_id) };

    // Fixed priority thread
    let mut policy = thread_extended_policy_data_t { timeshare: 0 };

    // SAFETY: thread_id is a valid thread id
    // SAFETY: thread_extended_policy_data_t is passed as THREAD_EXTENDED_POLICY
    let result = unsafe {
        mach2::thread_policy::thread_policy_set(
            thread_id,
            THREAD_EXTENDED_POLICY,
            &mut policy as *mut _ as *mut _,
            THREAD_EXTENDED_POLICY_COUNT,
        )
    };

    if result != KERN_SUCCESS {
        anyhow::bail!("failed to set thread extended policy");
    }

    // relatively high priority
    let mut precedence = thread_precedence_policy_data_t { importance: 63 };

    // SAFETY: thread_id is a valid thread id
    // SAFETY: thread_precedence_policy_data_t is passed as THREAD_PRECEDENCE_POLICY
    let result = unsafe {
        mach2::thread_policy::thread_policy_set(
            thread_id,
            THREAD_PRECEDENCE_POLICY,
            &mut precedence as *mut _ as *mut _,
            THREAD_PRECEDENCE_POLICY_COUNT,
        )
    };

    if result != KERN_SUCCESS {
        anyhow::bail!("failed to set thread precedence policy");
    }

    const GUARANTEED_AUDIO_DUTY_CYCLE: f32 = 0.75;
    const MAX_AUDIO_DUTY_CYCLE: f32 = 0.85;

    // ~128 frames @ 44.1KHz
    const TIME_QUANTUM: f32 = 2.9;

    const AUDIO_TIME_NEEDED: f32 = GUARANTEED_AUDIO_DUTY_CYCLE * TIME_QUANTUM;
    const MAX_TIME_ALLOWED: f32 = MAX_AUDIO_DUTY_CYCLE * TIME_QUANTUM;

    let mut timebase_info = mach_timebase_info_data_t { numer: 0, denom: 0 };
    // SAFETY: timebase_info is a valid pointer to a mach_timebase_info_data_t struct
    unsafe { mach2::mach_time::mach_timebase_info(&mut timebase_info) };

    let ms_to_abs_time = ((timebase_info.denom as f32) / (timebase_info.numer as f32)) * 1000000f32;

    let mut time_constraints = thread_time_constraint_policy_data_t {
        period: (TIME_QUANTUM * ms_to_abs_time) as u32,
        computation: (AUDIO_TIME_NEEDED * ms_to_abs_time) as u32,
        constraint: (MAX_TIME_ALLOWED * ms_to_abs_time) as u32,
        preemptible: 0,
    };

    // SAFETY: thread_id is a valid thread id
    // SAFETY: thread_precedence_pthread_time_constraint_policy_data_t is passed as THREAD_TIME_CONSTRAINT_POLICY
    let result = unsafe {
        mach2::thread_policy::thread_policy_set(
            thread_id,
            THREAD_TIME_CONSTRAINT_POLICY,
            &mut time_constraints as *mut _ as *mut _,
            THREAD_TIME_CONSTRAINT_POLICY_COUNT,
        )
    };

    if result != KERN_SUCCESS {
        anyhow::bail!("failed to set thread time constraint policy");
    }

    Ok(())
}

extern "C" fn trampoline(context: *mut c_void) {
    let runnable =
        unsafe { Runnable::<RunnableMeta>::from_raw(NonNull::new_unchecked(context as *mut ())) };
    run(runnable);
}

fn run(runnable: Runnable<RunnableMeta>) {
    let location = runnable.metadata().location;
    let spawned = runnable.metadata().spawned;
    gpui::profiler::update_running_task(spawned, location);
    runnable.run();
    gpui::profiler::save_task_timing();
}

/// GPUI's main-thread runnables, drained by whichever of two wakeups runs
/// first: an item on the GCD main queue, or a version 0 `CFRunLoopSource` on
/// the main run loop.
///
/// The GCD main queue alone can starve while a `CADisplayLink` keeps the main
/// thread busy. AppKit re-enters the run loop once per event or source it
/// handles, and every `CFRunLoopRunInMode` skips the main queue's port on its
/// first pass. When a display-link frame takes about a refresh interval, as it
/// does while `-[CAMetalLayer nextDrawable]` waits for a drawable, the next
/// tick is already queued each time the run loop is entered, so tasks wait
/// for seconds and run all at once when the animation ends (#4418,
/// zed-industries/zed#67699). The run loop performs signalled version 0
/// sources on every pass, so the source keeps them running; the GCD item
/// keeps them running wherever only the main queue is drained.
mod main_queue {
    use super::{Runnable, RunnableMeta, run};
    use core_foundation_sys::runloop::{
        CFRunLoopAddSource, CFRunLoopGetMain, CFRunLoopSourceContext, CFRunLoopSourceCreate,
        CFRunLoopSourceRef, CFRunLoopSourceSignal, CFRunLoopWakeUp, kCFRunLoopCommonModes,
    };
    use dispatch2::DispatchQueue;
    use std::{
        cell::Cell,
        collections::VecDeque,
        ffi::c_void,
        ptr,
        sync::{Mutex, OnceLock, PoisonError},
    };

    static QUEUE: Mutex<VecDeque<Runnable<RunnableMeta>>> = Mutex::new(VecDeque::new());
    static SOURCE: OnceLock<SourceRef> = OnceLock::new();

    struct SourceRef(CFRunLoopSourceRef);
    // SAFETY: a run loop source is never released, and signalling it and waking
    // its run loop are thread-safe.
    unsafe impl Send for SourceRef {}
    unsafe impl Sync for SourceRef {}

    thread_local! {
        static DRAINING: Cell<bool> = const { Cell::new(false) };
        static SKIPPED: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn push(runnable: Runnable<RunnableMeta>) {
        let was_empty = {
            let mut queue = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
            queue.push_back(runnable);
            queue.len() == 1
        };
        if was_empty {
            wake();
        }
    }

    fn wake() {
        let source = SOURCE.get_or_init(|| {
            let mut context = CFRunLoopSourceContext {
                version: 0,
                info: ptr::null_mut(),
                retain: None,
                release: None,
                copyDescription: None,
                equal: None,
                hash: None,
                schedule: None,
                cancel: None,
                perform: perform_source,
            };
            // SAFETY: the context is copied by `CFRunLoopSourceCreate`, and the
            // source lives for the rest of the process on the main run loop.
            unsafe {
                let source = CFRunLoopSourceCreate(ptr::null(), 0, &mut context);
                CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
                SourceRef(source)
            }
        });
        // SAFETY: `source` is a live source added to the main run loop.
        unsafe {
            CFRunLoopSourceSignal(source.0);
            CFRunLoopWakeUp(CFRunLoopGetMain());
            DispatchQueue::main().exec_async_f(ptr::null_mut(), perform_queue);
        }
    }

    extern "C" fn perform_source(_: *const c_void) {
        drain();
    }

    extern "C" fn perform_queue(_: *mut c_void) {
        drain();
    }

    /// Runs the runnables queued so far. A nested run loop inside a runnable
    /// does not run more of them, as the serial GCD main queue would not.
    fn drain() {
        if DRAINING.replace(true) {
            SKIPPED.set(true);
            return;
        }
        let batch = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(PoisonError::into_inner));
        for runnable in batch {
            run(runnable);
        }
        DRAINING.set(false);
        // Runnables a nested run loop skipped are still queued, with their
        // wakeups already spent.
        if SKIPPED.replace(false)
            && !QUEUE.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
        {
            wake();
        }
    }
}
