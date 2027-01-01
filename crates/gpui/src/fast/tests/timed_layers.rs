//! Tests of timed transformations in content drawn from a copy: the layer of
//! a scrolled `div`, the rows a scrolled list keeps, popups shown beyond the
//! window and scenes replayed for another surface.

use std::{f32::consts::FRAC_PI_2, time::Duration};

use crate::{
    AnyView, AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, MonochromeSprite, ParentElement as _, Render, Scene, ScrollDelta,
    ScrollEvent, StatefulInteractiveElement as _, StyleRefinement, Styled as _, TestAppContext,
    TimedTransformation, Transformation, VisualTestContext, Window, anchored, blue, deferred, div,
    fast::beyond_window::test_host::with_host, green, list, point, px, red, size, svg,
    uniform_list, white,
};

use super::timed_clips::{SQUARE_SVG, check, check_centers, spinner, still};

#[derive(Clone)]
enum Content {
    /// Among sprites that stay still, one spinner that turns under a box.
    Div,
    /// The same, with a rounded clip elsewhere in the window.
    DivBesideClip,
    /// In a view of its own, drawn again from last frame when it can be.
    View(Entity<Spinner>),
    /// In a rounded clip.
    Clip,
    UniformList,
    List(ListState),
}

struct Spinner;

impl Render for Spinner {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        spinner(18., 8)
    }
}

/// `content` in a container 100 px high that scrolls, under a spinner.
struct Scrolled(Content);

fn line() -> crate::Div {
    div().h(px(20.)).bg(red())
}

fn row(ix: usize) -> crate::Div {
    match ix {
        2 => line().child(spinner(18., 8)),
        3 => line().child(still(20.)),
        _ => line(),
    }
}

impl Render for Scrolled {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let page = div().size_full().bg(white()).child(spinner(16., 4));
        let scroll = || div().id("scrolled").size(px(100.)).overflow_y_scroll();
        let lines = || (0..40).map(|_| line().flex_none());
        match &self.0 {
            Content::Div | Content::DivBesideClip => page
                .child(
                    scroll()
                        .child(still(20.))
                        .child(
                            div().relative().h(px(30.)).child(spinner(18., 8)).child(
                                div()
                                    .absolute()
                                    .left(px(20.))
                                    .top(px(0.))
                                    .size(px(20.))
                                    .bg(green())
                                    .child(div().size(px(10.)).bg(blue())),
                            ),
                        )
                        .children(lines()),
                )
                .children(matches!(self.0, Content::DivBesideClip).then(|| {
                    div()
                        .size(px(20.))
                        .rounded(px(4.))
                        .overflow_hidden()
                        .child(line())
                })),
            Content::View(view) => {
                let mut style = StyleRefinement::default();
                style.size.width = Some(px(40.).into());
                style.size.height = Some(px(40.).into());
                page.child(
                    scroll()
                        .child(still(20.))
                        .child(AnyView::from(view.clone()).cached(style))
                        .children(lines()),
                )
            }
            Content::Clip => page.child(
                scroll()
                    .child(still(20.))
                    .child(
                        div()
                            .size(px(40.))
                            .rounded(px(8.))
                            .overflow_hidden()
                            .child(spinner(18., 8)),
                    )
                    .children(lines()),
            ),
            Content::UniformList => page.child(
                uniform_list("rows", 40, |range, _, _| range.map(row).collect::<Vec<_>>())
                    .size(px(100.)),
            ),
            Content::List(state) => page
                .child(list(state.clone(), |ix, _, _| row(ix).into_any_element()).size(px(100.))),
        }
    }
}

fn scroll(cx: &mut VisualTestContext, by: f32) {
    cx.simulate_event(ScrollEvent {
        position: point(px(20.), px(50.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-by))),
        ..Default::default()
    });
    cx.run_until_parked();
}

/// Whether the container holds a layer.
fn has_layer(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| {
        let mut layers = window.fast_layers.layers.values();
        layers.any(|layer| layer.record.is_some())
    })
}

/// Scrolls `content` until it has a layer and further, with frames in between
/// that only move sprites, checking where each one is turned to.
fn follow(cx: &mut TestAppContext, content: Content, keeps_layer: bool) {
    if !crate::fast::layers::COMPILED {
        return;
    }
    let (_, cx) = cx.add_window_view(|_, _| Scrolled(content));
    cx.run_until_parked();
    let start = cx.update(|_, cx| cx.background_executor().now() - cx.synced_animation_epoch);
    let mut seconds = start.as_secs_f32();
    let mut held_layer = false;
    let mut top = None;
    for scrolls in [true, true, true, false, false, true, true, false, true] {
        if scrolls {
            scroll(cx, 2.);
        }
        cx.executor().advance_clock(Duration::from_millis(500));
        seconds += 0.5;
        check(
            cx,
            seconds,
            &[(16., Some(4.)), (18., Some(8.)), (20., None)],
        );
        cx.update(|window, _| {
            let scale = window.scale_factor();
            let scene = &window.rendered_frame.scene;
            check_centers(scene);
            // The one in the container scrolls with it.
            if let Some(sprite) = scene
                .monochrome_sprites
                .iter()
                .find(|sprite| sprite.bounds.size.width.0 == 18. * scale)
            {
                let now = sprite.bounds.origin.y.0;
                if let Some(before) = top.replace(now) {
                    let moved = if scrolls { 2. * scale } else { 0. };
                    assert_eq!(now, before - moved);
                }
            }
        });
        held_layer |= has_layer(cx);
    }
    assert!(held_layer, "the container never got a layer");
    assert_eq!(has_layer(cx), keeps_layer);
}

#[crate::test]
fn a_spinner_moves_in_a_scrolled_div(cx: &mut TestAppContext) {
    follow(cx, Content::Div, true);
}

#[crate::test]
fn a_spinner_moves_in_a_cached_view_in_a_scrolled_div(cx: &mut TestAppContext) {
    let view = cx.new(|_| Spinner);
    follow(cx, Content::View(view), true);
}

#[crate::test]
fn a_spinner_moves_in_a_rounded_clip_in_a_scrolled_div(cx: &mut TestAppContext) {
    follow(cx, Content::Clip, false);
}

#[crate::test]
fn a_spinner_moves_in_a_scrolled_uniform_list(cx: &mut TestAppContext) {
    follow(cx, Content::UniformList, true);
}

#[crate::test]
fn a_spinner_moves_in_a_scrolled_list(cx: &mut TestAppContext) {
    let state = ListState::new(40, ListAlignment::Top, px(100.));
    follow(cx, Content::List(state), true);
}

/// What a spinner turns under is drawn over it still, with the tiles below
/// both, though the box only touches the spinner once it has turned.
#[crate::test]
fn a_box_over_a_spinner_in_a_layer_stays_over_it(cx: &mut TestAppContext) {
    box_stays_over_spinner(cx, Content::Div);
}

#[crate::test]
fn a_box_over_a_spinner_in_a_layer_stays_over_it_beside_a_clip(cx: &mut TestAppContext) {
    box_stays_over_spinner(cx, Content::DivBesideClip);
}

fn box_stays_over_spinner(cx: &mut TestAppContext, content: Content) {
    if !crate::fast::layers::COMPILED {
        return;
    }
    let (_, cx) = cx.add_window_view(|_, _| Scrolled(content));
    cx.run_until_parked();
    for _ in 0..4 {
        scroll(cx, 2.);
    }
    assert!(has_layer(cx));
    cx.update(|window, _| {
        let scene = &window.rendered_frame.scene;
        let width = 18. * window.scale_factor();
        let sprite = scene
            .monochrome_sprites
            .iter()
            .find(|sprite| sprite.bounds.size.width.0 == width)
            .expect("the spinner is drawn into the frame");
        let over = scene
            .quads
            .iter()
            .find(|quad| quad.background.solid == blue())
            .expect("so is the box over it");
        assert!(over.bounds.origin.x > sprite.bounds.bottom_right().x);
        assert!(over.order > sprite.order);
    });
}

/// A spinner in a popup shown beyond the window.
struct Popup;

impl Render for Popup {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let popup = anchored()
            .position(point(px(20.), px(20.)))
            .child(div().size(px(60.)).bg(white()).child(spinner(18., 4)));
        div()
            .size_full()
            .child(deferred(popup).beyond_window().with_priority(1))
    }
}

/// Checks that `sprite` is turned about its own center as far as `seconds`
/// take one that turns once in 4 s.
#[track_caller]
fn check_turn(sprite: &MonochromeSprite, seconds: f32) {
    let [[cos, _], [sin, _]] = sprite.transformation.rotation_scale;
    let angle = seconds * FRAC_PI_2;
    assert!(
        (sin - angle.sin()).abs() < 1e-4 && (cos - angle.cos()).abs() < 1e-4,
        "at {seconds} s: {sin}, {cos}"
    );
    let mut scene = Scene::default();
    scene.monochrome_sprites.push(*sprite);
    check_centers(&scene);
}

#[crate::test]
fn a_spinner_moves_in_a_popup_beyond_the_window(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|window, _| {
        window.simulate_popup_room(Some(Bounds::new(
            point(px(-500.), px(-500.)),
            size(px(4000.), px(4000.)),
        )));
        Popup
    });
    cx.run_until_parked();
    let start = cx.update(|_, cx| cx.background_executor().now() - cx.synced_animation_epoch);
    let mut seconds = start.as_secs_f32();
    for redraw in [false, false, true, false] {
        cx.executor().advance_clock(Duration::from_millis(500));
        seconds += 0.5;
        if redraw {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        }
        let sprites = cx.update(|window, cx| {
            window.advance_scene_animations(cx);
            crate::fast::composition::present(window);
            with_host(window, |host| {
                host.sprites.values().flatten().copied().collect::<Vec<_>>()
            })
        });
        assert_eq!(sprites.len(), 1);
        check_turn(&sprites[0], seconds);
    }
}

#[crate::test]
fn a_scene_replayed_for_another_surface_has_spinners_as_they_are_now(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| Spinning);
    cx.run_until_parked();
    let start = cx.update(|_, cx| cx.background_executor().now() - cx.synced_animation_epoch);
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.update(|window, cx| {
        window.advance_scene_animations(cx);
        let scene = &window.rendered_frame.scene;
        let mut replayed = Scene::default();
        replayed.replay_balanced(0..scene.len(), scene).unwrap();
        replayed.finish();
        check_turn(&replayed.monochrome_sprites[0], start.as_secs_f32() + 0.5);
    });
}

struct Spinning;

impl Render for Spinning {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        spinner(16., 4)
    }
}

/// A spinner this far left of where its container starts to show things.
struct Beside(f32);

impl Render for Beside {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let spinner = div().absolute().left(px(-16. - self.0)).top(px(20.));
        div()
            .relative()
            .size(px(100.))
            .overflow_hidden()
            .child(spinner.child(self::spinner(16., 4)))
    }
}

/// Its corners stick out 3.3 px further as it turns.
#[crate::test]
fn a_spinner_is_drawn_if_only_its_corners_turn_into_view(cx: &mut TestAppContext) {
    for (gap, drawn) in [(1., 1), (3., 1), (8., 0), (60., 0)] {
        let (_, cx) = cx.add_window_view(|_, _| Beside(gap));
        cx.run_until_parked();
        cx.update(|window, _| {
            let sprites = &window.rendered_frame.scene.monochrome_sprites;
            assert_eq!(sprites.len(), drawn, "{gap} px out of view");
        });
    }
}

/// A list with an SVG in its third row that slides from out of view on one
/// side to out of view on the other.
struct Sliding;

impl Render for Sliding {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let row = |ix| {
            let at = |x: f32| Transformation::translate(point(px(x), px(0.)));
            let slide = TimedTransformation::new(Duration::from_secs(4))
                .from(at(-60.))
                .to(at(60.));
            let slider = svg()
                .data(SQUARE_SVG)
                .size(px(18.))
                .text_color(red())
                .with_timed_transformation(slide);
            let track = div().w(px(40.)).h(px(20.)).overflow_hidden();
            line().children((ix == 2).then(|| track.child(slider)))
        };
        let rows = uniform_list("rows", 40, move |range, _, _| {
            range.map(row).collect::<Vec<_>>()
        });
        div().size_full().bg(white()).child(rows.size(px(100.)))
    }
}

#[crate::test]
fn a_list_keeps_a_sprite_that_slides_into_view(cx: &mut TestAppContext) {
    if !crate::fast::layers::COMPILED {
        return;
    }
    let (_, cx) = cx.add_window_view(|_, _| Sliding);
    cx.run_until_parked();
    for _ in 0..6 {
        cx.update(|window, _| {
            let scene = &window.rendered_frame.scene;
            assert_eq!(scene.monochrome_sprites.len(), 1);
            assert_eq!(scene.animations.len(), 1);
        });
        scroll(cx, 2.);
    }
    assert!(has_layer(cx));
}
