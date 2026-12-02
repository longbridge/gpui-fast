//! A thread for the GL driver's share of a frame.
//!
//! On the Huawei Y7 (Adreno 506, GL) `queue.submit` replays a frame's GL
//! commands inline and `queue.present` blits and swaps: with the fences and
//! `eglMakeCurrent` pairs wgpu-hal adds, about 5.3 ms of the main thread's
//! 12 ms a frame, all CPU time in the driver. Nothing of it needs the GPUI
//! thread, so a frame's command buffer and surface texture are handed to this
//! thread, which submits and presents them while the main thread goes on to
//! the next frame's layout and paint.
//!
//! Order and safety. At most one frame is in flight: [`RenderThread::wait_idle`]
//! runs before anything of the next frame touches the GPU (the instance buffer
//! it writes is the one the frame in flight reads, the surface texture it
//! acquires can only be acquired once the last was presented), so the
//! main thread's work that overlaps the thread's is `Window::draw` (no GPU
//! calls but atlas and texture creation, which wgpu serializes through the GL
//! context's lock). The surface, the renderer's state and the device are only
//! changed or dropped after a `wait_idle` (`WgpuRenderer::drain_render_thread`).
//!
//! Off unless `GPUI_RENDER_THREAD=1` (an Android application can set it at
//! startup), and never on wasm.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

/// A frame to submit and present.
pub(crate) struct Job {
    pub(crate) commands: wgpu::CommandBuffer,
    pub(crate) frame: wgpu::SurfaceTexture,
    pub(crate) queue: Arc<wgpu::Queue>,
}

struct Shared {
    /// Frames handed over and not presented yet.
    in_flight: Mutex<u32>,
    idle: Condvar,
}

pub(crate) struct RenderThread {
    jobs: Option<mpsc::Sender<Job>>,
    shared: Arc<Shared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Whether windows draw through a render thread: `GPUI_RENDER_THREAD=1`.
pub(crate) fn enabled() -> bool {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        cfg!(not(target_family = "wasm"))
            && std::env::var("GPUI_RENDER_THREAD").is_ok_and(|value| value == "1")
    })
}

/// The longest `wait_idle` waits before it gives up, so a wedged driver
/// cannot freeze the main thread as well.
const WAIT_LIMIT: Duration = Duration::from_secs(2);

impl RenderThread {
    pub(crate) fn spawn() -> Option<Self> {
        let shared = Arc::new(Shared {
            in_flight: Mutex::new(0),
            idle: Condvar::new(),
        });
        let (jobs, receiver) = mpsc::channel::<Job>();
        let worker_shared = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("gpui-render".into())
            .spawn(move || run(receiver, worker_shared))
            .map_err(|error| log::warn!("render thread not started: {error}"))
            .ok()?;
        log::info!(
            "render thread: started (frames are submitted and presented off the main thread)"
        );
        Some(Self {
            jobs: Some(jobs),
            shared,
            handle: Some(handle),
        })
    }

    /// Hands a frame over. `false` if the thread is gone (the job is lost).
    pub(crate) fn submit(&self, job: Job) -> bool {
        let Some(jobs) = &self.jobs else { return false };
        *self.shared.in_flight.lock() += 1;
        if jobs.send(job).is_err() {
            *self.shared.in_flight.lock() -= 1;
            return false;
        }
        true
    }

    /// Blocks until every frame handed over has been presented.
    pub(crate) fn wait_idle(&self) {
        let mut in_flight = self.shared.in_flight.lock();
        if *in_flight == 0 {
            return;
        }
        let mark = gpui::frame_trace::begin();
        let deadline = std::time::Instant::now() + WAIT_LIMIT;
        while *in_flight > 0 {
            if self
                .shared
                .idle
                .wait_until(&mut in_flight, deadline)
                .timed_out()
            {
                log::error!("render thread: a frame was not presented in {WAIT_LIMIT:?}; going on");
                *in_flight = 0;
                break;
            }
        }
        gpui::frame_trace::end(gpui::frame_trace::tag::WAIT, mark);
    }
}

impl Drop for RenderThread {
    fn drop(&mut self) {
        self.wait_idle();
        // Closing the channel ends the thread's loop.
        self.jobs = None;
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
}

fn run(jobs: mpsc::Receiver<Job>, shared: Arc<Shared>) {
    gpui::frame_trace::note_thread("render");
    while let Ok(job) = jobs.recv() {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| present(job)));
        if result.is_err() {
            log::error!("render thread: submitting or presenting a frame panicked");
        }
        let mut in_flight = shared.in_flight.lock();
        *in_flight = in_flight.saturating_sub(1);
        shared.idle.notify_all();
    }
}

/// What `WgpuRenderer::draw` does after recording a frame when it submits and
/// presents itself.
fn present(job: Job) {
    let mark = gpui::frame_trace::begin_cpu();
    job.queue.submit(std::iter::once(job.commands));
    gpui::frame_trace::end(gpui::frame_trace::tag::SUBMIT, mark);
    let mark = gpui::frame_trace::begin_cpu();
    job.queue.present(job.frame);
    gpui::frame_trace::end(gpui::frame_trace::tag::SWAP, mark);
}
