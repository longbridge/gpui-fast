//! Tests of timed transformations in a window with rounded clips: the scenes
//! `fast::rounded_clip_scene` compiles keep the animated sprites moving,
//! wherever they are painted (gpui-kit#5346).

use std::{f32::consts::FRAC_PI_2, time::Duration};

use crate::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Scene, ScrollDelta,
    ScrollEvent, StyleRefinement, Styled as _, TestAppContext, TimedTransformation, Transformation,
    VisualTestContext, Window, div, point, px, red, svg, uniform_list, white,
};

pub(super) const SQUARE_SVG: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="8" height="16"/></svg>"#;

/// An SVG `size` wide that turns once in `seconds`.
pub(super) fn spinner(size: f32, seconds: u64) -> impl IntoElement {
    svg()
        .data(SQUARE_SVG)
        .size(px(size))
        .text_color(red())
        .with_timed_transformation(TimedTransformation::rotation(
            Duration::from_secs(seconds),
            Transformation::default(),
        ))
}

pub(super) fn still(size: f32) -> impl IntoElement {
    svg().data(SQUARE_SVG).size(px(size)).text_color(red())
}

fn clip() -> crate::Div {
    div().size(px(64.)).rounded(px(12.)).overflow_hidden()
}

#[derive(Clone, Copy)]
enum Page {
    /// Beside a clip that holds nothing that moves.
    Beside,
    /// In a clip, and in one nested in another.
    Inside,
    /// Around and in clips, among sprites that stay still.
    Mixed,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        match self {
            Page::Beside => div().child(spinner(16., 4)).child(clip().child(still(20.))),
            Page::Inside => div().child(clip().child(spinner(16., 4))).child(
                clip().child(
                    div()
                        .size(px(40.))
                        .rounded(px(8.))
                        .overflow_hidden()
                        .child(spinner(18., 8)),
                ),
            ),
            Page::Mixed => div()
                .child(still(20.))
                .child(clip().child(still(22.)).child(spinner(16., 4)))
                .child(spinner(18., 8))
                .child(still(24.))
                .child(spinner(26., 2)),
        }
    }
}

/// The width of every sprite `scene` draws, in its clips too, and the sine
/// and cosine it is turned by.
fn turns(scene: &Scene) -> Vec<(f32, [f32; 2])> {
    let mut turns: Vec<_> = scene
        .monochrome_sprites
        .iter()
        .map(|sprite| {
            let [[cos, _], [sin, _]] = sprite.transformation.rotation_scale;
            (sprite.bounds.size.width.0, [sin, cos])
        })
        .collect();
    for frame in &scene.layers.frames {
        if let Some(clip) = frame.content.scene() {
            turns.extend(self::turns(clip));
        }
    }
    turns.sort_by(|a, b| a.0.total_cmp(&b.0));
    turns
}

/// Checks that the sprites are turned as far as `seconds` takes them.
/// `periods` has each one's width and how long it takes to turn once, `None`
/// for one that stays still.
#[track_caller]
pub(super) fn check(cx: &mut VisualTestContext, seconds: f32, periods: &[(f32, Option<f32>)]) {
    cx.update(|window, cx| {
        window.advance_scene_animations(cx);
        let scene = &window.rendered_frame.scene;
        assert_eq!(scene.animation_frame_interval(), Some(Duration::ZERO));
        let scale = window.scale_factor();
        let turns = turns(scene);
        assert_eq!(turns.len(), periods.len());
        for ((width, turn), (expected_width, period)) in turns.iter().zip(periods) {
            assert_eq!(*width, expected_width * scale);
            let angle = period.map_or(0., |period| seconds / period * 4. * FRAC_PI_2);
            let expected = [angle.sin(), angle.cos()];
            for (actual, expected) in turn.iter().zip(expected) {
                assert!(
                    (actual - expected).abs() < 1e-4,
                    "the {expected_width} px sprite at {seconds} s: {turn:?}"
                );
            }
        }
    });
}

/// Follows `page` over frames that only move sprites, and frames that draw
/// the window again.
fn follow(cx: &mut TestAppContext, page: Page, periods: &[(f32, Option<f32>)]) {
    let (view, cx) = cx.add_window_view(|_, _| page);
    cx.run_until_parked();
    let start = cx.update(|_, cx| cx.background_executor().now() - cx.synced_animation_epoch);
    let mut seconds = start.as_secs_f32();
    for redraw in [false, false, true, false, true, true, false] {
        cx.executor().advance_clock(Duration::from_millis(500));
        seconds += 0.5;
        if redraw {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        }
        check(cx, seconds, periods);
    }
}

#[crate::test]
fn a_clip_leaves_a_timed_transformation_beside_it_moving(cx: &mut TestAppContext) {
    follow(cx, Page::Beside, &[(16., Some(4.)), (20., None)]);
}

#[crate::test]
fn a_timed_transformation_moves_in_a_clip(cx: &mut TestAppContext) {
    follow(cx, Page::Inside, &[(16., Some(4.)), (18., Some(8.))]);
}

#[crate::test]
fn each_timed_transformation_moves_its_own_sprite(cx: &mut TestAppContext) {
    follow(
        cx,
        Page::Mixed,
        &[
            (16., Some(4.)),
            (18., Some(8.)),
            (20., None),
            (22., None),
            (24., None),
            (26., Some(2.)),
        ],
    );
}

/// A cached page under a view drawn again, which replays the page's paint
/// from the scene compiled for the last frame.
struct Around {
    page: Entity<Page>,
    /// Whether the page is under a clip of the outer view's.
    clipped: bool,
}

impl Render for Around {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut style = StyleRefinement::default();
        style.size.width = Some(px(200.).into());
        style.size.height = Some(px(200.).into());
        let page = crate::AnyView::from(self.page.clone()).cached(style);
        let around = div().size(px(300.)).child(spinner(30., 4));
        if self.clipped {
            around.child(div().rounded(px(12.)).overflow_hidden().child(page))
        } else {
            around.child(page)
        }
    }
}

#[crate::test]
fn a_replayed_view_keeps_its_timed_transformations(cx: &mut TestAppContext) {
    let periods = [
        (16., Some(4.)),
        (18., Some(8.)),
        (20., None),
        (22., None),
        (24., None),
        (26., Some(2.)),
        (30., Some(4.)),
    ];
    let (view, cx) = cx.add_window_view(|_, cx| Around {
        page: cx.new(|_| Page::Mixed),
        clipped: false,
    });
    cx.run_until_parked();
    let start = cx.update(|_, cx| cx.background_executor().now() - cx.synced_animation_epoch);
    let mut seconds = start.as_secs_f32();
    for clipped in [false, false, true, true, false] {
        cx.executor().advance_clock(Duration::from_millis(500));
        seconds += 0.5;
        view.update(cx, |around, cx| {
            around.clipped = clipped;
            cx.notify();
        });
        cx.run_until_parked();
        check(cx, seconds, &periods);
    }
}

/// A spinner above a list whose row has one of its own, with a clip around
/// the list or beside it.
struct Listed {
    clipped: bool,
}

impl Render for Listed {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let rows = uniform_list("rows", 40, |range, _, _| {
            range
                .map(|row| {
                    let line = div().h(px(20.)).bg(red());
                    if row == 2 {
                        line.child(spinner(18., 8))
                    } else {
                        line
                    }
                })
                .collect::<Vec<_>>()
        })
        .size(px(100.));
        let page = div().size_full().bg(white()).child(spinner(16., 4));
        if self.clipped {
            page.child(div().rounded(px(12.)).overflow_hidden().child(rows))
        } else {
            page.child(rows).child(clip().child(still(20.)))
        }
    }
}

/// The rows of a scrolled list are painted into scenes of their own, whose
/// animations are numbered apart from the window's.
#[crate::test]
fn a_spinner_in_a_list_row_does_not_take_the_place_of_another(cx: &mut TestAppContext) {
    if !crate::fast::layers::COMPILED {
        return;
    }
    for clipped in [false, true] {
        let (_, cx) = cx.add_window_view(|_, _| Listed { clipped });
        cx.run_until_parked();
        let start = cx.update(|_, cx| cx.background_executor().now() - cx.synced_animation_epoch);
        let mut seconds = start.as_secs_f32();
        for _ in 0..5 {
            cx.simulate_event(ScrollEvent {
                position: point(px(20.), px(50.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-2.))),
                ..Default::default()
            });
            cx.executor().advance_clock(Duration::from_millis(500));
            seconds += 0.5;
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.advance_scene_animations(cx);
                let scene = &window.rendered_frame.scene;
                let (width, [sin, cos]) = turns(scene)[0];
                assert_eq!(width, 16. * window.scale_factor());
                let angle = seconds * FRAC_PI_2;
                assert!((sin - angle.sin()).abs() < 1e-4, "clipped: {clipped}");
                assert!((cos - angle.cos()).abs() < 1e-4, "clipped: {clipped}");
                check_centers(scene);
            });
        }
        cx.update(|window, _| {
            let mut layers = window.fast_layers.layers.values();
            assert!(layers.any(|layer| layer.rows.list && layer.record.is_some()));
        });
    }
}

/// Checks that every sprite `scene` draws turns about its own center.
pub(super) fn check_centers(scene: &Scene) {
    for sprite in &scene.monochrome_sprites {
        let center = sprite.bounds.center();
        let [[a, b], [c, d]] = sprite.transformation.rotation_scale;
        let [x, y] = sprite.transformation.translation;
        assert!((a * center.x.0 + b * center.y.0 + x - center.x.0).abs() < 1e-2);
        assert!((c * center.x.0 + d * center.y.0 + y - center.y.0).abs() < 1e-2);
    }
    for frame in &scene.layers.frames {
        if let Some(clip) = frame.content.scene() {
            check_centers(clip);
        }
    }
}
