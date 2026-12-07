//! T-14026 probe: one window with a never-ending animation, plus a foreground
//! task every 100 ms that reports how late it ran.
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, App, Bounds, Context, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;
use std::sync::atomic::{AtomicU64, Ordering};

static FRAMES: AtomicU64 = AtomicU64::new(0);

struct Probe;

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(0xffffff)).child(
            div()
                .id("pulse")
                .size(px(80.))
                .bg(rgb(0x3366ff))
                .with_animation(
                    "pulse",
                    {
                        let animation = Animation::new(Duration::from_secs(1)).repeat();
                        if std::env::var("PROBE_FPS30").is_ok() {
                            animation.with_max_fps(30.)
                        } else {
                            animation
                        }
                    },
                    |el, delta| {
                        FRAMES.fetch_add(1, Ordering::Relaxed);
                        // Stands in for a frame that waits in `nextDrawable`.
                        if let Some(ms) = std::env::var("PROBE_BUSY_MS")
                            .ok()
                            .and_then(|ms| ms.parse().ok())
                        {
                            std::thread::sleep(Duration::from_millis(ms));
                        }
                        el.opacity(0.2 + 0.8 * delta)
                    },
                ),
        )
    }
}

fn main() {
    env_logger::init();
    let secs: u64 = std::env::var("PROBE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
    application().run(move |cx: &mut App| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(300.), px(300.)),
                cx,
            ))),
            window_background: if std::env::var("PROBE_TRANSPARENT").is_ok() {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Opaque
            },
            ..Default::default()
        };
        cx.open_window(options, |_, cx| {
            cx.activate(true);
            cx.new(|_| Probe)
        })
        .detach_and_log_err(cx);
        let start = Instant::now();
        cx.spawn(async move |cx| {
            let mut expected = Instant::now();
            let mut worst_this_sec = Duration::ZERO;
            let mut last_report = Instant::now();
            let mut worst_overall = Duration::ZERO;
            loop {
                expected += Duration::from_millis(100);
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let late = Instant::now().saturating_duration_since(expected);
                expected = Instant::now();
                worst_this_sec = worst_this_sec.max(late);
                worst_overall = worst_overall.max(late);
                if last_report.elapsed() >= Duration::from_secs(1) {
                    eprintln!(
                        "probe t={:>5.1}s worst_late_ms={} frames={}",
                        start.elapsed().as_secs_f32(),
                        worst_this_sec.as_millis(),
                        FRAMES.swap(0, Ordering::Relaxed)
                    );
                    worst_this_sec = Duration::ZERO;
                    last_report = Instant::now();
                }
                if start.elapsed() >= Duration::from_secs(secs) {
                    eprintln!("probe done worst_overall_ms={}", worst_overall.as_millis());
                    cx.update(|cx| cx.quit());
                    break;
                }
            }
        })
        .detach();
    });
}
