//! `fast::pointer`: hover clears when the pointer leaves through the window edge.

use crate::{AppContext, InputEvent, InteractiveElement};
use crate::{
    Context, IntoElement, MouseMoveEvent, ParentElement, Render, Styled, TestAppContext, Window,
    div, point, px,
};

#[crate::test]
fn test_mouse_exited_on_window_edge_clears_hover(cx: &mut TestAppContext) {
    // A control flush with the window edge: the exit position (on the edge) is
    // still inside its bounds, so hit testing must ignore it after MouseExited.
    struct Controls;

    impl Render for Controls {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .id("close")
                    .size(px(40.))
                    .bg(crate::black())
                    .hover(|style| style.bg(crate::red())),
            )
        }
    }

    let window = cx.add_window(|_, _| Controls);
    let edge = point(px(10.), px(0.));
    let background = |window: &Window| {
        window
            .rendered_frame
            .scene
            .quads
            .first()
            .expect("close quad")
            .background
            .solid
    };

    cx.update_window(window.into(), |_, window, cx| {
        window.hovered.set(true);
        window.draw(cx).clear(cx);
        window.dispatch_event(
            MouseMoveEvent {
                position: edge,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.draw(cx).clear(cx);
        assert_eq!(background(window), crate::red());

        window.dispatch_event(
            crate::MouseExitEvent {
                position: edge,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.hovered.set(false);
        window.refresh();
        window.draw(cx).clear(cx);
        assert_eq!(background(window), crate::black());

        // Re-entering hovers again.
        window.hovered.set(true);
        window.dispatch_event(
            MouseMoveEvent {
                position: edge,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.draw(cx).clear(cx);
        assert_eq!(background(window), crate::red());
    })
    .expect("update window");
}

// gpui-kit#4072: the hover style clears when an overlay closes under a still pointer.
mod hover_style_after_overlay {
    use crate::prelude::FluentBuilder as _;
    use crate::{
        AnyWindowHandle, AppContext, Context, InteractiveElement, IntoElement, ParentElement,
        Pixels, Render, Styled, TestAppContext, Window, canvas, div, point, px,
    };
    use std::{cell::Cell, rc::Rc};

    struct HoverStyleOverlayTestView {
        overlay_open: bool,
        width: Rc<Cell<Pixels>>,
    }

    impl Render for HoverStyleOverlayTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let width = self.width.clone();
            div()
                .relative()
                .size_full()
                .child(
                    div()
                        .id("hover-style-row")
                        .absolute()
                        .top_0()
                        .left_0()
                        .size(px(10.))
                        .hover(|style| style.size(px(20.)))
                        .child(canvas(
                            move |bounds, _, _| width.set(bounds.size.width),
                            |_, _, _, _| {},
                        )),
                )
                .when(self.overlay_open, |root| {
                    root.child(div().absolute().top_0().left_0().size_full().occlude())
                })
        }
    }

    #[crate::test]
    fn hover_style_clears_after_overlay_closes_under_stationary_mouse(cx: &mut TestAppContext) {
        let width = Rc::new(Cell::new(px(0.)));
        let window = cx.add_window({
            let width = width.clone();
            move |_, _| HoverStyleOverlayTestView {
                overlay_open: true,
                width,
            }
        });
        let any_window = AnyWindowHandle::from(window);

        cx.update_window(any_window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_mouse_move(point(px(5.), px(5.)), cx);
        })
        .unwrap();
        assert_eq!(width.get(), px(10.));

        // The overlay closes with the pointer resting over the row: painted hovered, no mouse move.
        window
            .update(cx, |view, _, cx| {
                view.overlay_open = false;
                cx.notify();
            })
            .unwrap();
        cx.update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        // Layout ran against the previous hit test; draw once more, as any later redraw would.
        window.update(cx, |_, window, _| window.refresh()).unwrap();
        cx.update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert_eq!(width.get(), px(20.));

        // The first move already lands outside the row.
        cx.update_window(any_window, |_, window, cx| {
            window.simulate_mouse_move(point(px(50.), px(50.)), cx);
        })
        .unwrap();
        assert_eq!(width.get(), px(10.));

        // Entering and leaving again still works.
        cx.update_window(any_window, |_, window, cx| {
            window.simulate_mouse_move(point(px(5.), px(5.)), cx);
        })
        .unwrap();
        assert_eq!(width.get(), px(20.));
        cx.update_window(any_window, |_, window, cx| {
            window.simulate_mouse_move(point(px(50.), px(50.)), cx);
        })
        .unwrap();
        assert_eq!(width.get(), px(10.));
    }
}

// gpui-kit#3552: `group_hover` and `hover` styles clear when the pointer leaves
// the window straight from inside the group, with no mouse move outside it.
mod hover_style_after_window_exit {
    use crate::{
        AnyWindowHandle, AppContext, Context, InputEvent, InteractiveElement, IntoElement,
        MouseExitEvent, ParentElement, Pixels, Render, Styled, TestAppContext, Window, canvas, div,
        point, px,
    };
    use std::{cell::Cell, rc::Rc};

    struct GroupHoverView {
        group_width: Rc<Cell<Pixels>>,
        hover_width: Rc<Cell<Pixels>>,
    }

    impl Render for GroupHoverView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let group_width = self.group_width.clone();
            let hover_width = self.hover_width.clone();
            div().size_full().child(
                div()
                    .id("viewport")
                    .group("viewport")
                    .relative()
                    .size(px(50.))
                    .child(
                        div()
                            .id("group-target")
                            .absolute()
                            .size(px(10.))
                            .group_hover("viewport", |style| style.size(px(20.)))
                            .child(canvas(
                                move |bounds, _, _| group_width.set(bounds.size.width),
                                |_, _, _, _| {},
                            )),
                    )
                    .child(
                        div()
                            .id("hover-target")
                            .absolute()
                            .top(px(30.))
                            .size(px(10.))
                            .hover(|style| style.size(px(20.)))
                            .child(canvas(
                                move |bounds, _, _| hover_width.set(bounds.size.width),
                                |_, _, _, _| {},
                            )),
                    ),
            )
        }
    }

    #[crate::test]
    fn mouse_exit_clears_group_hover_and_hover(cx: &mut TestAppContext) {
        let group_width = Rc::new(Cell::new(px(0.)));
        let hover_width = Rc::new(Cell::new(px(0.)));
        let window = cx.add_window({
            let group_width = group_width.clone();
            let hover_width = hover_width.clone();
            move |_, _| GroupHoverView {
                group_width,
                hover_width,
            }
        });
        let window = AnyWindowHandle::from(window);
        let inside = point(px(5.), px(35.));

        // Each update ends with an effect flush, which redraws the window only when a view was
        // notified, like a platform frame would. The pointer starts outside the group, which
        // covers the origin it would otherwise rest on.
        cx.update_window(window, |_, window, cx| {
            window.hovered.set(true);
            window.simulate_mouse_move(point(px(90.), px(90.)), cx);
            window.draw(cx).clear(cx);
        })
        .unwrap();
        assert_eq!(group_width.get(), px(10.));
        assert_eq!(hover_width.get(), px(10.));

        cx.update_window(window, |_, window, cx| {
            window.simulate_mouse_move(inside, cx);
        })
        .unwrap();
        assert_eq!(group_width.get(), px(20.));
        assert_eq!(hover_width.get(), px(20.));

        // No refresh: the exit itself has to redraw the styles.
        cx.update_window(window, |_, window, cx| {
            window.hovered.set(false);
            window.dispatch_event(
                MouseExitEvent {
                    position: inside,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        assert_eq!(group_width.get(), px(10.));
        assert_eq!(hover_width.get(), px(10.));
    }
}

// An element is laid out by the hover of the frame before, so a frame its hover changes in is
// followed by one that corrects it. A retained view must not keep the frame in between.
mod laid_out_by_last_hover {
    use crate::prelude::FluentBuilder as _;
    use crate::{
        AnyWindowHandle, AppContext, Bounds, Context, Entity, Hsla, InputEvent, InteractiveElement,
        IntoElement, KeyDownEvent, Keystroke, ParentElement, Pixels, Render, Styled,
        TestAppContext, Window, black, blue, canvas, div, point, px, red,
    };
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Style {
        Text,
        Size,
        ClippedBorder,
        GroupText,
        PaintOnly,
    }

    /// How the content of the row was last placed.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    struct Seen {
        color: Hsla,
        width: Pixels,
        mask: Bounds<Pixels>,
    }

    struct Row {
        style: Style,
        seen: Rc<Cell<Seen>>,
        renders: Rc<Cell<usize>>,
    }

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let (style, seen) = (self.style, self.seen.clone());
            div().group("row").size(px(50.)).child(
                div()
                    .id("row")
                    .size(px(20.))
                    .text_color(black())
                    .map(|row| match style {
                        Style::Text => row.hover(|style| style.text_color(red())),
                        Style::Size => row.hover(|style| style.size(px(30.))),
                        Style::ClippedBorder => row
                            .overflow_hidden()
                            .border_4()
                            .hover(|style| style.border_color(red())),
                        Style::GroupText => row.group_hover("row", |style| style.text_color(red())),
                        Style::PaintOnly => row
                            .border_4()
                            .hover(|style| style.bg(blue()).border_color(red()).rounded_md()),
                    })
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                seen.set(Seen {
                                    color: window.text_style().color,
                                    width: bounds.size.width,
                                    mask: window.content_mask().bounds,
                                })
                            },
                            |_, _, _, _| {},
                        )
                        .size_full(),
                    ),
            )
        }
    }

    struct Root {
        row: Entity<Row>,
        overlay: bool,
    }

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .size_full()
                .child(self.row.clone())
                .when(self.overlay, |root| {
                    root.child(div().absolute().top_0().left_0().size_full().occlude())
                })
        }
    }

    struct Scene {
        window: AnyWindowHandle,
        root: Entity<Root>,
        seen: Rc<Cell<Seen>>,
        renders: Rc<Cell<usize>>,
    }

    impl Scene {
        fn new(style: Style, overlay: bool, cx: &mut TestAppContext) -> Self {
            let seen = Rc::new(Cell::new(Seen::default()));
            let renders = Rc::new(Cell::new(0));
            let window = cx.add_window(|_, cx| Root {
                row: cx.new(|_| Row {
                    style,
                    seen: seen.clone(),
                    renders: renders.clone(),
                }),
                overlay,
            });
            let scene = Scene {
                root: window.root(cx).unwrap(),
                window: window.into(),
                seen,
                renders,
            };
            scene.move_to(90., cx);
            scene
        }

        fn move_to(&self, position: f32, cx: &mut TestAppContext) {
            cx.update_window(self.window, |_, window, cx| {
                window.simulate_mouse_move(point(px(position), px(position)), cx);
            })
            .unwrap();
        }

        /// Types a key, which hides the hover.
        fn press_key(&self, cx: &mut TestAppContext) {
            cx.update_window(self.window, |_, window, cx| {
                let event = KeyDownEvent {
                    keystroke: Keystroke::parse("a").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                window.dispatch_event(event.to_platform_input(), cx);
            })
            .unwrap();
        }

        /// Draws a frame only the view around the row was notified for.
        fn draw(&self, cx: &mut TestAppContext) {
            self.root.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        }
    }

    #[crate::test]
    fn hover_hidden_by_a_key_leaves_no_trace(cx: &mut TestAppContext) {
        let mut stale = Vec::new();
        for style in [
            Style::Text,
            Style::Size,
            Style::ClippedBorder,
            Style::GroupText,
        ] {
            let scene = Scene::new(style, false, cx);
            let unhovered = scene.seen.get();
            scene.move_to(10., cx);
            scene.draw(cx);
            // `group_hover` is prepainted by the group of this frame, which nothing has hit yet.
            if style != Style::GroupText {
                assert_ne!(scene.seen.get(), unhovered);
            }

            scene.press_key(cx);
            scene.draw(cx);
            scene.draw(cx);
            if scene.seen.get() != unhovered {
                stale.push(style);
            }

            // Settled: the row is drawn from the last frame again.
            let renders = scene.renders.get();
            scene.draw(cx);
            assert_eq!(scene.renders.get(), renders);
        }
        assert_eq!(stale, []);
    }

    #[crate::test]
    fn mouse_move_corrects_a_row_an_overlay_uncovered(cx: &mut TestAppContext) {
        let scene = Scene::new(Style::Text, true, cx);
        scene.move_to(10., cx);
        scene.root.update(cx, |root, cx| {
            root.overlay = false;
            root.row.update(cx, |_, cx| cx.notify());
            cx.notify();
        });
        cx.run_until_parked();
        // Painted hovered, with the text of the frame before.
        assert_eq!(scene.seen.get().color, black());

        scene.move_to(11., cx);
        assert_eq!(scene.seen.get().color, red());
        let renders = scene.renders.get();
        scene.move_to(12., cx);
        scene.move_to(13., cx);
        assert_eq!(scene.renders.get(), renders);
    }

    #[crate::test]
    fn hover_that_only_paints_builds_no_extra_frame(cx: &mut TestAppContext) {
        let scene = Scene::new(Style::PaintOnly, false, cx);
        scene.move_to(10., cx);
        scene.press_key(cx);
        scene.draw(cx);
        let renders = scene.renders.get();
        scene.draw(cx);
        assert_eq!(scene.renders.get(), renders);
    }
}
