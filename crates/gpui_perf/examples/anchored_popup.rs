//! GPUI popups in their own `WindowKind::AnchoredPopup` windows, reaching past
//! their parent window's edge.
//!
//! A small window (420x180) with:
//! - "Menu": opens a 30-row list below it with `grab: true`. The list takes
//!   the keyboard (Up/Down/Return/Escape). Its "More ▸" row opens a nested
//!   grabbing submenu (click it, or Right); Left or Escape closes the submenu
//!   and gives the keyboard back to the list.
//! - The field: focuses itself and opens the same list with `grab: false`.
//!   Keys keep going to the field; Up/Down move the list's highlight, Return
//!   picks, Escape closes.
//! - "Hover me" near the bottom-right corner: a tooltip below it, past the
//!   window's edge, that lets the pointer through.
//!
//! The window server draws the popups' shadows. A click on the window's
//! content closes an open list; a click elsewhere (its title bar, another
//! application) closes a grabbing list by itself.
//!
//! Flags: `--dark` forces the dark appearance; `--secondary` opens on a
//! display other than the primary one; `--at x,y` places the window;
//! `--bench` opens and closes the list 12 times and prints the timings;
//! `--scripted` moves the window's top edge and then the window itself while
//! the field's list is open, opens the menu and its submenu, then closes the
//! window with both open, logging where everything went.

extern crate gpui_fast as gpui;
extern crate gpui_platform_fast as gpui_platform;

use gpui::{
    AnyWindowHandle, App, Bounds, Context, Entity, FocusHandle, Hsla, KeyBinding, MouseButton,
    Pixels, Render, SharedString, Window, WindowAppearance, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, actions, canvas, div, point,
    popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions},
    prelude::*,
    px, rgb, size,
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant},
};

actions!(
    anchored_popup,
    [SelectNext, SelectPrev, Confirm, Dismiss, OpenSubmenu]
);

const ROWS: usize = 30;
const SUBMENU_ROW: usize = 4;
const SUBMENU_ROWS: usize = 8;
const ROW_HEIGHT: f32 = 24.;
const LIST_WIDTH: f32 = 220.;
const LIST_HEIGHT: f32 = 360.;

fn started() -> Instant {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    *STARTED.get_or_init(Instant::now)
}

fn log(message: impl AsRef<str>) {
    eprintln!(
        "[{:8.1} ms] {}",
        started().elapsed().as_secs_f64() * 1000.,
        message.as_ref()
    );
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.
}

#[cfg(target_os = "macos")]
fn appkit_focus() -> String {
    use objc::{class, msg_send, runtime::Object, sel, sel_impl};
    unsafe fn describe(window: *mut Object) -> String {
        if window.is_null() {
            return "nil".into();
        }
        let class: *const objc::runtime::Class = unsafe { msg_send![window, class] };
        unsafe { (*class).name().to_string() }
    }
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let key: *mut Object = msg_send![app, keyWindow];
        let main: *mut Object = msg_send![app, mainWindow];
        format!("keyWindow={} mainWindow={}", describe(key), describe(main))
    }
}

/// How the scripted run moves the parent window the way a user would, which
/// GPUI has no API for. Only macOS changes the window, so only it reads the
/// amounts.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum FrameChange {
    /// Moves the top edge up, as dragging it does; the window's content, and
    /// the anchor with it, moves up too.
    GrowTop(f64),
    /// Moves the window to the bottom of its screen.
    ToScreenBottom,
}

#[cfg(target_os = "macos")]
fn change_parent_window(change: FrameChange) {
    use cocoa::foundation::NSRect;
    use objc::{class, msg_send, runtime::Object, sel, sel_impl};
    unsafe {
        // The one window that is not a popup panel, whether or not the app is
        // active.
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut Object = msg_send![app, windows];
        let count: usize = msg_send![windows, count];
        let Some(window) = (0..count)
            .map(|index| -> *mut Object { msg_send![windows, objectAtIndex: index] })
            .find(|window| {
                let class: *const objc::runtime::Class = msg_send![*window, class];
                (*class).name() == "GPUIWindow"
            })
        else {
            return log("no parent window to change");
        };
        let mut frame: NSRect = msg_send![window, frame];
        match change {
            FrameChange::GrowTop(by) => frame.size.height += by,
            FrameChange::ToScreenBottom => {
                let screen: *mut Object = msg_send![window, screen];
                let visible: NSRect = msg_send![screen, visibleFrame];
                frame.origin.y = visible.origin.y + 20.;
            }
        }
        let _: () = msg_send![window, setFrame: frame display: true];
    }
}

#[cfg(not(target_os = "macos"))]
fn change_parent_window(_: FrameChange) {}

#[cfg(not(target_os = "macos"))]
fn appkit_focus() -> String {
    String::new()
}

#[derive(Clone, Copy)]
struct Palette {
    window: Hsla,
    surface: Hsla,
    border: Hsla,
    text: Hsla,
    highlight: Hsla,
    hover: Hsla,
    accent: Hsla,
    tooltip: Hsla,
    tooltip_text: Hsla,
}

fn palette(window: &Window) -> Palette {
    match window.appearance() {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Palette {
            window: rgb(0x1e1e1e).into(),
            surface: rgb(0x2b2b2b).into(),
            border: rgb(0x454545).into(),
            text: rgb(0xe8e8e8).into(),
            highlight: rgb(0x2f4f86).into(),
            hover: rgb(0x3a3a3a).into(),
            accent: rgb(0x5b9cff).into(),
            tooltip: rgb(0xe8e8e8).into(),
            tooltip_text: rgb(0x1e1e1e).into(),
        },
        WindowAppearance::Light | WindowAppearance::VibrantLight => Palette {
            window: rgb(0xf4f4f4).into(),
            surface: rgb(0xffffff).into(),
            border: rgb(0xc8c8c8).into(),
            text: rgb(0x202020).into(),
            highlight: rgb(0xdbe7ff).into(),
            hover: rgb(0xeef3ff).into(),
            accent: rgb(0x3b82f6).into(),
            tooltip: rgb(0x202020).into(),
            tooltip_text: rgb(0xffffff).into(),
        },
    }
}

/// What the parent window and its popups share.
struct Model {
    highlighted: usize,
    selected: Option<SharedString>,
    typed: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Menu,
    Combobox,
}

struct Root {
    model: Entity<Model>,
    field_focus: FocusHandle,
    menu_bounds: Rc<Cell<Bounds<Pixels>>>,
    field_bounds: Rc<Cell<Bounds<Pixels>>>,
    hover_bounds: Rc<Cell<Bounds<Pixels>>>,
    list: Option<(Mode, WindowHandle<ListPopup>)>,
    tooltip: Option<WindowHandle<Tooltip>>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl Root {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = cx.new(|_| Model {
            highlighted: 0,
            selected: None,
            typed: String::new(),
        });
        log(format!("parent window bounds {:?}", window.bounds()));
        let subscriptions = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, |_, window, _| {
                log(format!(
                    "parent window active={} | {}",
                    window.is_window_active(),
                    appkit_focus()
                ));
            }),
        ];
        Self {
            model,
            field_focus: cx.focus_handle(),
            menu_bounds: Rc::default(),
            field_bounds: Rc::default(),
            hover_bounds: Rc::default(),
            list: None,
            tooltip: None,
            _subscriptions: subscriptions,
        }
    }

    fn open_list_mode(&self, cx: &mut App) -> Option<Mode> {
        let (mode, handle) = self.list?;
        handle.update(cx, |_, _, _| ()).ok().map(|_| mode)
    }

    fn close_list(&mut self, cx: &mut App) {
        if let Some((_, handle)) = self.list.take() {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
    }

    fn open_list(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        let anchor_rect = match mode {
            Mode::Menu => self.menu_bounds.get(),
            Mode::Combobox => self.field_bounds.get(),
        };
        let grab = mode == Mode::Menu;
        let parent = window.window_handle();
        let model = self.model.clone();
        let requested_at = Instant::now();
        let result = cx.open_window(
            popup_options(
                parent,
                anchor_rect,
                size(px(LIST_WIDTH), px(LIST_HEIGHT)),
                PopupAnchor::BottomLeft,
                PopupGravity::BottomRight,
                point(px(0.), px(4.)),
                grab,
            ),
            move |window, cx| {
                let list = cx.new(|cx| ListPopup::new(model, mode, requested_at, window, cx));
                if grab {
                    let focus = list.read(cx).focus.clone();
                    window.focus(&focus, cx);
                }
                list
            },
        );
        cx.spawn(async move |this, cx| match result.await {
            Ok(handle) => {
                log(format!(
                    "open_window({}) finished after {:.2} ms",
                    if grab { "menu, grab" } else { "combobox" },
                    ms(requested_at)
                ));
                this.update(cx, |this, _| this.list = Some((mode, handle)))
                    .ok();
            }
            Err(error) => log(format!("open_window failed: {error:#}")),
        })
        .detach();
    }

    fn set_hovered(&mut self, hovered: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.tooltip.take() {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        }
        if !hovered {
            return;
        }
        let requested_at = Instant::now();
        let result = cx.open_window(
            popup_options(
                window.window_handle(),
                self.hover_bounds.get(),
                size(px(260.), px(56.)),
                PopupAnchor::BottomLeft,
                PopupGravity::BottomRight,
                point(px(0.), px(4.)),
                false,
            ),
            move |window, cx| {
                // The tooltip never takes the pointer.
                window.set_input_region(Some(&[]));
                cx.new(|_| Tooltip {
                    requested_at,
                    rendered: false,
                })
            },
        );
        cx.spawn(async move |this, cx| match result.await {
            Ok(handle) => {
                this.update(cx, |this, _| this.tooltip = Some(handle)).ok();
            }
            Err(error) => log(format!("tooltip failed: {error:#}")),
        })
        .detach();
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.highlighted =
                (model.highlighted as isize + delta).rem_euclid(ROWS as isize) as usize;
            cx.notify();
        });
    }
}

fn popup_options(
    parent: AnyWindowHandle,
    anchor_rect: Bounds<Pixels>,
    popup_size: gpui::Size<Pixels>,
    anchor: PopupAnchor,
    gravity: PopupGravity,
    offset: gpui::Point<Pixels>,
    grab: bool,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            popup_size,
        ))),
        titlebar: None,
        focus: grab,
        show: true,
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent,
            anchor_rect,
            anchor,
            gravity,
            constraint_adjustment: PopupConstraintAdjustment::all(),
            offset,
            grab,
        }),
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

fn record_bounds(cell: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    let cell = cell.clone();
    canvas(move |bounds, _, _| cell.set(bounds), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

fn button(id: &'static str, label: &'static str, colors: Palette) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface)
        .hover(move |style| style.bg(colors.hover))
        .child(label)
}

/// The popup's content: rounded, filling the window, which is transparent
/// around the corners so the window server's shadow follows them.
fn popup_surface(colors: Palette) -> gpui::Div {
    div()
        .size_full()
        .rounded_md()
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface)
        .text_color(colors.text)
        .text_sm()
        .overflow_hidden()
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(window);
        let model = self.model.read(cx);
        let field_focused = self.field_focus.is_focused(window);
        let status: SharedString = format!(
            "selected: {} | active: {}",
            model.selected.clone().unwrap_or_else(|| "none".into()),
            window.is_window_active(),
        )
        .into();
        let typed: SharedString = if model.typed.is_empty() {
            "type here…".into()
        } else {
            model.typed.clone().into()
        };

        div()
            .id("root")
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(colors.window)
            .text_sm()
            .text_color(colors.text)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    log(format!("parent mouse down at {:?}", event.position));
                    // A click on the window's content reaches the app, which
                    // closes the list (grabbing or not).
                    this.close_list(cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("menu", "Menu", colors)
                            .child(record_bounds(&self.menu_bounds))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    if this.open_list_mode(cx) == Some(Mode::Menu) {
                                        this.close_list(cx);
                                    } else {
                                        this.open_list(Mode::Menu, window, cx);
                                    }
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("field")
                            .relative()
                            .track_focus(&self.field_focus)
                            .key_context("Field")
                            .w(px(200.))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(if field_focused {
                                colors.accent
                            } else {
                                colors.border
                            })
                            .bg(colors.surface)
                            .child(typed)
                            .child(record_bounds(&self.field_bounds))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    window.focus(&this.field_focus, cx);
                                    if this.open_list_mode(cx).is_none() {
                                        this.open_list(Mode::Combobox, window, cx);
                                    }
                                }),
                            )
                            .on_key_down(cx.listener(
                                |this, event: &gpui::KeyDownEvent, window, cx| {
                                    let Some(text) = event.keystroke.key_char.clone() else {
                                        return;
                                    };
                                    if event.keystroke.modifiers.platform {
                                        return;
                                    }
                                    log(format!("field got key {text:?}"));
                                    this.model.update(cx, |model, cx| {
                                        model.typed.push_str(&text);
                                        cx.notify();
                                    });
                                    if this.open_list_mode(cx).is_none() {
                                        this.open_list(Mode::Combobox, window, cx);
                                    }
                                },
                            ))
                            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                                log("field: SelectNext");
                                this.move_highlight(1, cx)
                            }))
                            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                                this.move_highlight(-1, cx)
                            }))
                            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                                log("field: Confirm");
                                this.model.update(cx, |model, cx| {
                                    model.selected =
                                        Some(format!("row {}", model.highlighted + 1).into());
                                    cx.notify();
                                });
                                this.close_list(cx);
                            }))
                            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close_list(cx))),
                    ),
            )
            .child(div().child(status))
            .child(div().flex_1())
            .child(
                div().flex().justify_end().child(
                    button("hover", "Hover me", colors)
                        .child(record_bounds(&self.hover_bounds))
                        .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                            this.set_hovered(*hovered, window, cx)
                        })),
                ),
            )
    }
}

struct ListPopup {
    model: Entity<Model>,
    mode: Mode,
    focus: FocusHandle,
    submenu_bounds: Rc<Cell<Bounds<Pixels>>>,
    submenu: Option<WindowHandle<SubMenu>>,
    requested_at: Instant,
    rendered: bool,
    _subscriptions: Vec<gpui::Subscription>,
}

impl ListPopup {
    fn new(
        model: Entity<Model>,
        mode: Mode,
        requested_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|_, _| log("list closed")).detach();
        let subscriptions = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, |_, window, _| {
                log(format!(
                    "list window active={} | {}",
                    window.is_window_active(),
                    appkit_focus()
                ))
            }),
        ];
        Self {
            model,
            mode,
            focus: cx.focus_handle(),
            submenu_bounds: Rc::default(),
            submenu: None,
            requested_at,
            rendered: false,
            _subscriptions: subscriptions,
        }
    }

    fn pick(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Menu && row == SUBMENU_ROW {
            self.open_submenu(window, cx);
            return;
        }
        log(format!("picked row {}", row + 1));
        self.model.update(cx, |model, cx| {
            model.selected = Some(format!("row {}", row + 1).into());
            model.highlighted = row;
            cx.notify();
        });
        window.remove_window();
    }

    fn open_submenu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(submenu) = &self.submenu
            && submenu.update(cx, |_, _, _| ()).is_ok()
        {
            return;
        }
        let model = self.model.clone();
        let list = window.window_handle();
        let requested_at = Instant::now();
        let result = cx.open_window(
            popup_options(
                list,
                self.submenu_bounds.get(),
                size(px(160.), px(SUBMENU_ROWS as f32 * ROW_HEIGHT + 10.)),
                PopupAnchor::TopRight,
                PopupGravity::BottomRight,
                point(px(2.), px(-5.)),
                true,
            ),
            move |window, cx| {
                let submenu = cx.new(|cx| SubMenu::new(model, list, cx));
                let focus = submenu.read(cx).focus.clone();
                window.focus(&focus, cx);
                submenu
            },
        );
        cx.spawn(async move |this, cx| {
            let submenu = result.await.ok();
            log(format!("submenu opened after {:.2} ms", ms(requested_at)));
            this.update(cx, |this, _| this.submenu = submenu).ok();
        })
        .detach();
    }
}

impl Render for ListPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.rendered {
            self.rendered = true;
            log(format!(
                "list first render {:.2} ms after the request (scale {})",
                ms(self.requested_at),
                window.scale_factor()
            ));
        }
        let colors = palette(window);
        let model = self.model.read(cx);
        let highlighted = model.highlighted;
        let mode = self.mode;

        popup_surface(colors)
            .id("list")
            .key_context("PopupList")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.model.update(cx, |model, cx| {
                    model.highlighted = (model.highlighted + 1) % ROWS;
                    cx.notify();
                })
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                this.model.update(cx, |model, cx| {
                    model.highlighted = (model.highlighted + ROWS - 1) % ROWS;
                    cx.notify();
                })
            }))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                let row = this.model.read(cx).highlighted;
                this.pick(row, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSubmenu, window, cx| {
                if this.model.read(cx).highlighted == SUBMENU_ROW {
                    this.open_submenu(window, cx);
                }
            }))
            .on_action(cx.listener(|_, _: &Dismiss, window, _| {
                log("list dismissed with Escape");
                window.remove_window();
            }))
            .child(
                div()
                    .id("rows")
                    .size_full()
                    .overflow_y_scroll()
                    .py_1()
                    .children((0..ROWS).map(|row| {
                        let label = if mode == Mode::Menu && row == SUBMENU_ROW {
                            "More ▸".to_string()
                        } else {
                            format!("Row {}", row + 1)
                        };
                        div()
                            .id(row)
                            .relative()
                            .h(px(ROW_HEIGHT))
                            .px_2()
                            .flex()
                            .items_center()
                            .when(row == highlighted, |this| this.bg(colors.highlight))
                            .hover(move |style| style.bg(colors.hover))
                            .child(label)
                            .map(|this| {
                                if mode == Mode::Menu && row == SUBMENU_ROW {
                                    // A grab is taken while the press that asks for it is
                                    // still down, so the submenu opens on mouse down.
                                    this.child(record_bounds(&self.submenu_bounds))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                this.open_submenu(window, cx)
                                            }),
                                        )
                                } else {
                                    this.on_click(cx.listener(move |this, _, window, cx| {
                                        this.pick(row, window, cx)
                                    }))
                                }
                            })
                    })),
            )
    }
}

struct SubMenu {
    model: Entity<Model>,
    list: AnyWindowHandle,
    focus: FocusHandle,
    highlighted: usize,
}

impl SubMenu {
    fn new(model: Entity<Model>, list: AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        cx.on_release(|_, _| log("submenu closed")).detach();
        Self {
            model,
            list,
            focus: cx.focus_handle(),
            highlighted: 0,
        }
    }

    fn pick(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        log(format!("picked submenu item {}", row + 1));
        self.model.update(cx, |model, cx| {
            model.selected = Some(format!("submenu item {}", row + 1).into());
            cx.notify();
        });
        window.remove_window();
        // Closing the list closes this submenu too; it is closed here first
        // only so the order is explicit.
        self.list
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    }
}

impl Render for SubMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(window);
        let highlighted = self.highlighted;
        popup_surface(colors)
            .key_context("SubMenu")
            .track_focus(&self.focus)
            .py_1()
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.highlighted = (this.highlighted + 1) % SUBMENU_ROWS;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                this.highlighted = (this.highlighted + SUBMENU_ROWS - 1) % SUBMENU_ROWS;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                let row = this.highlighted;
                this.pick(row, window, cx);
            }))
            .on_action(cx.listener(|_, _: &Dismiss, window, _| {
                log("submenu dismissed");
                window.remove_window();
            }))
            .children((0..SUBMENU_ROWS).map(|row| {
                div()
                    .id(row)
                    .h(px(ROW_HEIGHT))
                    .px_2()
                    .flex()
                    .items_center()
                    .when(row == highlighted, |this| this.bg(colors.highlight))
                    .hover(move |style| style.bg(colors.hover))
                    .child(format!("Item {}", row + 1))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(row, window, cx)))
            }))
    }
}

struct Tooltip {
    requested_at: Instant,
    rendered: bool,
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if !self.rendered {
            self.rendered = true;
            log(format!(
                "tooltip first render {:.2} ms after the request",
                ms(self.requested_at)
            ));
        }
        let colors = palette(window);
        div()
            .size_full()
            .p_2()
            .rounded_md()
            .bg(colors.tooltip)
            .text_color(colors.tooltip_text)
            .text_xs()
            .child(
                "A tooltip in its own window, past the parent's edge. It lets the pointer through.",
            )
    }
}

async fn wait(cx: &mut gpui::AsyncApp, millis: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(millis))
        .await;
}

fn bench(root: Entity<Root>, window: AnyWindowHandle, cx: &mut App) {
    cx.spawn(async move |cx| {
        wait(cx, 800).await;
        for round in 0..12 {
            log(format!("bench round {}", round + 1));
            window
                .update(cx, |_, window, cx| {
                    root.update(cx, |root, cx| root.open_list(Mode::Combobox, window, cx))
                })
                .ok();
            wait(cx, 400).await;
            window
                .update(cx, |_, _, cx| {
                    root.update(cx, |root, cx| root.close_list(cx))
                })
                .ok();
            wait(cx, 200).await;
        }
        log("bench done");
    })
    .detach();
}

fn bounds_of(handle: Option<AnyWindowHandle>, cx: &mut gpui::AsyncApp) -> Option<Bounds<Pixels>> {
    handle?.update(cx, |_, window, _| window.bounds()).ok()
}

/// Exercises what needs no real input: nested popups, the parent growing
/// under an open list, and the parent closing with popups open.
fn scripted(root: Entity<Root>, window: AnyWindowHandle, cx: &mut App) {
    cx.spawn(async move |cx| {
        wait(cx, 800).await;
        log("scripted: the field's list, then the window's top edge and position change");
        window
            .update(cx, |_, window, cx| {
                root.update(cx, |root, cx| root.open_list(Mode::Combobox, window, cx))
            })
            .ok();
        wait(cx, 500).await;
        let list = root.read_with(cx, |root, _| root.list.map(|(_, handle)| handle.into()));
        log(format!(
            "parent {:?} list {:?}",
            bounds_of(Some(window), cx),
            bounds_of(list, cx)
        ));
        for change in [FrameChange::GrowTop(80.), FrameChange::ToScreenBottom] {
            change_parent_window(change);
            wait(cx, 500).await;
            log(format!(
                "after {change:?}: parent {:?} list {:?}",
                bounds_of(Some(window), cx),
                bounds_of(list, cx)
            ));
        }
        wait(cx, 300).await;
        window
            .update(cx, |_, _, cx| {
                root.update(cx, |root, cx| root.close_list(cx))
            })
            .ok();

        log("scripted: menu, then its submenu");
        window
            .update(cx, |_, window, cx| {
                root.update(cx, |root, cx| root.open_list(Mode::Menu, window, cx))
            })
            .ok();
        wait(cx, 400).await;
        let list = root.read_with(cx, |root, _| root.list.map(|(_, handle)| handle));
        if let Some(list) = list {
            list.update(cx, |list, window, cx| list.open_submenu(window, cx))
                .ok();
        }
        wait(cx, 600).await;
        log("scripted: closing the parent window with both popups open");
        window
            .update(cx, |_, window, _| window.remove_window())
            .ok();
        wait(cx, 600).await;
        log("scripted: done");
        cx.update(|cx| cx.quit());
    })
    .detach();
}

fn main() {
    started();
    let args: Vec<String> = std::env::args().collect();
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    let (run_bench, run_scripted, dark, secondary) = (
        has("--bench"),
        has("--scripted"),
        has("--dark"),
        has("--secondary"),
    );
    let at = args
        .iter()
        .skip_while(|arg| *arg != "--at")
        .nth(1)
        .map(|at| {
            let (x, y) = at.split_once(',').expect("--at x,y");
            point(px(x.parse().unwrap()), px(y.parse().unwrap()))
        });
    gpui_platform::application().run(move |cx: &mut App| {
        if dark {
            cx.set_window_appearance(Some(WindowAppearance::Dark));
        }
        cx.bind_keys([
            KeyBinding::new("down", SelectNext, Some("PopupList")),
            KeyBinding::new("up", SelectPrev, Some("PopupList")),
            KeyBinding::new("enter", Confirm, Some("PopupList")),
            KeyBinding::new("escape", Dismiss, Some("PopupList")),
            KeyBinding::new("right", OpenSubmenu, Some("PopupList")),
            KeyBinding::new("down", SelectNext, Some("SubMenu")),
            KeyBinding::new("up", SelectPrev, Some("SubMenu")),
            KeyBinding::new("enter", Confirm, Some("SubMenu")),
            KeyBinding::new("escape", Dismiss, Some("SubMenu")),
            KeyBinding::new("left", Dismiss, Some("SubMenu")),
            KeyBinding::new("down", SelectNext, Some("Field")),
            KeyBinding::new("up", SelectPrev, Some("Field")),
            KeyBinding::new("enter", Confirm, Some("Field")),
            KeyBinding::new("escape", Dismiss, Some("Field")),
        ]);
        cx.observe_keystrokes(|event, window, _| {
            log(format!(
                "keystroke {:?} in window {:?} -> {:?}",
                event.keystroke.key,
                window.window_handle().window_id(),
                event.action.as_ref().map(|action| action.name()),
            ))
        })
        .detach();
        let primary = cx.primary_display().map(|display| display.id());
        let display = secondary
            .then(|| {
                cx.displays()
                    .into_iter()
                    .map(|display| display.id())
                    .find(|id| Some(*id) != primary)
            })
            .flatten();
        let mut bounds = Bounds::centered(display, size(px(420.), px(180.)), cx);
        if let Some(at) = at {
            bounds.origin = at;
        }
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id: display,
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Anchored popups".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| Root::new(window, cx)),
        );
        cx.activate(true);
        cx.spawn(async move |cx| {
            let window = opening.await?;
            cx.update(|cx| {
                let root = window.root(cx)?;
                if run_bench {
                    bench(root, window.into(), cx);
                } else if run_scripted {
                    scripted(root, window.into(), cx);
                }
                anyhow::Ok(())
            })
        })
        .detach_and_log_err(cx);
    });
}
