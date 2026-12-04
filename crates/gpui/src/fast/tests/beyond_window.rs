//! Anchored elements shown beyond their window
//! ([`crate::Anchored::beyond_window`]) on the test platform's popup host.

use std::{cell::Cell, rc::Rc};

use crate::prelude::FluentBuilder as _;
use crate::{
    AnyWindowHandle, AppContext as _, Bounds, Context, DispatchPhase, Entity, FocusHandle, Hsla,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement,
    Pixels, PlatformInput, Render, StatefulInteractiveElement, Styled, TestAppContext, Window,
    anchored, canvas, deferred, div,
    fast::beyond_window::{bands::BAND_SHIFT, test_host::with_host},
    point, px, rgb, size,
};

const MENU: u32 = 0x00ff00;
const SUBMENU: u32 = 0x0000ff;
/// The menu's colour once it changes.
const MENU_AGAIN: u32 = 0x00fe00;

/// Where the menu's anchored element is in the window's tree.
#[derive(Clone, Copy, PartialEq)]
enum Placement {
    Deferred,
    /// Among the root's children, unclipped.
    Inline,
    /// Inside a `div` that clips it.
    Clipped,
}

#[derive(Clone, Copy, PartialEq)]
enum Nested {
    No,
    Inline,
    Deferred,
}

struct Menus {
    open: bool,
    placement: Placement,
    menu: Entity<Menu>,
    field_downs_out: Rc<Cell<usize>>,
    field_clicks: Rc<Cell<usize>>,
    /// Presses a window-level listener saw.
    window_downs: Rc<Cell<usize>>,
    field: FocusHandle,
    clock: Entity<Clock>,
}

/// A view next to the menu that renders again on its own.
struct Clock(usize);

impl Render for Clock {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(20.)).child(format!("{}", self.0))
    }
}

/// The menu, a view of its own.
struct Menu {
    height: f32,
    color: u32,
    nested: Nested,
    downs_out: Rc<Cell<usize>>,
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let bottom = window.viewport_size().height;
        let downs_out = self.downs_out.clone();
        let nested = self.nested;
        let submenu = || {
            anchored()
                .position(point(px(130.), bottom - px(40.)))
                .beyond_window()
                .child(div().id("submenu").size(px(60.)).bg(rgb(SUBMENU)))
        };
        let menu = div()
            .id("menu")
            .w(px(100.))
            .h(px(self.height))
            .bg(rgb(self.color))
            .on_mouse_down_out(move |_, _, _| downs_out.set(downs_out.get() + 1))
            .when(nested == Nested::Inline, |menu| menu.child(submenu()))
            .when(nested == Nested::Deferred, |menu| {
                menu.child(deferred(submenu()).with_priority(2))
            });
        menu
    }
}

impl Render for Menus {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let bottom = window.viewport_size().height;
        let field_downs_out = self.field_downs_out.clone();
        let field_clicks = self.field_clicks.clone();
        let window_downs = self.window_downs.clone();
        let popup = anchored()
            .position(point(px(20.), bottom - px(60.)))
            .beyond_window()
            .child(self.menu.clone());
        let root = div()
            .size_full()
            .child(
                div()
                    .id("field")
                    .track_focus(&self.field)
                    .size(px(50.))
                    .on_mouse_down_out(move |_, _, _| {
                        field_downs_out.set(field_downs_out.get() + 1)
                    })
                    .on_click(move |_, _, _| field_clicks.set(field_clicks.get() + 1)),
            )
            .child(self.clock.clone())
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        window.on_mouse_event(move |_: &MouseDownEvent, phase, _, _| {
                            if phase == DispatchPhase::Bubble {
                                window_downs.set(window_downs.get() + 1);
                            }
                        })
                    },
                )
                .size_0(),
            );
        match (self.open, self.placement) {
            (false, _) => root,
            (true, Placement::Deferred) => root.child(deferred(popup).with_priority(1)),
            (true, Placement::Inline) => root.child(popup),
            (true, Placement::Clipped) => {
                root.child(div().w(px(200.)).h_full().overflow_hidden().child(popup))
            }
        }
    }
}

/// The window's root view, around the view the test changes, so that
/// drawing it again copies from last frame around the views that changed.
struct Shell(Entity<Menus>);

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

struct Fixture {
    window: AnyWindowHandle,
    menus: Entity<Menus>,
    menu_downs_out: Rc<Cell<usize>>,
    field_downs_out: Rc<Cell<usize>>,
    field_clicks: Rc<Cell<usize>>,
    window_downs: Rc<Cell<usize>>,
}

fn fixture(cx: &mut TestAppContext, room: bool, placement: Placement, nested: Nested) -> Fixture {
    let menu_downs_out = Rc::new(Cell::new(0));
    let field_downs_out = Rc::new(Cell::new(0));
    let field_clicks = Rc::new(Cell::new(0));
    let window_downs = Rc::new(Cell::new(0));
    let mut menus = None;
    let window = cx.add_window({
        let menu_downs_out = menu_downs_out.clone();
        let field_downs_out = field_downs_out.clone();
        let field_clicks = field_clicks.clone();
        let window_downs = window_downs.clone();
        let menus = &mut menus;
        move |window, cx| {
            if room {
                window.simulate_popup_room(Some(Bounds::new(
                    point(px(-500.), px(-500.)),
                    size(px(4000.), px(4000.)),
                )));
            }
            let clock = cx.new(|_| Clock(0));
            let menu = cx.new(|_| Menu {
                height: 200.,
                color: MENU,
                nested,
                downs_out: menu_downs_out,
            });
            let view = cx.new(|cx| Menus {
                open: false,
                placement,
                menu,
                field_downs_out,
                field_clicks,
                window_downs,
                field: cx.focus_handle(),
                clock,
            });
            *menus = Some(view.clone());
            Shell(view)
        }
    });
    Fixture {
        window: window.into(),
        menus: menus.unwrap(),
        menu_downs_out,
        field_downs_out,
        field_clicks,
        window_downs,
    }
}

impl Fixture {
    /// Presents the frame the test platform drew, drawing one first if
    /// something changed since.
    fn frame(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            if window.invalidator.is_dirty() {
                window.draw(cx).clear(cx);
            }
            crate::fast::composition::present(window);
        })
        .unwrap();
    }

    fn set_open(&self, cx: &mut TestAppContext, open: bool) {
        self.menus.update(cx, |menus, cx| {
            menus.open = open;
            cx.notify();
        });
        self.frame(cx);
    }

    fn tick_clock(&self, cx: &mut TestAppContext) {
        let clock = self.menus.read_with(cx, |menus, _| menus.clock.clone());
        clock.update(cx, |clock, cx| {
            clock.0 += 1;
            cx.notify();
        });
        self.frame(cx);
    }

    fn read<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window) -> R) -> R {
        cx.update_window(self.window, |_, window, _| f(window))
            .unwrap()
    }

    /// The popups the host shows: `(id, parent, bounds, operations)`.
    fn shown(&self, cx: &mut TestAppContext) -> Vec<(u64, Option<u64>, Bounds<Pixels>, usize)> {
        self.read(cx, |window| {
            with_host(window, |host| {
                let mut shown: Vec<_> = host
                    .shown
                    .values()
                    .map(|(frame, operations)| {
                        (frame.id(), frame.parent(), frame.bounds(), *operations)
                    })
                    .collect();
                shown.sort_by_key(|(id, ..)| *id);
                shown
            })
        })
    }

    fn presents_and_hides(&self, cx: &mut TestAppContext) -> (usize, usize) {
        self.read(cx, |window| {
            with_host(window, |host| (host.presents, host.hides))
        })
    }

    /// The draw orders of the rendered frame's quads of colour `color`.
    fn quad_orders(&self, cx: &mut TestAppContext, color: u32) -> Vec<u32> {
        let color: Hsla = rgb(color).into();
        self.read(cx, |window| {
            window
                .rendered_frame
                .scene
                .quads
                .iter()
                .filter(|quad| quad.background.solid == color)
                .map(|quad| quad.order)
                .collect()
        })
    }
}

#[crate::test]
fn a_popup_draws_in_its_band_and_is_shown_beyond_the_window(cx: &mut TestAppContext) {
    let fixture = fixture(cx, true, Placement::Deferred, Nested::No);
    fixture.frame(cx);
    assert!(fixture.shown(cx).is_empty());
    fixture.set_open(cx, true);

    let orders = fixture.quad_orders(cx, MENU);
    assert_eq!(orders.len(), 1);
    assert!(orders[0] >= 1 << BAND_SHIFT, "the menu is drawn in a band");
    let viewport = fixture.read(cx, |window| window.viewport_size());
    let shown = fixture.shown(cx);
    assert_eq!(shown.len(), 1);
    let (_, parent, bounds, operations) = shown[0];
    assert_eq!(parent, None);
    assert!(operations > 0);
    // Not cut at the window's bottom edge: the whole 200px menu, with room
    // for motion around it.
    assert!(bounds.bottom() > viewport.height + px(100.));
    assert!(bounds.top() < viewport.height - px(60.));
    // It takes input where the menu is, not where the window's own field is.
    let regions = fixture.read(cx, |window| {
        with_host(window, |host| {
            host.shown
                .values()
                .next()
                .unwrap()
                .0
                .input_regions()
                .to_vec()
        })
    });
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0].size, size(px(100.), px(200.)));
    // The window's part of the scene, as presented, holds none of it.
    let base = fixture.read(cx, |window| {
        let scene = &mut window.rendered_frame.scene;
        let tails = crate::fast::beyond_window::bands::split_tails(scene);
        let menu: Hsla = rgb(MENU).into();
        let base = scene
            .quads
            .iter()
            .filter(|quad| quad.background.solid == menu)
            .count();
        crate::fast::beyond_window::bands::restore_tails(scene, tails);
        base
    });
    assert_eq!(base, 0);
}

#[crate::test]
fn without_a_host_the_element_stays_in_the_window(cx: &mut TestAppContext) {
    let fixture = fixture(cx, false, Placement::Deferred, Nested::No);
    fixture.set_open(cx, true);
    let orders = fixture.quad_orders(cx, MENU);
    assert_eq!(orders.len(), 1);
    assert!(orders[0] < 1 << BAND_SHIFT);
    let empty = fixture.read(cx, |window| {
        window
            .rendered_frame
            .scene
            .fast_popups
            .operations
            .is_empty()
    });
    assert!(empty);
}

#[crate::test]
fn an_element_an_ancestor_clips_stays_in_the_window(cx: &mut TestAppContext) {
    let fixture = fixture(cx, true, Placement::Clipped, Nested::No);
    fixture.set_open(cx, true);
    let orders = fixture.quad_orders(cx, MENU);
    assert_eq!(orders.len(), 1);
    assert!(orders[0] < 1 << BAND_SHIFT);
    assert!(fixture.shown(cx).is_empty());
}

#[crate::test]
fn a_popup_opened_inside_a_popup_is_shown_above_it(cx: &mut TestAppContext) {
    for placement in [Placement::Deferred, Placement::Inline] {
        for nested in [Nested::Inline, Nested::Deferred] {
            let fixture = fixture(cx, true, placement, nested);
            fixture.set_open(cx, true);
            let (menu_id, submenu_id) = assert_nested(cx, &fixture, MENU);
            // The menu built again on its own, where it was: the submenu in
            // it is still opened from it.
            let menu = fixture.menus.read_with(cx, |menus, _| menus.menu.clone());
            menu.update(cx, |menu, cx| {
                menu.color = MENU_AGAIN;
                cx.notify();
            });
            fixture.frame(cx);
            assert_eq!(
                assert_nested(cx, &fixture, MENU_AGAIN),
                (menu_id, submenu_id)
            );
        }
    }
}

/// Checks that the submenu is shown above the menu, of colour `menu_color`,
/// and returns their ids.
fn assert_nested(cx: &mut TestAppContext, fixture: &Fixture, menu_color: u32) -> (u64, u64) {
    let menu = fixture.quad_orders(cx, menu_color);
    let submenu = fixture.quad_orders(cx, SUBMENU);
    assert_eq!((menu.len(), submenu.len()), (1, 1));
    assert!(menu[0] >> BAND_SHIFT != 0);
    assert!(submenu[0] >> BAND_SHIFT != 0);
    assert!(submenu[0] >> BAND_SHIFT != menu[0] >> BAND_SHIFT);
    let shown = fixture.shown(cx);
    assert_eq!(shown.len(), 2);
    let (menu_id, menu_parent, ..) = shown[0];
    let (submenu_id, submenu_parent, ..) = shown[1];
    assert_eq!(menu_parent, None);
    assert_eq!(submenu_parent, Some(menu_id));
    (menu_id, submenu_id)
}

#[crate::test]
fn a_popup_keeps_its_identity_and_is_not_drawn_again_unchanged(cx: &mut TestAppContext) {
    for placement in [Placement::Deferred, Placement::Inline] {
        a_popup_keeps_its_identity(cx, placement);
    }
}

fn a_popup_keeps_its_identity(cx: &mut TestAppContext, placement: Placement) {
    let fixture = fixture(cx, true, placement, Nested::No);
    fixture.set_open(cx, true);
    let first = fixture.shown(cx);
    assert_eq!(fixture.presents_and_hides(cx), (1, 0));

    // The clock renders again; the menu's view does not: it is drawn from
    // last frame, in the same band, and the host is not asked again.
    for _ in 0..3 {
        fixture.tick_clock(cx);
    }
    assert_eq!(fixture.shown(cx), first);
    assert_eq!(fixture.presents_and_hides(cx), (1, 0));
    // Drawn again from last frame, its hitboxes are still its own.
    fixture.menus.update(cx, |_, cx| cx.notify());
    fixture.frame(cx);
    let regions = fixture.read(cx, |window| {
        with_host(window, |host| {
            host.shown.values().next().unwrap().0.input_regions().len()
        })
    });
    assert_eq!(regions, 1);

    // The menu changes: the same popup is presented again.
    let menu = fixture.menus.read_with(cx, |menus, _| menus.menu.clone());
    menu.update(cx, |menu, cx| {
        menu.height = 220.;
        cx.notify();
    });
    fixture.frame(cx);
    let again = fixture.shown(cx);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].0, first[0].0);
    assert_eq!(fixture.presents_and_hides(cx), (2, 0));

    // A frame drawn and never presented changed the menu; the next frame,
    // drawn from it, still has to be presented.
    menu.update(cx, |menu, cx| {
        menu.height = 240.;
        cx.notify();
    });
    cx.update_window(fixture.window, |_, window, cx| {
        window.draw(cx).clear(cx);
        crate::fast::composition::present(window);
    })
    .unwrap();
    assert_eq!(fixture.presents_and_hides(cx), (3, 0));
    let (_, _, bounds, _) = fixture.shown(cx)[0];
    assert!(bounds.size.height >= px(240.));
    let orders = fixture.quad_orders(cx, MENU);
    assert_eq!(orders.len(), 1);
    assert!(
        orders[0] >= 1 << BAND_SHIFT,
        "the menu drawn again is in its band"
    );

    // Changed in a way that keeps its layout, the menu is built again on
    // its own, in the gap the views around it are copied around: it is
    // still drawn in its band and takes input there.
    menu.update(cx, |menu, cx| {
        menu.color = MENU_AGAIN;
        cx.notify();
    });
    fixture.frame(cx);
    let orders = fixture.quad_orders(cx, MENU_AGAIN);
    assert_eq!(orders.len(), 1);
    assert!(
        orders[0] >= 1 << BAND_SHIFT,
        "the menu built again is in its band"
    );
    assert_eq!(fixture.presents_and_hides(cx), (4, 0));
    let regions = fixture.read(cx, |window| {
        with_host(window, |host| {
            host.shown.values().next().unwrap().0.input_regions().len()
        })
    });
    assert_eq!(regions, 1);
}

#[crate::test]
fn frames_without_popups_leave_nothing_behind(cx: &mut TestAppContext) {
    let fixture = fixture(cx, true, Placement::Deferred, Nested::No);
    fixture.set_open(cx, true);
    fixture.set_open(cx, false);
    assert!(fixture.shown(cx).is_empty());
    assert_eq!(fixture.presents_and_hides(cx), (1, 1));
    fixture.tick_clock(cx);
    let (empty, popups) = fixture.read(cx, |window| {
        (
            window
                .rendered_frame
                .scene
                .fast_popups
                .operations
                .is_empty()
                && window.rendered_frame.scene.fast_popups.listeners.is_empty()
                && window.rendered_frame.scene.fast_popups.reused.is_empty(),
            window.fast_popups.by_key.len(),
        )
    });
    assert!(empty);
    assert_eq!(popups, 0);
    let presented = fixture.read(cx, |window| {
        crate::fast::beyond_window::present::present_popups(window).is_some()
    });
    assert!(!presented);
}

#[crate::test]
fn a_press_the_window_cannot_see_reaches_only_the_popups(cx: &mut TestAppContext) {
    let fixture = fixture(cx, true, Placement::Deferred, Nested::No);
    fixture.set_open(cx, true);
    let field = fixture.menus.read_with(cx, |menus, _| menus.field.clone());
    cx.update_window(fixture.window, |_, window, cx| {
        window.focus(&field, cx);
        window.draw(cx).clear(cx);
        crate::fast::composition::present(window);
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(30.), px(30.)),
                ..Default::default()
            }),
            cx,
        );
    })
    .unwrap();
    let state = |window: &mut Window| {
        let hovered = window
            .rendered_frame
            .hitboxes
            .iter()
            .filter(|hitbox| hitbox.id.is_hovered(window))
            .count();
        (window.mouse_position(), window.focus, hovered)
    };
    let before = fixture.read(cx, state);
    assert!(before.2 > 0, "the pointer is over the field");

    cx.update_window(fixture.window, |_, window, cx| {
        let press = crate::fast::beyond_window::outside_press::input();
        window.dispatch_event(press, cx);
    })
    .unwrap();

    assert_eq!(fixture.menu_downs_out.get(), 1);
    assert_eq!(fixture.field_downs_out.get(), 0);
    assert_eq!(fixture.window_downs.get(), 0);
    assert_eq!(fixture.read(cx, state), before);

    // A real press elsewhere reaches both, as before.
    cx.update_window(fixture.window, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(300.), px(10.)),
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
    })
    .unwrap();
    assert_eq!(fixture.menu_downs_out.get(), 2);
    assert_eq!(fixture.field_downs_out.get(), 1);
    assert_eq!(fixture.window_downs.get(), 1);

    // With no popup shown, the press reaches no one.
    fixture.set_open(cx, false);
    cx.update_window(fixture.window, |_, window, cx| {
        window.dispatch_event(crate::fast::beyond_window::outside_press::input(), cx);
    })
    .unwrap();
    assert_eq!(fixture.menu_downs_out.get(), 2);
    assert_eq!(fixture.field_downs_out.get(), 1);
}

#[crate::test]
fn a_press_the_window_cannot_see_leaves_a_click_in_progress(cx: &mut TestAppContext) {
    let fixture = fixture(cx, true, Placement::Deferred, Nested::No);
    fixture.set_open(cx, true);
    let at = point(px(10.), px(10.));
    let button = |up: bool| {
        if up {
            PlatformInput::MouseUp(crate::MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Default::default(),
                click_count: 1,
            })
        } else {
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            })
        }
    };
    cx.update_window(fixture.window, |_, window, cx| {
        window.dispatch_event(button(false), cx);
        window.dispatch_event(crate::PopupFrame::outside_press(), cx);
        window.dispatch_event(button(true), cx);
    })
    .unwrap();
    // The field saw its press and release as one click; the menu heard of
    // the real press and of the one the window could not see.
    assert_eq!(fixture.field_clicks.get(), 1);
    assert_eq!(fixture.menu_downs_out.get(), 2);
}

struct HoverHint {
    shown: bool,
}

impl Render for HoverHint {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bottom = window.viewport_size().height;
        div()
            .size_full()
            .child(div().id("badge").size(px(40.)).on_hover(cx.listener(
                |this, hovered: &bool, _, cx| {
                    this.shown = *hovered;
                    cx.notify();
                },
            )))
            .when(self.shown, |root| {
                root.child(deferred(
                    anchored()
                        .position(point(px(10.), bottom - px(10.)))
                        .beyond_window()
                        .child(div().w(px(80.)).h(px(30.)).bg(rgb(MENU))),
                ))
            })
    }
}

#[crate::test]
fn a_hint_shown_while_hovered_stays_shown(cx: &mut TestAppContext) {
    let window = cx.add_window(|window, _| {
        window.simulate_popup_room(Some(Bounds::new(
            point(px(-500.), px(-500.)),
            size(px(4000.), px(4000.)),
        )));
        HoverHint { shown: false }
    });
    let any: AnyWindowHandle = window.into();
    let frame = |cx: &mut TestAppContext| {
        cx.update_window(any, |_, window, cx| {
            if window.invalidator.is_dirty() {
                window.draw(cx).clear(cx);
            }
            crate::fast::composition::present(window);
        })
        .unwrap();
    };
    frame(cx);
    cx.update_window(any, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(20.), px(20.)),
                ..Default::default()
            }),
            cx,
        );
    })
    .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        frame(cx);
    }
    let shown = window.read_with(cx, |hint, _| hint.shown).unwrap();
    let popups = cx
        .update_window(any, |_, window, _| {
            with_host(window, |host| host.shown.len())
        })
        .unwrap();
    assert!(shown, "still hovered");
    assert_eq!(popups, 1);
}
