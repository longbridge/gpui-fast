//! Tests of which views a move of the focus, or a change of the input
//! modality, draws again. See [`crate::fast::focus`] and
//! [`crate::fast::input_modality`].

use std::{cell::Cell, rc::Rc};

use rand::{Rng as _, SeedableRng as _, rngs::StdRng};

use crate::{
    AnyView, AppContext as _, Context, Entity, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, Keystroke, Modifiers, MouseMoveEvent, ParentElement as _,
    PlatformInput, Render, ScrollDelta, ScrollEvent, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, TestAppContext, VisualTestContext, Window, black, blue, div,
    green, point, prelude::FluentBuilder as _, px, red, white, yellow,
};

crate::actions!(focus_test, [Act]);

/// What a pane's `render` asks the window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asks {
    Nothing,
    IsFocused,
    ContainsFocused,
    Focused,
    Keyboard,
    ContextStack,
}

const ASKS: [Asks; 6] = [
    Asks::Nothing,
    Asks::IsFocused,
    Asks::ContainsFocused,
    Asks::Focused,
    Asks::Keyboard,
    Asks::ContextStack,
];

struct Pane {
    focus: FocusHandle,
    asks: Asks,
    /// Tracks the handle with an element that has focus and hover styles.
    styled: bool,
    renders: Rc<Cell<usize>>,
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let lit = match self.asks {
            Asks::Nothing => false,
            Asks::IsFocused => self.focus.is_focused(window),
            Asks::ContainsFocused => self.focus.contains_focused(window, cx),
            Asks::Focused => window.focused(cx).is_some(),
            Asks::Keyboard => window.last_input_was_keyboard(),
            Asks::ContextStack => {
                self.focus.is_rendered(window) && window.context_stack().len() > 1
            }
        };
        div()
            .size_full()
            .bg(if lit { white() } else { black() })
            .child(
                div()
                    .id("content")
                    .h(px(10.))
                    .w_full()
                    .bg(yellow())
                    .when(self.styled, |this| {
                        this.key_context("Pane")
                            .track_focus(&self.focus)
                            .focus(|style| style.bg(red()))
                            .focus_visible(|style| style.border_1().border_color(green()))
                            .hover(|style| style.text_color(blue()).bg(blue()))
                    }),
            )
    }
}

struct Root {
    panes: Vec<Entity<Pane>>,
    cached: bool,
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(self.panes.iter().map(|pane| {
                let pane = AnyView::from(pane.clone());
                div().h(px(20.)).w_full().child(if self.cached {
                    pane.cached(StyleRefinement::default().size_full())
                        .into_any_element()
                } else {
                    pane.into_any_element()
                })
            }))
    }
}

struct Panes<'a> {
    cx: &'a mut VisualTestContext,
    panes: Vec<(FocusHandle, Rc<Cell<usize>>)>,
}

impl<'a> Panes<'a> {
    fn open(cx: &'a mut TestAppContext, cached: bool, panes: &[(Asks, bool)]) -> Self {
        let made = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view(|_, cx| Root {
            cached,
            panes: panes
                .iter()
                .map(|&(asks, styled)| {
                    let focus = cx.focus_handle();
                    let renders = Rc::new(Cell::new(0));
                    made.borrow_mut().push((focus.clone(), renders.clone()));
                    cx.new(|_| Pane {
                        focus,
                        asks,
                        styled,
                        renders,
                    })
                })
                .collect(),
        });
        let panes = made.take();
        let mut this = Panes { cx, panes };
        this.mouse(200.);
        this
    }

    /// Which panes `act` rendered again.
    fn rendered(&mut self, act: impl FnOnce(&mut Self)) -> Vec<usize> {
        for (_, renders) in &self.panes {
            renders.set(0);
        }
        act(self);
        self.cx.run_until_parked();
        (0..self.panes.len())
            .filter(|ix| self.panes[*ix].1.get() > 0)
            .collect()
    }

    fn focus(&mut self, ix: Option<usize>) {
        let handle = ix.map(|ix| self.panes[ix].0.clone());
        self.cx.update(|window, cx| match handle {
            Some(handle) => window.focus(&handle, cx),
            None => window.blur(cx),
        });
        self.cx.run_until_parked();
    }

    fn mouse(&mut self, y: f32) {
        self.input(PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(5.), px(y)),
            pressed_button: None,
            modifiers: Modifiers::default(),
        }));
    }

    fn key(&mut self) {
        self.input(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke::parse("a").unwrap(),
            is_held: false,
            prefer_character_input: false,
        }));
    }

    fn input(&mut self, input: PlatformInput) {
        self.cx
            .update(|window, cx| window.dispatch_event(input, cx));
        self.cx.run_until_parked();
    }

    /// The fill and border of every quad of the last frame.
    fn quads(&mut self) -> Vec<(crate::Bounds<crate::ScaledPixels>, Hsla, Hsla)> {
        self.cx.update(|window, _| {
            window
                .rendered_frame
                .scene
                .quads
                .iter()
                .map(|quad| (quad.bounds, quad.background.solid, quad.border_color))
                .collect()
        })
    }
}

#[test]
fn a_view_that_asks_nothing_is_not_drawn_again() {
    for cached in [true, false] {
        let mut cx = TestAppContext::single();
        let mut panes = Panes::open(&mut cx, cached, &[(Asks::Nothing, false); 2]);
        assert!(panes.rendered(|panes| panes.focus(Some(0))).is_empty());
        assert!(panes.rendered(|panes| panes.focus(Some(1))).is_empty());
        assert!(panes.rendered(Panes::key).is_empty());
        assert!(panes.rendered(|panes| panes.mouse(210.)).is_empty());
        assert!(panes.rendered(|panes| panes.focus(None)).is_empty());
    }
}

#[test]
fn only_the_views_the_focus_leaves_and_enters_are_drawn_again() {
    for cached in [true, false] {
        for pane in [(Asks::IsFocused, false), (Asks::Nothing, true)] {
            let mut cx = TestAppContext::single();
            let mut panes = Panes::open(&mut cx, cached, &[pane; 4]);
            assert_eq!(panes.rendered(|panes| panes.focus(Some(1))), [1]);
            assert_eq!(panes.rendered(|panes| panes.focus(Some(2))), [1, 2]);
            assert_eq!(panes.rendered(|panes| panes.focus(None)), [2]);
        }
    }
}

#[test]
fn views_that_ask_where_the_focus_is_are_drawn_again_for_any_move() {
    let mut cx = TestAppContext::single();
    let mut panes = Panes::open(
        &mut cx,
        true,
        &[
            (Asks::ContainsFocused, true),
            (Asks::Focused, false),
            (Asks::ContextStack, true),
            (Asks::Keyboard, false),
            (Asks::Nothing, true),
        ],
    );
    assert_eq!(panes.rendered(|panes| panes.focus(Some(4))), [0, 1, 2, 4]);
}

#[test]
fn a_change_of_modality_draws_only_what_it_shows_or_hides() {
    for cached in [true, false] {
        let mut cx = TestAppContext::single();
        let mut panes = Panes::open(
            &mut cx,
            cached,
            &[
                (Asks::Nothing, true),
                (Asks::Nothing, true),
                (Asks::Keyboard, false),
                (Asks::Nothing, true),
                (Asks::Nothing, false),
            ],
        );
        panes.focus(Some(0));
        // Over the styled element of the second pane.
        panes.mouse(25.);
        let hovering = panes.quads();
        assert!(hovering.iter().any(|(_, fill, _)| *fill == blue()));

        // The focus ring shows, the hover hides.
        assert_eq!(panes.rendered(Panes::key), [0, 1, 2]);
        let typing = panes.quads();
        assert!(typing.iter().any(|(_, _, border)| *border == green()));
        assert!(!typing.iter().any(|(_, fill, _)| *fill == blue()));
        assert!(panes.rendered(Panes::key).is_empty());

        assert_eq!(panes.rendered(|panes| panes.mouse(26.)), [0, 1, 2]);
        assert_eq!(panes.quads(), hovering);
    }
}

/// A frame the focus moved in the middle of holds elements drawn for either
/// focus; the next move draws all of them again.
#[test]
fn a_move_in_the_middle_of_a_frame_is_caught_up_with() {
    struct Mover {
        to: Rc<Cell<Option<FocusHandle>>>,
        first: FocusHandle,
        second: FocusHandle,
        third: FocusHandle,
    }
    impl Render for Mover {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let to = self.to.clone();
            let pane = |handle: &FocusHandle| {
                div()
                    .size(px(10.))
                    .bg(yellow())
                    .track_focus(handle)
                    .focus(|style| style.bg(red()))
            };
            div()
                .child(pane(&self.first))
                .child(crate::canvas(
                    move |_, window, cx| {
                        if let Some(handle) = to.take() {
                            window.focus(&handle, cx);
                        }
                    },
                    |_, _, _, _| {},
                ))
                .child(pane(&self.second))
                .child(pane(&self.third))
        }
    }

    let mut cx = TestAppContext::single();
    let to = Rc::new(Cell::new(None));
    let (view, cx) = cx.add_window_view(|window, cx| {
        let this = Mover {
            to: to.clone(),
            first: cx.focus_handle(),
            second: cx.focus_handle(),
            third: cx.focus_handle(),
        };
        window.focus(&this.first, cx);
        this
    });
    cx.run_until_parked();
    let (second, third) = view.read_with(cx, |view, _| (view.second.clone(), view.third.clone()));
    to.set(Some(second));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    cx.update(|window, cx| window.focus(&third, cx));
    cx.run_until_parked();
    let fills = cx.update(|window, _| {
        let quads = window.rendered_frame.scene.quads.iter();
        quads.map(|quad| quad.background.solid).collect::<Vec<_>>()
    });
    assert_eq!(fills, [yellow(), yellow(), red()]);
}

/// Through a random history of input and moves of the focus, every frame is
/// the one the window draws from scratch.
#[test]
fn frames_match_frames_drawn_from_scratch() {
    for seed in 0..40 {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut cx = TestAppContext::single();
        let kinds: Vec<_> = (0..8)
            .map(|_| (ASKS[rng.random_range(0..ASKS.len())], rng.random_bool(0.6)))
            .collect();
        let mut panes = Panes::open(&mut cx, seed % 2 == 0, &kinds);
        for step in 0..30 {
            match rng.random_range(0..6) {
                0 | 1 => panes.focus(Some(rng.random_range(0..8))),
                2 => panes.focus(None),
                3 => panes.key(),
                _ => panes.mouse(rng.random_range(0..180) as f32),
            }
            let drawn = panes.quads();
            panes.cx.update(|window, _| window.refresh());
            panes.cx.run_until_parked();
            assert_eq!(
                drawn,
                panes.quads(),
                "seed {seed}, step {step}, panes {kinds:?}"
            );
        }
    }
}

/// Handles that were released, and views no longer drawn, are forgotten.
#[test]
fn released_handles_are_forgotten() {
    struct Rows(Vec<FocusHandle>);
    impl Render for Rows {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().children(
                self.0
                    .iter()
                    .map(|row| div().when(row.is_focused(window), |row| row.bg(red()))),
            )
        }
    }

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_, _| Rows(Vec::new()));
    for _ in 0..100 {
        view.update(cx, |view, cx| {
            view.0 = (0..50).map(|_| cx.focus_handle()).collect();
            cx.notify();
        });
        cx.run_until_parked();
    }
    let noted = cx.update(|window, _| crate::fast::focus::noted(window));
    assert!(noted < 400, "{noted} views noted for 50 handles in use");
}

/// A scroll container keeps its content in a layer between frames, which a
/// view drawn again would composite as it was.
#[test]
fn a_move_inside_a_scroll_layer_is_drawn() {
    struct Scroller(Vec<FocusHandle>);
    impl Render for Scroller {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("scroller")
                .size_full()
                .bg(black())
                .overflow_y_scroll()
                .children(self.0.iter().enumerate().map(|(ix, row)| {
                    div()
                        .id(ix)
                        .h(px(40.))
                        .w_full()
                        .bg(yellow())
                        .track_focus(row)
                        .focus(|style| style.bg(red()))
                        .hover(|style| style.bg(blue()))
                }))
        }
    }

    if !crate::fast::layers::COMPILED {
        return;
    }
    let mut cx = TestAppContext::single();
    let (view, cx) =
        cx.add_window_view(|_, cx| Scroller((0..200).map(|_| cx.focus_handle()).collect()));
    let rows = view.read_with(cx, |view, _| view.0.clone());
    let fills = |cx: &mut VisualTestContext| -> Vec<Hsla> {
        cx.update(|window, _| {
            let quads = window.rendered_frame.scene.quads.iter();
            quads.map(|quad| quad.background.solid).collect()
        })
    };
    for _ in 0..6 {
        cx.simulate_event(ScrollEvent {
            position: point(px(20.), px(20.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-10.))),
            ..Default::default()
        });
        cx.run_until_parked();
    }
    assert!(cx.update(|window, _| !window.fast_layers.layers.is_empty()));
    for ix in [3, 4, 6, 5] {
        cx.update(|window, cx| window.focus(&rows[ix], cx));
        cx.run_until_parked();
        let drawn = fills(cx);
        assert_eq!(drawn.iter().filter(|fill| **fill == red()).count(), 1);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(drawn, fills(cx), "row {ix}");
    }
}

/// `Window::draw` does not draw again for what a focus-lost listener focused;
/// the next change of modality does.
#[test]
fn a_focus_given_by_a_focus_lost_listener_is_caught_up_with() {
    struct Fallback {
        first: Option<FocusHandle>,
        second: FocusHandle,
        _lost: crate::Subscription,
    }
    impl Render for Fallback {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .children(
                    self.first
                        .as_ref()
                        .map(|first| div().size(px(10.)).track_focus(first)),
                )
                .child(
                    div()
                        .size(px(10.))
                        .bg(yellow())
                        .track_focus(&self.second)
                        .focus(|style| style.bg(red())),
                )
        }
    }

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let first = cx.focus_handle();
        window.focus(&first, cx);
        Fallback {
            first: Some(first),
            second: cx.focus_handle(),
            _lost: cx.on_focus_lost(window, |this: &mut Fallback, window, cx| {
                window.focus(&this.second.clone(), cx);
            }),
        }
    });
    cx.run_until_parked();
    let first = view.update(cx, |view, cx| {
        cx.notify();
        view.first.take()
    });
    cx.run_until_parked();
    drop(first);
    cx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("a").unwrap(),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
    });
    cx.run_until_parked();
    let drawn = cx.update(|window, _| {
        let quads = &window.rendered_frame.scene.quads;
        quads.last().map(|quad| quad.background.solid)
    });
    assert_eq!(drawn, Some(red()));
}

/// Many views asking about one handle refresh the window rather than being
/// kept one by one.
#[test]
fn a_handle_many_views_ask_about_draws_all_of_them() {
    struct Row(FocusHandle, Rc<Cell<usize>>);
    impl Render for Row {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.1.set(self.1.get() + 1);
            let focused = self.0.is_focused(window);
            div()
                .size(px(10.))
                .bg(if focused { red() } else { yellow() })
        }
    }
    struct Rows(Vec<Entity<Row>>);
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().children(self.0.iter().cloned())
        }
    }

    let mut cx = TestAppContext::single();
    let renders = Rc::new(Cell::new(0));
    let (view, cx) = cx.add_window_view(|_, cx| {
        let handle = cx.focus_handle();
        Rows(
            (0..20)
                .map(|_| cx.new(|_| Row(handle.clone(), renders.clone())))
                .collect(),
        )
    });
    cx.run_until_parked();
    let handle = view.read_with(cx, |view, cx| view.0[0].read(cx).0.clone());
    renders.set(0);
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.run_until_parked();
    assert_eq!(renders.get(), 20);
    let noted = cx.update(|window, _| crate::fast::focus::noted(window));
    assert!(noted <= 8, "{noted} views noted");

    // With one of them left, the move that draws the window again is the last.
    let bystander = view.update(cx, |view, cx| {
        view.0.truncate(1);
        let row = cx.new(|cx| Row(cx.focus_handle(), Rc::new(Cell::new(0))));
        view.0.push(row.clone());
        cx.notify();
        row.read(cx).1.clone()
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    bystander.set(0);
    renders.set(0);
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.run_until_parked();
    assert_eq!((renders.get(), bystander.get()), (1, 0));
}

/// A move of the focus that nearly every view asked about refreshes the window,
/// which costs less than fitting each of them into the last frame. One that
/// fewer asked about keeps the others.
#[test]
fn a_move_nearly_every_view_asked_about_refreshes_the_window() {
    struct Row(FocusHandle, bool);
    impl Render for Row {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let focused = self.1 && self.0.contains_focused(window, cx);
            div()
                .track_focus(&self.0)
                .size(px(10.))
                .bg(if focused { red() } else { yellow() })
        }
    }
    struct Rows(Vec<Entity<Row>>, Rc<Cell<usize>>);
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.1.set(self.1.get() + 1);
            div().children(self.0.iter().cloned())
        }
    }

    for (asking, refreshed) in [(20, 1), (10, 0)] {
        let mut cx = TestAppContext::single();
        let renders = Rc::new(Cell::new(0));
        let (view, cx) = cx.add_window_view(|_, cx| {
            let row = |ix| cx.new(|cx| Row(cx.focus_handle(), ix < asking));
            Rows((0..20).map(row).collect(), renders.clone())
        });
        cx.run_until_parked();
        let handle = view.read_with(cx, |view, cx| view.0[3].read(cx).0.clone());
        renders.set(0);
        cx.update(|window, cx| window.focus(&handle, cx));
        cx.run_until_parked();
        // The view around the rows asked about nothing.
        assert_eq!(renders.get(), refreshed, "{asking} of 20 rows asked");
        let reds = cx.update(|window, _| {
            let quads = &window.rendered_frame.scene.quads;
            quads
                .iter()
                .filter(|quad| quad.background.solid == red())
                .count()
        });
        assert_eq!(reds, 1);
    }
}

/// Views that asked about a handle one after the other, each gone before the
/// next, do not add up to a handle many ask about.
#[test]
fn views_no_longer_drawn_do_not_make_a_handle_shared() {
    struct Row(FocusHandle, Rc<Cell<usize>>);
    impl Render for Row {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.1.set(self.1.get() + 1);
            let focused = self.0.is_focused(window);
            div()
                .size(px(10.))
                .bg(if focused { red() } else { yellow() })
        }
    }
    struct Rows(Vec<Entity<Row>>);
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().children(self.0.iter().cloned())
        }
    }

    let mut cx = TestAppContext::single();
    let bystander = Rc::new(Cell::new(0));
    let (view, cx) = cx.add_window_view(|_, cx| {
        let (shared, other) = (cx.focus_handle(), cx.focus_handle());
        Rows(vec![
            cx.new(|_| Row(shared, Rc::default())),
            cx.new(|_| Row(other, bystander.clone())),
        ])
    });
    let handle = view.read_with(cx, |view, cx| view.0[0].read(cx).0.clone());
    for _ in 0..40 {
        view.update(cx, |view, cx| {
            view.0[0] = cx.new(|_| Row(handle.clone(), Rc::default()));
            cx.notify();
        });
        cx.run_until_parked();
    }
    bystander.set(0);
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.run_until_parked();
    assert_eq!(bystander.get(), 0);
}

/// A view that asked about a handle, or for a binding, before either was drawn
/// learns of it with the next move of the focus, as when that refreshed the
/// window.
#[test]
fn what_was_not_drawn_yet_is_asked_about_again() {
    struct Asker(FocusHandle, Rc<Cell<bool>>);
    impl Render for Asker {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.1.set(window.is_action_available_in(&Act, &self.0, cx));
            div().size(px(10.))
        }
    }
    struct Target {
        handle: FocusHandle,
        shown: bool,
    }
    impl Render for Target {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size(px(10.)).when(self.shown, |this| {
                this.child(
                    div()
                        .size_full()
                        .track_focus(&self.handle)
                        .on_action(|_: &Act, _, _| {}),
                )
            })
        }
    }
    struct Both(Entity<Asker>, Entity<Target>);
    impl Render for Both {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(self.0.clone()).child(self.1.clone())
        }
    }

    let mut cx = TestAppContext::single();
    let available = Rc::new(Cell::new(false));
    let (view, cx) = cx.add_window_view(|_, cx| {
        let handle = cx.focus_handle();
        Both(
            cx.new(|_| Asker(handle.clone(), available.clone())),
            cx.new(|_| Target {
                handle,
                shown: false,
            }),
        )
    });
    cx.run_until_parked();
    let target = view.read_with(cx, |view, _| view.1.clone());
    target.update(cx, |target, cx| {
        target.shown = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(!available.get());
    let handle = target.read_with(cx, |target, _| target.handle.clone());
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.run_until_parked();
    assert!(available.get());
}

/// A view drawn in two places has one entry in the dispatch tree; the views
/// around both of them are drawn again.
#[test]
fn a_view_drawn_twice_is_drawn_again_in_both_places() {
    struct Shared(FocusHandle);
    impl Render for Shared {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let focused = self.0.is_focused(window);
            div()
                .size(px(10.))
                .bg(if focused { red() } else { yellow() })
        }
    }
    struct Holder(Entity<Shared>);
    impl Render for Holder {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size(px(20.)).child(self.0.clone())
        }
    }
    struct Holders(Entity<Holder>, Entity<Holder>);
    impl Render for Holders {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(self.0.clone()).child(self.1.clone())
        }
    }

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let shared = cx.new(|cx| Shared(cx.focus_handle()));
        let other = shared.clone();
        Holders(cx.new(|_| Holder(shared)), cx.new(|_| Holder(other)))
    });
    cx.run_until_parked();
    let handle = view.read_with(cx, |view, cx| view.0.read(cx).0.read(cx).0.clone());
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.run_until_parked();
    let fills = cx.update(|window, _| {
        let quads = window.rendered_frame.scene.quads.iter();
        quads.map(|quad| quad.background.solid).collect::<Vec<_>>()
    });
    assert_eq!(fills, [red(), red()]);
}

/// Keys that start a longer binding no longer show as pending once the focus
/// moves.
#[test]
fn pending_keys_are_asked_for_again() {
    struct Pending(FocusHandle, Rc<Cell<usize>>);
    impl Render for Pending {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let keys = window.pending_input_keystrokes().map_or(0, <[_]>::len);
            self.1.set(keys);
            div().size(px(10.))
        }
    }

    let mut cx = TestAppContext::single();
    cx.update(|cx| cx.bind_keys([crate::KeyBinding::new("a b", Act, None)]));
    let pending = Rc::new(Cell::new(0));
    let (view, cx) = cx.add_window_view(|_, cx| Pending(cx.focus_handle(), pending.clone()));
    cx.simulate_keystrokes("a");
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(pending.get(), 1);
    let handle = view.read_with(cx, |view, _| view.0.clone());
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.run_until_parked();
    assert_eq!(pending.get(), 0);
}

/// A hover read outside paint, of a hitbox of the last frame, is hidden by
/// typing like one an element painted, in whichever view it was read.
#[test]
fn a_hover_read_before_paint_is_hidden_by_typing() {
    #[derive(Clone, Copy, Debug)]
    enum At {
        Render,
        Prepaint,
        Deferred,
    }
    struct Reader {
        at: At,
        hitbox: Rc<Cell<Option<crate::HitboxId>>>,
        hovered: Rc<Cell<bool>>,
    }
    impl Render for Reader {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (at, hitbox, hovered) = (self.at, self.hitbox.clone(), self.hovered.clone());
            let read = move |window: &Window| {
                hovered.set(hitbox.get().is_some_and(|id| id.is_hovered(window)));
            };
            if matches!(at, At::Render) {
                read(window);
            }
            let hitbox = self.hitbox.clone();
            let reader = crate::canvas(
                move |bounds, window, _| {
                    if !matches!(at, At::Render) {
                        read(window);
                    }
                    let inserted = window.insert_hitbox(bounds, crate::HitboxBehavior::Normal);
                    hitbox.set(Some(inserted.id));
                },
                |_, _, _, _| {},
            )
            .size(px(20.));
            div().size(px(20.)).child(match at {
                At::Deferred => crate::deferred(reader).into_any_element(),
                _ => reader.into_any_element(),
            })
        }
    }
    struct Around {
        view: AnyView,
        cached: bool,
    }
    impl Render for Around {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let view = self.view.clone();
            div().size_full().child(if self.cached {
                view.cached(StyleRefinement::default().size_full())
                    .into_any_element()
            } else {
                view.into_any_element()
            })
        }
    }

    for at in [At::Render, At::Prepaint, At::Deferred] {
        // On its own, in a view, and in a cached view.
        for around in 0..3 {
            let mut cx = TestAppContext::single();
            let hovered = Rc::new(Cell::new(false));
            let reader = cx.new(|_| Reader {
                at,
                hitbox: Rc::default(),
                hovered: hovered.clone(),
            });
            let (_, cx) = cx.add_window_view(|_, cx| {
                let view = AnyView::from(reader.clone());
                let cached = around == 2;
                if around == 0 {
                    return Around { view, cached };
                }
                let inner = cx.new(|_| Around {
                    view,
                    cached: false,
                });
                Around {
                    view: inner.into(),
                    cached,
                }
            });
            cx.simulate_mouse_move(point(px(5.), px(5.)), None, Modifiers::default());
            reader.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            assert!(hovered.get(), "{at:?} {around}");
            cx.simulate_keystrokes("a");
            assert!(!hovered.get(), "{at:?} {around}");
            cx.simulate_mouse_move(point(px(6.), px(5.)), None, Modifiers::default());
            assert!(hovered.get(), "{at:?} {around}");
        }
    }
}
