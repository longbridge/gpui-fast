//! Text painted turned with `ShapedLine::paint_transformed`: a chart's date
//! labels standing on end under its x axis, and a few lines at other angles.
//! The shape of the method follows zed-industries/zed#59413.

extern crate gpui_fast as gpui;
extern crate gpui_platform_fast as gpui_platform;

use gpui::{
    App, Bounds, Context, Pixels, Point, Radians, SharedString, TextAlign, TextRun,
    TransformationMatrix, Window, WindowBounds, WindowOptions, canvas, div, point, prelude::*, px,
    rgb, size,
};
use std::f32::consts::{FRAC_PI_2, PI};

struct Example;

fn run(text: &str, window: &Window) -> TextRun {
    TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: rgb(0x202020).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// Turns by `angle` around `pivot`; transformations map scaled pixels.
fn turn_about(pivot: Point<Pixels>, angle: f32, scale_factor: f32) -> TransformationMatrix {
    TransformationMatrix::unit()
        .translate(pivot.scale(scale_factor))
        .rotate(Radians(angle))
        .translate(pivot.scale(-scale_factor))
}

fn paint_turned(text: &str, origin: Point<Pixels>, angle: f32, window: &mut Window, cx: &mut App) {
    let font_size = px(14.);
    let line = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        font_size,
        &[run(text, window)],
        None,
    );
    let turn = turn_about(origin, angle, window.scale_factor());
    line.paint_transformed(origin, px(18.), TextAlign::Left, None, turn, window, cx)
        .expect("paint");
}

impl Render for Example {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(0xffffff)).child(
            canvas(
                |_, _, _| {},
                |bounds, _, window, cx| {
                    let left = bounds.left() + px(60.);
                    let axis_y = bounds.top() + px(260.);
                    // The axis and its ticks.
                    window.paint_quad(gpui::fill(
                        Bounds::new(point(left, axis_y), size(px(560.), px(1.))),
                        rgb(0x808080),
                    ));
                    for day in 0..12 {
                        let x = left + px(20. + day as f32 * 46.);
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(x, axis_y), size(px(1.), px(6.))),
                            rgb(0x808080),
                        ));
                        // A label standing on end below its tick, reading
                        // upwards, clipped to the strip under the axis.
                        let strip =
                            Bounds::new(point(left, axis_y + px(8.)), size(px(560.), px(90.)));
                        window.with_content_mask(
                            Some(gpui::ContentMask { bounds: strip }),
                            |window| {
                                let label = format!("2026-12-{:02}", day + 1);
                                let origin = point(x - px(9.), axis_y + px(90.));
                                paint_turned(&label, origin, -FRAC_PI_2, window, cx);
                            },
                        );
                    }
                    // Lines at other angles.
                    let origin = bounds.origin + point(px(80.), px(60.));
                    for (i, degrees) in [0., 15., 30., 45.].into_iter().enumerate() {
                        let origin = origin + point(px(140. * i as f32), px(0.));
                        paint_turned(
                            &format!("Turned {degrees}°"),
                            origin,
                            degrees * PI / 180.,
                            window,
                            cx,
                        );
                    }
                },
            )
            .size_full(),
        )
    }
}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(720.), px(400.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Example),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
