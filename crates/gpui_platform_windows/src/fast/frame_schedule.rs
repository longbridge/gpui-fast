//! Demand-driven Windows frames, including idle device recovery and manipulation tails.

use super::device_wake::DeviceWake;
use crate::direct_manipulation::DirectManipulationHandler;
use crate::{DrawCoordinator, WindowsWindow, WindowsWindowInner};
use gpui::{DispatchEventResult, PlatformInput};
use gpui_util::ResultExt;
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D11::ID3D11Device,
        DirectManipulation::{DIRECTMANIPULATION_INERTIA, DIRECTMANIPULATION_RUNNING},
        Gdi::ValidateRect,
    },
    UI::WindowsAndMessaging::IsWindow,
};

/// How long a touchpad contact keeps Direct Manipulation updating before its gesture starts.
const CONTACT_POLL: Duration = Duration::from_secs(1);

/// How long the worker sleeps at most while a window it skipped, because it could not be presented,
/// still has a frame request. Showing or restoring a window wakes the worker for it at once
/// ([`wake_held_request`]); this covers what sends the window no message, such as DWM uncloaking it
/// when the user switches back to its virtual desktop.
const UNPRESENTABLE_RETRY: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(crate) struct FrameWake {
    pending: parking_lot::Mutex<bool>,
    changed: parking_lot::Condvar,
}

impl FrameWake {
    pub(crate) fn request(&self) {
        *self.pending.lock() = true;
        // A replacement GPU thread may start before the previous one exits.
        self.changed.notify_all();
    }

    /// Waits for a request, or for `retry` when it is given.
    pub(crate) fn wait(
        &self,
        stopped: &AtomicBool,
        device_notifications: bool,
        retry: Option<Duration>,
    ) -> bool {
        // Keep recovery available if Windows cannot register a device notification.
        let recovery = (!device_notifications).then_some(Duration::from_secs(1));
        let limit = match (retry, recovery) {
            (Some(retry), Some(recovery)) => Some(retry.min(recovery)),
            (retry, recovery) => retry.or(recovery),
        };
        let mut pending = self.pending.lock();
        while !*pending && !stopped.load(Ordering::Acquire) {
            match limit {
                None => self.changed.wait(&mut pending),
                Some(limit) => {
                    if self.changed.wait_for(&mut pending, limit).timed_out() {
                        break;
                    }
                }
            }
        }
        if stopped.load(Ordering::Acquire) {
            return false;
        }
        *pending = false;
        true
    }
}

pub(crate) struct FrameRequest {
    pending: AtomicBool,
    wake: Arc<FrameWake>,
}

impl FrameRequest {
    pub(crate) fn new(wake: Arc<FrameWake>) -> Self {
        Self {
            pending: AtomicBool::new(false),
            wake,
        }
    }

    pub(crate) fn request(&self) {
        // A request already pending has woken the worker, which has yet to take it.
        if !self.pending.swap(true, Ordering::AcqRel) {
            self.wake.request();
        }
    }

    /// Starts scheduling after the window is added to the worker's tracked list.
    pub(crate) fn start(&self) {
        // A creation-time request may have woken the worker before registration.
        self.pending.store(true, Ordering::Release);
        self.wake.request();
    }

    pub(crate) fn take(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }

    /// Whether the worker, skipping a window it cannot present, leaves a request of it pending.
    /// The window's later requests coalesce into that one and wake nothing, so the worker has to
    /// look at the window again by itself.
    fn held_while_unpresentable(&self, presentable: bool) -> bool {
        !presentable && self.pending.load(Ordering::Acquire)
    }

    /// Wakes the worker for a request still pending, which may have been left while the window could
    /// not be presented.
    fn wake_if_pending(&self) {
        if self.pending.load(Ordering::Acquire) {
            self.wake.request();
        }
    }
}

/// The VSync worker's side of the schedule: its wake, and the device-removal registration
/// that lets it sleep without polling for device loss.
pub(crate) struct Worker {
    wake: Arc<FrameWake>,
    device_wake: Option<DeviceWake>,
    /// A window skipped on the last pass, because it could not be presented, still has a request.
    retry: Cell<bool>,
}

impl Worker {
    pub(crate) fn new(wake: Arc<FrameWake>, device: &ID3D11Device) -> Self {
        let device_wake = DeviceWake::start(device, &wake);
        Self {
            wake,
            device_wake,
            retry: Cell::new(false),
        }
    }

    pub(crate) fn wait(&self, stopped: &AtomicBool) -> bool {
        let retry = self.retry.replace(false).then_some(UNPRESENTABLE_RETRY);
        self.wake.wait(stopped, self.device_wake.is_some(), retry)
    }

    /// Called for each window before the pass skips the ones that cannot be presented
    /// (`WindowVisibility::Hidden`). Such a window keeps its request for when it can be presented,
    /// and its later requests coalesce into that one and wake nothing, so the worker looks again
    /// after [`UNPRESENTABLE_RETRY`] for as long as one is left waiting.
    pub(crate) fn note_presentable(&self, presentable: bool, request: &FrameRequest) {
        if request.held_while_unpresentable(presentable) {
            self.retry.set(true);
        }
    }

    /// Registers for removal of the device that replaced a lost one.
    pub(crate) fn watch(&mut self, device: &ID3D11Device) {
        self.device_wake = DeviceWake::start(device, &self.wake);
    }

    /// After the session's device monitor ran: registers for removal of the device it
    /// recreated, if it recreated one.
    pub(crate) fn watch_recovered(&mut self, device: &WatchedDevice) {
        if let Some(recovered) = device.0.lock().1.take() {
            self.watch(&recovered);
        }
    }
}

/// The device the VSync worker registers for removal: the session's device, and the one
/// zed#67885's device monitor recreated after a loss, until the worker takes it.
#[derive(Clone)]
pub(crate) struct WatchedDevice(Arc<parking_lot::Mutex<(ID3D11Device, Option<ID3D11Device>)>>);

impl WatchedDevice {
    pub(crate) fn new(graphics: &crate::graphics::GraphicsSession) -> Self {
        let device = gpui_renderer_d3d11::fast::device(graphics);
        Self(Arc::new(parking_lot::Mutex::new((device, None))))
    }

    /// Called from the device monitor's recovery callback with the new session snapshot.
    pub(crate) fn recovered(&self, graphics: &crate::graphics::GraphicsSession) {
        let device = gpui_renderer_d3d11::fast::device(graphics);
        let mut watched = self.0.lock();
        watched.0 = device.clone();
        watched.1 = Some(device);
    }

    pub(crate) fn device(&self) -> ID3D11Device {
        self.0.lock().0.clone()
    }
}

/// After the window was shown, hidden, minimized or restored, or the worker saw it become presentable
/// or stop being so: wakes the worker for a request the window made while it could not be presented,
/// once the change has applied (`WM_SHOWWINDOW` comes before the window is visible).
pub(crate) fn wake_held_request(window: &Rc<WindowsWindowInner>) {
    // `WM_SIZE` comes here too, many times during a resize; most find nothing pending.
    if !window.state.fast_frame_request.pending.load(Ordering::Acquire) {
        return;
    }
    let request = window.state.fast_frame_request.clone();
    window
        .executor
        .spawn(async move { request.wake_if_pending() })
        .detach();
}

pub(crate) fn frame_wake(coordinator: &DrawCoordinator) -> Arc<FrameWake> {
    coordinator.fast_frame_wake.clone()
}

/// Takes a window's pending request; the worker redraws only windows that asked for a frame.
pub(crate) fn take_request(hwnd: HWND, request: &FrameRequest) -> bool {
    #[cfg(test)]
    crate::fast::native_tests::before_frame_request(hwnd);
    // The main thread may destroy a window while the VSync thread still holds its handle;
    // skip it instead of letting the caller call RedrawWindow on an invalid HWND.
    request.take() && unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// A gap longer than this between frames means the worker woke from idle.
const IDLE_GAP: std::time::Duration = std::time::Duration::from_millis(40);

thread_local! {
    static LAST_FRAME: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Waits for the VSync that paces the next frame on the VSync worker thread.
///
/// A worker woken from idle draws at once: DWM has nothing queued for the window, so the
/// Present lands at the next composition anyway, while `DwmFlush` after an idle period tends
/// to return early and fall back to sleeping a full interval. Frames that follow closely stay
/// on VSync, so continuous animation cannot spin.
pub(crate) fn next(vsync: &crate::vsync::VSyncProvider) -> gpui::FrameRequestSource {
    let idle = LAST_FRAME.get().is_none_or(|at| at.elapsed() > IDLE_GAP);
    let source = if idle {
        gpui::FrameRequestSource::LocalSchedule
    } else {
        vsync.wait_for_vsync()
    };
    LAST_FRAME.set(Some(Instant::now()));
    source
}

pub(crate) fn stop_vsync(stop: Arc<AtomicBool>, coordinator: &DrawCoordinator) {
    // Joining here would deadlock a worker sending a synchronous window message.
    stop.store(true, Ordering::Release);
    coordinator.fast_frame_wake.request();
}

pub(crate) fn new_request(coordinator: &DrawCoordinator) -> Arc<FrameRequest> {
    Arc::new(FrameRequest::new(coordinator.fast_frame_wake.clone()))
}

pub(crate) fn frame_waker(window: &WindowsWindow) -> Option<Rc<dyn Fn()>> {
    let request = window.state.fast_frame_request.clone();
    Some(Rc::new(move || request.request()))
}

pub(crate) fn schedule_frame(window: &WindowsWindow) {
    if window.state.fast_teardown.destroyed() {
        return;
    }
    window.state.fast_frame_request.request();
}

pub(crate) fn on_input(
    window: &WindowsWindow,
    mut callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>,
) {
    #[cfg(test)]
    let hwnd = gpui::PlatformWindow::get_raw_handle(window).0 as usize;
    window
        .state
        .callbacks
        .input
        .set(Some(Box::new(move |event| {
            #[cfg(test)]
            crate::fast::native_tests::input(hwnd);
            let result = callback(event);
            result
        })));
}

pub(crate) fn defer_draw(window: &WindowsWindowInner, handle: HWND) {
    // Validate nested paints now and retry at VSync instead of spinning a modal message loop.
    validate_current_paint(handle);
    window.state.fast_frame_request.request();
}

pub(crate) fn validate_current_paint(handle: HWND) {
    // Retire only the current paint, before callbacks can request another one.
    // A trailing ValidateRect would also erase a concurrent worker invalidation.
    unsafe {
        ValidateRect(Some(handle), None).ok().log_err();
    }
}

/// Keeps Direct Manipulation updating while a touchpad gesture may be in progress.
pub(crate) struct ManipulationFrames {
    request: Arc<FrameRequest>,
    contact_at: Cell<Option<Instant>>,
}

impl ManipulationFrames {
    pub(crate) fn new(request: Arc<FrameRequest>) -> Self {
        Self {
            request,
            contact_at: Cell::new(None),
        }
    }

    pub(crate) fn contact(&self) {
        self.contact_at.set(Some(Instant::now()));
        self.request.request();
    }
}

pub(crate) fn update_manipulation(handler: &DirectManipulationHandler) {
    let frames = &handler.fast_manipulation;
    unsafe {
        handler.update_manager.Update(None).log_err();
        let running = handler.viewport.GetStatus().is_ok_and(|status| {
            status == DIRECTMANIPULATION_RUNNING || status == DIRECTMANIPULATION_INERTIA
        });
        if running {
            frames.contact_at.set(None);
        }
        // Direct Manipulation consumes a contact's pointer messages, so until the gesture
        // starts nothing else requests the frames that run Update.
        let contact = frames
            .contact_at
            .get()
            .is_some_and(|at| at.elapsed() < CONTACT_POLL);
        if running || contact {
            frames.request.request();
        } else {
            frames.contact_at.set(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameRequest, FrameWake, UNPRESENTABLE_RETRY, Worker};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };

    /// A worker without a device notification, so a wait it isn't asked to cut short lasts the
    /// one-second recovery interval.
    fn worker(wake: &Arc<FrameWake>) -> Worker {
        Worker {
            wake: wake.clone(),
            device_wake: None,
            retry: Default::default(),
        }
    }

    /// Waits as the worker does and says whether it came back for the retry rather than for
    /// recovery.
    fn waits_for_retry(worker: &Worker, stop: &AtomicBool) -> bool {
        let started = Instant::now();
        assert!(worker.wait(stop));
        let waited = started.elapsed();
        waited >= UNPRESENTABLE_RETRY && waited < Duration::from_millis(900)
    }

    #[test]
    fn a_request_left_on_an_unpresentable_window_is_looked_at_again() {
        let wake = Arc::new(FrameWake::default());
        let worker = worker(&wake);
        let hidden = FrameRequest::new(wake.clone());
        let visible = FrameRequest::new(wake.clone());
        let stop = AtomicBool::new(false);
        hidden.request();
        assert!(worker.wait(&stop));
        for _ in 0..2 {
            // The pass skips the hidden window and leaves its request pending; a visible window
            // without a request doesn't undo that.
            Worker::note_presentable(&worker, false, &hidden);
            Worker::note_presentable(&worker, true, &visible);
            // The hidden window's next request coalesces into the pending one and wakes nothing,
            hidden.request();
            assert!(!*wake.pending.lock());
            // so the worker comes back by itself to look at it again.
            assert!(waits_for_retry(&worker, &stop));
        }
        // Once the window can be presented, the pass takes its request and stops looking.
        Worker::note_presentable(&worker, true, &hidden);
        assert!(hidden.take());
        assert!(!worker.retry.get());
        // Its next request wakes the worker again.
        hidden.request();
        assert!(*wake.pending.lock());
    }

    #[test]
    fn showing_a_window_wakes_the_worker_for_its_pending_request() {
        let wake = Arc::new(FrameWake::default());
        let request = FrameRequest::new(wake.clone());
        let stop = AtomicBool::new(false);
        request.wake_if_pending();
        assert!(!*wake.pending.lock());
        request.request();
        assert!(wake.wait(&stop, true, None));
        request.wake_if_pending();
        assert!(*wake.pending.lock());
        assert!(wake.wait(&stop, true, None));
        assert!(request.take());
    }

    #[test]
    fn window_registration_schedules_initial_frame() {
        for (requested, consumed) in [(false, false), (true, false), (true, true)] {
            let wake = Arc::new(FrameWake::default());
            let request = FrameRequest::new(wake.clone());
            if requested {
                request.request();
                assert!(wake.wait(&AtomicBool::new(false), true, None));
            }
            if consumed {
                assert!(request.take());
            }
            request.start();
            assert!(*wake.pending.lock());
            assert!(wake.wait(&AtomicBool::new(false), true, None));
            assert!(request.take());
            assert!(!request.take());
            assert!(!*wake.pending.lock());
        }
    }

    #[test]
    fn requests_coalesce_without_invalidating_other_windows() {
        let wake = Arc::new(FrameWake::default());
        let first = FrameRequest::new(wake.clone());
        let second = FrameRequest::new(wake.clone());
        first.request();
        first.request();
        assert!(first.take());
        assert!(!first.take());
        assert!(!second.take());
        assert!(wake.wait(&AtomicBool::new(false), true, None));
        assert!(!*wake.pending.lock());
    }

    #[test]
    fn stop_wakes_a_sleeping_worker() {
        let wake = Arc::new(FrameWake::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let wake = wake.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                tx.send(wake.wait(&stop, true, None)).unwrap();
            })
        };
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        stop.store(true, Ordering::Release);
        wake.request();
        assert!(!rx.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();
    }

    #[test]
    fn replacement_worker_cannot_consume_the_old_workers_stop() {
        let wake = Arc::new(FrameWake::default());
        let old_stop = Arc::new(AtomicBool::new(false));
        let new_stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let workers = [(true, old_stop.clone()), (false, new_stop)].map(|(old, stop)| {
            let wake = wake.clone();
            let tx = tx.clone();
            thread::spawn(move || {
                tx.send((old, wake.wait(&stop, true, None))).unwrap();
            })
        });
        old_stop.store(true, Ordering::Release);
        wake.request();
        let mut results = [
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        ];
        results.sort_by_key(|(old, _)| *old);
        assert_eq!(results, [(false, true), (true, false)]);
        for worker in workers {
            worker.join().unwrap();
        }
    }
}
