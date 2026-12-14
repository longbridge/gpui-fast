//! Hover that only the window's `MouseExited` can clear.
//!
//! A 480x300 window whose hoverable parts touch its edges, so the last mouse move inside the
//! window can still be over them:
//! - "Hint", flush with the left edge: shows a hint to its right while hovered;
//! - a column flush with the right edge and a row flush with the bottom edge, which change
//!   color while hovered.
//!
//! Every hover change and every `MouseExited`, mouse down and mouse up the window gets is
//! printed to stderr with the time (UTC), so a run shows whether the pointer leaving the window
//! cleared the hover, and that it sent one `MouseExited`.
//!
//! `RUST_LOG=<level>` prints log records at that level or above to stderr too;
//! `RUST_LOG=<target>=<level>` only those whose target starts with `<target>`, e.g.
//! `gpui_windows::fast::pointer_exit=debug`.
//!
//! Flags: `--custom-titlebar` hides the platform's title bar and draws a 32px one that drags the
//! window; `--at x,y` places the window.

extern crate gpui_fast as gpui;
extern crate gpui_platform_fast as gpui_platform;

#[path = "example_support/stderr_log.rs"]
mod stderr_log;

use gpui::{
    App, Bounds, Context, MouseDownEvent, MouseExitEvent, MouseUpEvent, SharedString,
    TitlebarOptions, Window, WindowBounds, WindowControlArea, WindowOptions, anchored, canvas,
    deferred, div, point, prelude::*, px, rgb, size,
};
use stderr_log::{install_log, time_of_day};

fn log(message: impl AsRef<str>) {
    eprintln!("{} {}", time_of_day(), message.as_ref());
}

struct WindowExit {
    custom_titlebar: bool,
    hint_shown: bool,
}

impl WindowExit {
    fn edge(&self, id: &'static str, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0xdde3ea))
            .hover(|style| style.bg(rgb(0x3b6fd8)).text_color(rgb(0xffffff)))
            .on_hover(cx.listener(move |_, hovered: &bool, _, _| {
                log(format!("hover {id} {hovered}"));
            }))
            .child(SharedString::from(id))
    }
}

impl Render for WindowExit {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = div()
            .id("hint")
            .w(px(90.))
            .h(px(48.))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0xf1c75b))
            .hover(|style| style.bg(rgb(0xd99a0b)))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                log(format!("hover hint {hovered}"));
                this.hint_shown = *hovered;
                cx.notify();
            }))
            .child("Hint")
            .when(self.hint_shown, |this| {
                this.child(deferred(
                    anchored().position(point(px(100.), px(4.))).child(
                        div()
                            .px_3()
                            .py_2()
                            .bg(rgb(0x202020))
                            .text_color(rgb(0xffffff))
                            .rounded_md()
                            .child("The hint"),
                    ),
                ))
            });

        let body = div()
            .flex()
            .flex_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .justify_center()
                    .child(hint),
            )
            .child(self.edge("right", cx).w(px(70.)));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x202020))
            .when(self.custom_titlebar, |this| {
                this.child(
                    div()
                        .h(px(32.))
                        .pl_3()
                        .flex()
                        .items_center()
                        .bg(rgb(0x2d2f36))
                        .text_color(rgb(0xffffff))
                        .window_control_area(WindowControlArea::Drag)
                        .child("Window exit"),
                )
            })
            .child(body)
            .child(self.edge("bottom", cx).h(px(48.)))
            .child(
                canvas(
                    |_, _, _| {},
                    |_, _, window, _| {
                        window.on_mouse_event(|event: &MouseExitEvent, phase, _, _| {
                            if phase.bubble() {
                                log(format!(
                                    "window MouseExited at ({:.1},{:.1}) pressed {:?} modifiers {:?}",
                                    f32::from(event.position.x),
                                    f32::from(event.position.y),
                                    event.pressed_button,
                                    event.modifiers
                                ));
                            }
                        });
                        window.on_mouse_event(|event: &MouseDownEvent, phase, _, _| {
                            if phase.bubble() {
                                log(format!(
                                    "mouse down {:?} at ({:.1},{:.1})",
                                    event.button,
                                    f32::from(event.position.x),
                                    f32::from(event.position.y)
                                ));
                            }
                        });
                        window.on_mouse_event(|event: &MouseUpEvent, phase, _, _| {
                            if phase.bubble() {
                                log(format!(
                                    "mouse up {:?} at ({:.1},{:.1})",
                                    event.button,
                                    f32::from(event.position.x),
                                    f32::from(event.position.y)
                                ));
                            }
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
    }
}

fn main() {
    install_log();

    let args: Vec<String> = std::env::args().collect();
    let custom_titlebar = args.iter().any(|arg| arg == "--custom-titlebar");
    let at = args
        .iter()
        .position(|arg| arg == "--at")
        .and_then(|index| args.get(index + 1))
        .and_then(|value| {
            let (x, y) = value.split_once(',')?;
            Some(point(px(x.parse().ok()?), px(y.parse().ok()?)))
        });

    gpui_platform::application().run(move |cx: &mut App| {
        let window_size = size(px(480.), px(300.));
        let bounds = match at {
            Some(origin) => Bounds::new(origin, window_size),
            None => Bounds::centered(None, window_size, cx),
        };
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Window exit".into()),
                    appears_transparent: custom_titlebar,
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| {
                cx.new(|_| WindowExit {
                    custom_titlebar,
                    hint_shown: false,
                })
            },
        );
        cx.activate(true);
        cx.spawn(async move |_| {
            opening.await?;
            log("window open");
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    });
}
