//! DIAGNOSTICS ONLY: a timeline of the main thread's frames. Off unless
//! `GPUI_FRAME_TRACE=1` is in the environment (an Android application can set
//! it at startup from a system property); off, every hook is one relaxed load
//! of a cached flag.
//!
//! The trace is a list of spans: a tag (what ran), the wall-clock start and end
//! on `CLOCK_MONOTONIC` (the clock SurfaceFlinger and Choreographer stamp with,
//! so the spans line up with `dumpsys SurfaceFlinger --latency`), the CPU time
//! the thread used in it (only for the spans that ask), the core it ended on
//! and one argument. A span is pushed when it ends into a vector behind a
//! mutex that is taken for a push only; a reporter thread takes the vector
//! every second and logs it, so nothing is formatted on the thread being
//! measured. The reporter prints `ft:` lines:
//!
//! ```text
//! ft: <tag>:<start_us>:<wall_us>:<cpu_us>:<core>:<arg> ...
//! ```
//!
//! `start_us` is `CLOCK_MONOTONIC` in microseconds, `cpu_us` is -1 where the
//! span did not read the thread's CPU clock. The lines are meant to be turned
//! into a per-frame timeline by a script.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use parking_lot::Mutex;

/// What a span is. Numbers are the tags of the log lines.
pub mod tag {
    /// The Choreographer callback: start = the vsync's own timestamp, end = when
    /// the callback ran (the vsync thread, `arg` 0).
    pub const VSYNC: u8 = 0;
    /// The loop's `poll_events` (blocked in the looper, and the looper's own
    /// callbacks: main-thread tasks run in there). `arg`: 0.
    pub const POLL: u8 = 1;
    /// `platform.tick()`.
    pub const TICK: u8 = 2;
    /// `process_input_events` before the frame; `arg` the touch points delivered.
    pub const INPUT: u8 = 3;
    /// `flush_main_thread_tasks` before the frame; `arg` the tasks run.
    pub const TASKS: u8 = 4;
    /// `request_frame`: everything GPUI does for a frame.
    pub const FRAME: u8 = 5;
    /// The loop's drain and input after the frame.
    pub const POST: u8 = 6;
    /// The `on_next_frame` callbacks a frame runs first; `arg` their number.
    pub const NEXT_FRAME: u8 = 7;
    /// `Window::draw`.
    pub const DRAW: u8 = 8;
    /// `advance_scene_animations`.
    pub const ADVANCE: u8 = 9;
    /// `Window::present`.
    pub const PRESENT: u8 = 10;
    /// `WgpuRenderer::draw`.
    pub const RENDER: u8 = 11;
    /// `get_current_texture`.
    pub const ACQUIRE: u8 = 12;
    /// The atlas flush.
    pub const ATLAS: u8 = 13;
    /// The instance data uploads.
    pub const UPLOAD: u8 = 14;
    /// Recording the passes.
    pub const RECORD: u8 = 15;
    /// `queue.submit`.
    pub const SUBMIT: u8 = 16;
    /// `queue.present`: the blit and `eglSwapBuffers`.
    pub const SWAP: u8 = 17;
    /// `arena_clear_needed.clear`.
    pub const ARENA: u8 = 18;
    /// One main-thread task that ran longer than [`super::LONG_TASK_US`].
    pub const TASK: u8 = 19;
    /// The follow-up `schedule_frame` bookkeeping at the end of a frame.
    pub const FOLLOW_UP: u8 = 20;
    /// One touch point's dispatch (`handle_touch`); `arg` its action.
    pub const TOUCH: u8 = 21;
    /// A frame request that did not draw (`should_defer`); `arg` 1.
    pub const SKIPPED: u8 = 22;
    /// The ready-to-draw part of `request_frame` before `Window::draw`: reading
    /// the power state and the throttle check.
    pub const PRE_DRAW: u8 = 23;
    /// The platform's frame source: `take_frame` said yes; `arg` 1 when the
    /// frame was due at once (no vsync waited for), 0 when a vsync made it due.
    pub const TAKE: u8 = 24;
    /// The main thread waiting for the render thread to present the last frame
    /// (`gpui_wgpu::fast::render_thread`); a span only when it did wait.
    pub const WAIT: u8 = 25;
    /// A sample of the CPU frequency (cpu0's `scaling_cur_freq`, every 20 ms on
    /// Linux and Android); `arg` the frequency in kHz.
    pub const FREQ: u8 = 26;
}

/// A main-thread task longer than this is a span of its own.
pub const LONG_TASK_US: u64 = 300;

const OFF: u8 = 1;
const ON: u8 = 2;
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether the trace is on (`GPUI_FRAME_TRACE=1`), read once.
#[inline]
pub fn on() -> bool {
    match STATE.load(Ordering::Relaxed) {
        ON => true,
        OFF => false,
        _ => init(),
    }
}

#[cold]
fn init() -> bool {
    let wanted =
        std::env::var("GPUI_FRAME_TRACE").is_ok_and(|value| value != "0" && !value.is_empty());
    STATE.store(if wanted { ON } else { OFF }, Ordering::Relaxed);
    if wanted {
        start_reporter();
    }
    wanted
}

#[derive(Clone, Copy)]
struct Event {
    tag: u8,
    core: i8,
    arg: u32,
    start_ns: u64,
    end_ns: u64,
    /// -1 when the span did not read the thread's CPU clock.
    cpu_us: i32,
}

/// The most events kept between two reports.
const MAX_EVENTS: usize = 24_000;

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

/// The start of a span; `0` when the trace is off.
#[derive(Clone, Copy)]
pub struct Mark {
    wall_ns: u64,
    cpu_ns: u64,
    cpu: bool,
}

impl Mark {
    const OFF: Mark = Mark {
        wall_ns: 0,
        cpu_ns: 0,
        cpu: false,
    };
}

/// Starts a span without reading the CPU clock.
#[inline]
pub fn begin() -> Mark {
    if !on() {
        return Mark::OFF;
    }
    Mark {
        wall_ns: now_ns(),
        cpu_ns: 0,
        cpu: false,
    }
}

/// Starts a span that also measures the thread's CPU time.
#[inline]
pub fn begin_cpu() -> Mark {
    if !on() {
        return Mark::OFF;
    }
    Mark {
        wall_ns: now_ns(),
        cpu_ns: thread_cpu_ns(),
        cpu: true,
    }
}

/// Ends the span `mark` started as `tag`.
#[inline]
pub fn end(tag: u8, mark: Mark) {
    end_with(tag, mark, 0)
}

/// Ends the span `mark` started as `tag` with an argument.
#[inline]
pub fn end_with(tag: u8, mark: Mark, arg: u32) {
    if mark.wall_ns == 0 {
        return;
    }
    let end_ns = now_ns();
    let cpu_us = if mark.cpu {
        (thread_cpu_ns().saturating_sub(mark.cpu_ns) / 1000) as i32
    } else {
        -1
    };
    push(Event {
        tag,
        core: current_core(),
        arg,
        start_ns: mark.wall_ns,
        end_ns,
        cpu_us,
    });
}

/// Ends the span `mark` started as `tag`, but only if it took `min_us` or more
/// of wall time (one task among thousands).
#[inline]
pub fn end_min(tag: u8, mark: Mark, min_us: u64) {
    if mark.wall_ns == 0 {
        return;
    }
    if now_ns().saturating_sub(mark.wall_ns) / 1000 >= min_us {
        end_with(tag, mark, 0);
    }
}

/// A span whose start and end are known (the vsync callback).
pub fn record(tag: u8, start_ns: u64, end_ns: u64, arg: u32) {
    if !on() {
        return;
    }
    push(Event {
        tag,
        core: current_core(),
        arg,
        start_ns,
        end_ns,
        cpu_us: -1,
    });
}

/// `CLOCK_MONOTONIC` in ns, the clock Choreographer and SurfaceFlinger use.
#[inline]
pub fn now_ns() -> u64 {
    clock_ns(1)
}

fn push(event: Event) {
    let mut events = EVENTS.lock();
    if events.len() < MAX_EVENTS {
        events.push(event);
    }
}

#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
fn clock_ns(clock: i32) -> u64 {
    use std::ffi::c_long;
    #[repr(C)]
    struct Timespec {
        tv_sec: c_long,
        tv_nsec: c_long,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    }
    // macOS numbers: CLOCK_MONOTONIC 6, CLOCK_THREAD_CPUTIME_ID 16.
    let clock = if cfg!(target_os = "macos") {
        match clock {
            1 => 6,
            _ => 16,
        }
    } else {
        clock
    };
    let mut time = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(clock, &mut time) } == 0 {
        return time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64;
    }
    0
}

#[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
fn clock_ns(_clock: i32) -> u64 {
    0
}

/// The calling thread's CPU time in ns (`CLOCK_THREAD_CPUTIME_ID`).
#[inline]
fn thread_cpu_ns() -> u64 {
    clock_ns(3)
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn current_core() -> i8 {
    // SAFETY: plain query of the calling thread's core.
    unsafe { libc::sched_getcpu() as i8 }
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn current_core() -> i8 {
    -1
}

/// Samples the CPU frequency into the trace: the cores of the phones it was written for share one policy
/// (`schedutil`), so cpu0's value is every core's, and a frame that is a
/// little shorter on the main thread can run at a lower clock.
#[cfg(any(target_os = "android", target_os = "linux"))]
fn start_freq_sampler() {
    let spawned = std::thread::Builder::new()
        .name("frame-trace-freq".into())
        .spawn(|| {
            use std::io::Read as _;
            let mut buffer = [0u8; 32];
            loop {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let Ok(mut file) =
                    std::fs::File::open("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq")
                else {
                    return;
                };
                let Ok(read) = file.read(&mut buffer) else {
                    continue;
                };
                let khz = std::str::from_utf8(&buffer[..read])
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok());
                if let Some(khz) = khz {
                    let now = now_ns();
                    record(tag::FREQ, now, now, khz);
                }
            }
        });
    if let Err(error) = spawned {
        log::warn!("frame-trace: frequency sampler not started: {error}");
    }
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn start_freq_sampler() {}

fn start_reporter() {
    start_freq_sampler();
    let spawned = std::thread::Builder::new()
        .name("frame-trace".into())
        .spawn(|| {
            static STARTED: OnceLock<()> = OnceLock::new();
            if STARTED.set(()).is_err() {
                return;
            }
            log::info!("ft-init: frame trace on");
            loop {
                std::thread::sleep(std::time::Duration::from_millis(1000));
                let events = std::mem::take(&mut *EVENTS.lock());
                report(&events);
            }
        });
    if let Err(error) = spawned {
        log::warn!("frame-trace: reporter thread not started: {error}");
    }
}

/// Logs how the calling thread is scheduled (`label` says which thread it is),
/// once per call, when the trace is on.
pub fn note_thread(label: &str) {
    if !on() {
        return;
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    // SAFETY: plain queries of the calling thread's scheduling.
    unsafe {
        let policy = libc::sched_getscheduler(0);
        let nice = libc::getpriority(libc::PRIO_PROCESS, 0);
        log::info!(
            "ft-thread: {label} tid={} policy={policy} nice={nice} core={}",
            libc::gettid(),
            current_core()
        );
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    log::info!("ft-thread: {label}");
}

fn report(events: &[Event]) {
    use std::fmt::Write;
    if events.is_empty() {
        return;
    }
    let mut line = String::from("ft:");
    for event in events {
        let mut item = String::new();
        let _ = write!(
            item,
            " {}:{}:{}:{}:{}:{}",
            event.tag,
            event.start_ns / 1000,
            event.end_ns.saturating_sub(event.start_ns) / 1000,
            event.cpu_us,
            event.core,
            event.arg
        );
        if line.len() + item.len() > 3400 {
            log::info!("{line}");
            line.clear();
            line.push_str("ft:");
        }
        line.push_str(&item);
    }
    if line.len() > 3 {
        log::info!("{line}");
    }
}
