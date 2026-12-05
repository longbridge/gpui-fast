//! `Deferred::beyond_window`: a menu, a submenu, a hint and a card in the
//! window's own element tree, shown past the window's edges.
//!
//! - "Menu" opens a 30-row list below the button, past the window's bottom
//!   edge. Rows highlight on hover, the list scrolls with the wheel, a click
//!   picks a row. "More" opens a submenu beside the list, shown above it.
//!   The menu closes through `on_mouse_down_out`, registered inside it: on a
//!   click in the window, and, through the press the platform reports, on a
//!   click on the title bar, the desktop or another application. A click on
//!   the menu's shadow goes through to whatever is below it.
//! - Hovering "Hint" shows a hint below the window, which takes no input.
//! - "Card" opens a card beside the window's right edge, placed by a small
//!   positioning element of the example's own (not `anchored`), which reads
//!   `Window::beyond_window_area`. A click outside it closes it.
//! - A clock next to the menu ticks, so the menu is drawn from last frame
//!   while the clock draws.
//! - Below them, a text field (focused at start) and a key box, both
//!   focusable, with a ring while focused. Each logs `focus`, `blur` and every
//!   key event it gets. The text field shows a blinking caret while it has
//!   focus and the window is active, takes typed text and IME composition
//!   (the marked text underlined), and moves its caret with Left, Right, Home,
//!   End and Backspace. A click focuses either; Tab moves between them.
//! - With the menu open, keys still go to the focused element's path, which
//!   the menu is not on: the window's root catches them first and hands
//!   Up/Down (move the highlighted row), Enter (pick it, logged as a click
//!   pick is), Escape (close the menu), Right on "More" (open the submenu) and,
//!   in the submenu, Up/Down/Enter and Left or Escape (back to the menu) to the
//!   menu. The menu has no focus handle of its own; focus stays where it was.
//!   While the text field composes, keys go to the IME instead.
//! - Logged too: window activation (`window active`, `window inactive`), and
//!   focus leaving every element (`focus lost`). The text field logs what the
//!   IME does to it (`marked`, `committed`, `unmarked`).
//!
//! Every log line starts with the UTC time of day, `HH:MM:SS.mmm`.
//!
//! Flags: `--in-window` keeps everything in the window, for comparison;
//! `--secondary` opens on a display other than the primary one; `--bench`
//! opens and closes the menu 12 times; `--stats` logs once a second how
//! often the menu rendered and whether its list composited a scroll layer;
//! `--dark` shows the example dark whatever the system's appearance.
//!
//! `RUST_LOG=<level>` prints log records at that level or above to stderr;
//! `RUST_LOG=<target>=<level>` only those whose target starts with
//! `<target>`, e.g. `gpui_windows::fast::popup_host=debug`.
//!
//! `--perf <case>` measures what a frame costs on the main thread, with
//! the clock ticking every frame, over 300 frames after 60, and quits:
//! `idle` (nothing open), `menu` (the menu open), `hint` (the hint shown),
//! `scroll` (the menu open, its list scrolled every frame).
//!
//! ```text
//! cargo run -p gpui_perf --example beyond_window --release -- --perf menu
//! ```

extern crate gpui_fast as gpui;
extern crate gpui_platform_fast as gpui_platform;

use gpui::{
    Anchor, AnyElement, App, Bounds, Context, Element, ElementId, Entity, GlobalElementId, Hsla,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, Pixels, Render, Role, ScrollHandle,
    SharedString, Window, WindowAppearance, WindowBounds, WindowOptions, anchored, canvas,
    deferred, div, point, prelude::*, px, rgb, size,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

const ROWS: usize = 30;
const ROW_HEIGHT: f32 = 24.;
const LIST_HEIGHT: f32 = 346.;
/// The row that opens the submenu.
const MORE_ROW: usize = 2;
const SUBMENU: [&str; 3] = ["Copy", "Share", "Export"];

const WARMUP_FRAMES: usize = 60;
const MEASURED_FRAMES: usize = 300;

/// The logger `RUST_LOG` asks for, if it does.
struct StderrLog {
    target: String,
}

impl log::Log for StderrLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with(&self.target)
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "{} [{} {}] {}",
                time_of_day(),
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

fn install_log() {
    let Ok(filter) = std::env::var("RUST_LOG") else {
        return;
    };
    let (target, level) = filter.rsplit_once('=').unwrap_or(("", &filter));
    let Ok(level) = level.parse::<log::LevelFilter>() else {
        return;
    };
    let target = target.to_string();
    if log::set_boxed_logger(Box::new(StderrLog { target })).is_ok() {
        log::set_max_level(level);
    }
}

fn log(message: impl AsRef<str>) {
    eprintln!("{} [beyond_window] {}", time_of_day(), message.as_ref());
}

/// The UTC time of day, `HH:MM:SS.mmm`, to line logs up with other tools'.
fn time_of_day() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let (seconds, millis) = (now.as_secs() % 86_400, now.subsec_millis());
    format!(
        "{:02}:{:02}:{:02}.{millis:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn has_flag(flag: &str) -> bool {
    std::env::args().any(|arg| arg == flag)
}

/// `--in-window` keeps everything in the window, for comparison.
fn beyond() -> bool {
    !has_flag("--in-window")
}

#[derive(Clone, Copy)]
struct Theme {
    window: Hsla,
    text: Hsla,
    muted: Hsla,
    surface: Hsla,
    border: Hsla,
    hover: Hsla,
    highlight: Hsla,
    hint: Hsla,
    hint_text: Hsla,
    /// The focus ring.
    ring: Hsla,
}

impl Theme {
    fn of(window: &Window) -> Self {
        match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                window: rgb(0x1e1f22).into(),
                text: rgb(0xe6e6e6).into(),
                muted: rgb(0x9a9ca3).into(),
                surface: rgb(0x2b2d31).into(),
                border: rgb(0x43464d).into(),
                hover: rgb(0x363a43).into(),
                highlight: rgb(0x2f4a7a).into(),
                hint: rgb(0xe6e6e6).into(),
                hint_text: rgb(0x1e1f22).into(),
                ring: rgb(0x4f8cff).into(),
            },
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self {
                window: rgb(0xf4f4f4).into(),
                text: rgb(0x202020).into(),
                muted: rgb(0x6b6b6b).into(),
                surface: rgb(0xffffff).into(),
                border: rgb(0xc8c8c8).into(),
                hover: rgb(0xeef3ff).into(),
                highlight: rgb(0xdbe7ff).into(),
                hint: rgb(0x2b2b2b).into(),
                hint_text: rgb(0xf4f4f4).into(),
                ring: rgb(0x2f6fe0).into(),
            },
        }
    }
}

struct Root {
    menu: Entity<MenuButton>,
    hint: Entity<Hint>,
    card: Entity<Card>,
    clock: Entity<Clock>,
    /// The focus row, `None` under `--perf`.
    keyboard: Option<Entity<keyboard::Keyboard>>,
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let menu = self.menu.clone();
        let keyboard = self.keyboard.clone();
        div()
            .id("root")
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(theme.window)
            .text_sm()
            .text_color(theme.text)
            .on_mouse_down(MouseButton::Left, |event, _, _| {
                log(format!("window content pressed at {:?}", event.position))
            })
            // First on the focused element's path, so that the menu, which
            // is not on it, gets its keys.
            .capture_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                if window.focused(cx).is_none() {
                    log(format!(
                        "key down {} with nothing focused",
                        keyboard::describe(keystroke)
                    ));
                }
                if keyboard
                    .as_ref()
                    .is_some_and(|keyboard| keyboard.read(cx).composing())
                {
                    return;
                }
                if menu.update(cx, |menu, cx| menu.key(keystroke, cx)) {
                    log(format!("menu: key down {}", keyboard::describe(keystroke)));
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .child(self.menu.clone())
                    .child(self.hint.clone())
                    .child(self.card.clone())
                    .child(self.clock.clone()),
            )
            .child(
                div()
                    .text_color(theme.muted)
                    .child("The menu opens past the window's bottom edge."),
            )
            .children(self.keyboard.clone())
    }
}

/// Renders itself again on every tick: the menu next to it is drawn from
/// last frame meanwhile.
struct Clock {
    ticks: u64,
}

impl Render for Clock {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .text_color(Theme::of(window).muted)
            .child(format!("tick {}", self.ticks))
    }
}

/// A badge that shows a hint below the window while hovered.
struct Hint {
    shown: bool,
    /// Shown whatever the pointer does (`--perf hint`).
    pinned: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl Render for Hint {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let bounds = self.bounds.clone();
        div()
            .child(
                div()
                    .id("hint-badge")
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .child("Hint")
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.shown = *hovered;
                        cx.notify();
                    })),
            )
            .when(self.shown || self.pinned, |this| {
                this.child(
                    deferred(
                        anchored()
                            .attach(self.bounds.get(), Anchor::BottomLeft)
                            .anchor(Anchor::TopLeft)
                            .offset(point(px(0.), px(120.)))
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .bg(theme.hint)
                                    .text_color(theme.hint_text)
                                    .shadow_md()
                                    .child("A hint below the window; it takes no input"),
                            ),
                    )
                    .when(beyond(), |this| this.beyond_window()),
                )
            })
    }
}

struct MenuButton {
    open: bool,
    submenu_open: bool,
    highlighted: Option<usize>,
    /// The submenu's highlighted item.
    sub_highlighted: Option<usize>,
    selected: Option<SharedString>,
    button_bounds: Rc<Cell<Bounds<Pixels>>>,
    more_bounds: Rc<Cell<Bounds<Pixels>>>,
    submenu_bounds: Rc<Cell<Bounds<Pixels>>>,
    rows: ScrollHandle,
    renders: u64,
}

impl MenuButton {
    fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.open != open {
            log(if open { "menu opened" } else { "menu closed" });
            self.open = open;
            self.submenu_open = false;
            self.sub_highlighted = None;
            cx.notify();
        }
    }

    fn set_submenu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.submenu_open != open {
            log(if open {
                "submenu opened"
            } else {
                "submenu closed"
            });
            self.submenu_open = open;
            self.sub_highlighted = None;
            cx.notify();
        }
    }

    /// A key the window's root hands over while the menu is open: Up and
    /// Down move the highlighted row, Enter picks it, Escape closes the menu,
    /// Right (or Enter) on "More" opens the submenu, where Left or Escape goes
    /// back. Returns whether the key was the menu's.
    fn key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        if !self.open || keystroke.modifiers.modified() {
            return false;
        }
        let key = keystroke.key.as_str();
        if self.submenu_open {
            match key {
                "up" | "down" => {
                    self.sub_highlighted = Some(step(self.sub_highlighted, key, SUBMENU.len()));
                    cx.notify();
                }
                "enter" => {
                    if let Some(item) = self.sub_highlighted {
                        self.pick(SUBMENU[item].to_string(), cx);
                    }
                }
                "left" | "escape" => self.set_submenu_open(false, cx),
                _ => return false,
            }
            return true;
        }
        match key {
            "up" | "down" => {
                let row = step(self.highlighted, key, ROWS);
                self.highlighted = Some(row);
                self.rows.scroll_to_item(row);
                cx.notify();
            }
            "enter" | "right" if self.highlighted == Some(MORE_ROW) => {
                self.set_submenu_open(true, cx);
                self.sub_highlighted = Some(0);
            }
            "enter" => {
                if let Some(row) = self.highlighted {
                    self.pick(format!("row {}", row + 1), cx);
                }
            }
            "escape" => self.set_open(false, cx),
            _ => return false,
        }
        true
    }

    fn pick(&mut self, label: String, cx: &mut Context<Self>) {
        log(format!("picked {label}"));
        self.selected = Some(label.into());
        self.set_open(false, cx);
    }

    fn submenu(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = self.submenu_bounds.clone();
        let highlighted = self.sub_highlighted;
        anchored()
            .attach(self.more_bounds.get(), Anchor::TopRight)
            .anchor(Anchor::TopLeft)
            .offset(point(px(4.), px(-6.)))
            .child(
                div()
                    .id("submenu")
                    .w(px(160.))
                    .py(px(6.))
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .shadow_lg()
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .children(SUBMENU.into_iter().enumerate().map(|(index, item)| {
                        div()
                            .id(item)
                            .h(px(ROW_HEIGHT))
                            .px_2()
                            .flex()
                            .items_center()
                            .when(highlighted == Some(index), |this| this.bg(theme.highlight))
                            .hover(move |style| style.bg(theme.hover))
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if this.sub_highlighted != Some(index) {
                                    this.sub_highlighted = Some(index);
                                    cx.notify();
                                }
                            }))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.pick(item.to_string(), cx)),
                            )
                            .child(item)
                    })),
            )
    }

    fn menu(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let highlighted = self.highlighted;
        let submenu_bounds = self.submenu_bounds.clone();
        let more_bounds = self.more_bounds.clone();
        anchored()
            .attach(self.button_bounds.get(), Anchor::BottomLeft)
            .anchor(Anchor::TopLeft)
            .offset(point(px(0.), px(4.)))
            .snap_to_window_with_margin(px(8.))
            .child(
                div()
                    .id("menu")
                    .w(px(220.))
                    .h(px(LIST_HEIGHT + 14.))
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .shadow_lg()
                    .overflow_hidden()
                    // Inside the deferred layer, so that a press the window
                    // cannot see reaches it.
                    .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        if this.submenu_open && submenu_bounds.get().contains(&event.position) {
                            return;
                        }
                        log(format!("pressed outside the menu at {:?}", event.position));
                        this.set_open(false, cx);
                    }))
                    .child(
                        div()
                            .id("rows")
                            .role(Role::Menu)
                            .aria_label("Menu")
                            .track_scroll(&self.rows)
                            .w_full()
                            .h(px(LIST_HEIGHT))
                            .overflow_y_scroll()
                            // A solid background of its own, clear of the
                            // rounded corners: a scroll layer bakes it into
                            // its tiles.
                            .my(px(6.))
                            .bg(theme.surface)
                            .children((0..ROWS).map(|row| {
                                let more_bounds = more_bounds.clone();
                                div()
                                    .id(row)
                                    .role(Role::MenuItem)
                                    .aria_label(if row == MORE_ROW {
                                        SharedString::from("More")
                                    } else {
                                        format!("Row {}", row + 1).into()
                                    })
                                    .h(px(ROW_HEIGHT))
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .when(highlighted == Some(row), |this| this.bg(theme.highlight))
                                    .hover(move |style| style.bg(theme.hover))
                                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                        if this.highlighted != Some(row) {
                                            this.highlighted = Some(row);
                                            cx.notify();
                                        }
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if row == MORE_ROW {
                                            let open = !this.submenu_open;
                                            this.set_submenu_open(open, cx);
                                        } else {
                                            this.pick(format!("row {}", row + 1), cx);
                                        }
                                    }))
                                    .when(row == MORE_ROW, |this| {
                                        this.child("More").child("›").child(
                                            canvas(
                                                move |b, _, _| more_bounds.set(b),
                                                |_, _, _, _| {},
                                            )
                                            .absolute()
                                            .top_0()
                                            .left_0()
                                            .size_full(),
                                        )
                                    })
                                    .when(row != MORE_ROW, |this| {
                                        this.child(format!("Row {}", row + 1))
                                    })
                            })),
                    )
                    // Deferred, out of the menu's clipping, and shown above
                    // the menu it was opened from.
                    .when(self.submenu_open, |this| {
                        this.child(
                            deferred(self.submenu(theme, cx))
                                .with_priority(2)
                                .when(beyond(), |this| this.beyond_window()),
                        )
                    }),
            )
    }
}

impl Render for MenuButton {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let theme = Theme::of(window);
        let bounds = self.button_bounds.clone();
        let label: SharedString = match &self.selected {
            Some(selected) => format!("Menu ({selected})").into(),
            None => "Menu".into(),
        };
        div()
            .child(
                div()
                    .id("menu-button")
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .relative()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .child(label)
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            let open = !this.open;
                            this.set_open(open, cx);
                        }),
                    ),
            )
            .when(self.open, |this| {
                this.child(
                    deferred(self.menu(theme, cx))
                        .with_priority(1)
                        .when(beyond(), |this| this.beyond_window()),
                )
            })
    }
}

/// A badge that opens a card beside the window's right edge, placed by
/// [`BesideWindow`].
struct Card {
    open: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl Render for Card {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let bounds = self.bounds.clone();
        div()
            .child(
                div()
                    .id("card-badge")
                    .role(Role::Button)
                    .aria_label("Card")
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .child("Card")
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open = !this.open;
                            log(if this.open {
                                "card opened"
                            } else {
                                "card closed"
                            });
                            cx.notify();
                        }),
                    ),
            )
            .when(self.open, |this| {
                // Out of the row's flow, as `anchored` is: it is placed on
                // its own.
                let card = div()
                    .id("card")
                    .absolute()
                    .w(px(200.))
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        log(format!("pressed outside the card at {:?}", event.position));
                        this.open = false;
                        cx.notify();
                    }))
                    .child("Placed by the example's own element, beside the window's right edge.");
                this.child(
                    deferred(BesideWindow {
                        top: self.bounds.get().top(),
                        child: card.into_any_element(),
                    })
                    .with_priority(1)
                    .when(beyond(), |this| this.beyond_window()),
                )
            })
    }
}

/// A positioning element of the example's own, not `anchored`: it puts its
/// child 8px past the window's right edge at `top`, kept inside the area the
/// layer may be placed in, which is the window when it is not shown beyond
/// it.
struct BesideWindow {
    top: Pixels,
    child: AnyElement,
}

impl Element for BesideWindow {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        let area = window.beyond_window_area().unwrap_or(viewport);
        let size = bounds.size;
        let x = (viewport.right() + px(8.)).min(area.right() - size.width);
        let y = self.top.clamp(area.top(), area.bottom() - size.height);
        let offset = point(x, y) - bounds.origin;
        window.with_element_offset(offset, |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

async fn wait(cx: &mut gpui::AsyncApp, millis: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(millis))
        .await;
}

fn bench(menu: Entity<MenuButton>, cx: &mut App) {
    cx.spawn(async move |cx| {
        wait(cx, 800).await;
        for _ in 0..12 {
            menu.update(cx, |menu, cx| menu.set_open(true, cx));
            wait(cx, 400).await;
            menu.update(cx, |menu, cx| menu.set_open(false, cx));
            wait(cx, 250).await;
        }
        log("bench done");
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// The row Up or Down moves to from `current`, of `len`; from none, the
/// first or the last.
fn step(current: Option<usize>, key: &str, len: usize) -> usize {
    match (current, key) {
        (None, "down") => 0,
        (None, _) => len - 1,
        (Some(row), "down") => (row + 1).min(len - 1),
        (Some(row), _) => row.saturating_sub(1),
    }
}

/// What `--perf` measures.
#[derive(Clone, Copy, PartialEq)]
enum Case {
    Idle,
    Menu,
    Hint,
    Scroll,
}

impl Case {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "idle" => Self::Idle,
            "menu" => Self::Menu,
            "hint" => Self::Hint,
            "scroll" => Self::Scroll,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Menu => "menu",
            Self::Hint => "hint",
            Self::Scroll => "scroll",
        }
    }
}

struct Perf {
    case: Case,
    frames: usize,
    last: Option<(Instant, Duration)>,
    cpu: Vec<Duration>,
    wall: Vec<Duration>,
}

/// One frame of `--perf`: notes what the last frame took, then ticks the
/// clock (and scrolls the list) for the next.
fn perf_frame(
    perf: Rc<RefCell<Perf>>,
    menu: Entity<MenuButton>,
    clock: Entity<Clock>,
    window: &mut Window,
    cx: &mut App,
) {
    let now = (Instant::now(), main_thread_cpu_time().unwrap_or_default());
    let done = {
        let mut perf = perf.borrow_mut();
        perf.frames += 1;
        if perf.frames > WARMUP_FRAMES
            && let Some((wall, cpu)) = perf.last
        {
            perf.wall.push(now.0 - wall);
            perf.cpu.push(now.1 - cpu);
        }
        perf.last = Some(now);
        perf.frames > WARMUP_FRAMES + MEASURED_FRAMES
    };
    if done {
        report(&perf.borrow());
        cx.quit();
        return;
    }
    let frame = perf.borrow().frames;
    clock.update(cx, |clock, cx| {
        clock.ticks += 1;
        cx.notify();
    });
    if perf.borrow().case == Case::Scroll {
        menu.update(cx, |menu, cx| {
            let travel = ROWS as f32 * ROW_HEIGHT - LIST_HEIGHT;
            let step = (frame as f32 * 3.) % (2. * travel);
            let offset = if step < travel {
                step
            } else {
                2. * travel - step
            };
            menu.rows.set_offset(point(px(0.), px(-offset)));
            cx.notify();
        });
    }
    window.on_next_frame(move |window, cx| perf_frame(perf, menu, clock, window, cx));
}

fn report(perf: &Perf) {
    let stats = |samples: &[Duration]| {
        let mut sorted = samples.to_vec();
        sorted.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let mean = ms(sorted.iter().sum::<Duration>()) / sorted.len().max(1) as f64;
        let at = |p: f64| ms(sorted[((sorted.len() - 1) as f64 * p).round() as usize]);
        (mean, at(0.5), at(0.95))
    };
    let (cpu_mean, cpu_p50, cpu_p95) = stats(&perf.cpu);
    let (wall_mean, ..) = stats(&perf.wall);
    println!(
        "{:<7} {:<10} main cpu {cpu_mean:6.3} ms/frame (p50 {cpu_p50:6.3}, p95 {cpu_p95:6.3}), \
         frame interval {wall_mean:6.2} ms, over {} frames",
        perf.case.name(),
        if beyond() { "beyond" } else { "in-window" },
        perf.cpu.len(),
    );
}

#[cfg(unix)]
fn main_thread_cpu_time() -> Option<Duration> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: `clock_gettime` fills in the whole struct when it returns 0.
    let time = unsafe {
        if libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) != 0 {
            return None;
        }
        time.assume_init()
    };
    Some(Duration::new(time.tv_sec as u64, time.tv_nsec as u32))
}

#[cfg(not(unix))]
fn main_thread_cpu_time() -> Option<Duration> {
    None
}

fn main() {
    install_log();
    let args: Vec<String> = std::env::args().collect();
    let perf_case = args.iter().position(|arg| arg == "--perf").map(|index| {
        args.get(index + 1)
            .and_then(|name| Case::parse(name))
            .expect("--perf idle|menu|hint|scroll")
    });
    let (run_bench, secondary, stats) = (
        has_flag("--bench"),
        has_flag("--secondary"),
        has_flag("--stats"),
    );
    gpui_platform::application().run(move |cx: &mut App| {
        if has_flag("--dark") {
            cx.set_window_appearance(Some(WindowAppearance::Dark));
        }
        let primary = cx.primary_display().map(|display| display.id());
        let display = secondary
            .then(|| {
                cx.displays()
                    .into_iter()
                    .map(|display| display.id())
                    .find(|id| Some(*id) != primary)
            })
            .flatten();
        let bounds = Bounds::centered(display, size(px(420.), px(180.)), cx);
        let mut views = None;
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    display_id: display,
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("Beyond the window".into()),
                        ..Default::default()
                    }),
                    // Not capped while unfocused, so that `--perf` does not
                    // depend on focus.
                    inactive_frame_interval: None,
                    ..Default::default()
                },
                |window, cx| {
                    let menu = cx.new(|_| MenuButton {
                        open: matches!(perf_case, Some(Case::Menu | Case::Scroll)),
                        submenu_open: false,
                        highlighted: None,
                        sub_highlighted: None,
                        selected: None,
                        button_bounds: Rc::default(),
                        more_bounds: Rc::default(),
                        submenu_bounds: Rc::default(),
                        rows: ScrollHandle::new(),
                        renders: 0,
                    });
                    let hint = cx.new(|_| Hint {
                        shown: false,
                        pinned: perf_case == Some(Case::Hint),
                        bounds: Rc::default(),
                    });
                    // Out of `--perf`'s frames: its caret blinks.
                    let keyboard = perf_case
                        .is_none()
                        .then(|| cx.new(|cx| keyboard::Keyboard::new(window, cx)));
                    let clock = cx.new(|cx| {
                        if perf_case.is_none() {
                            cx.spawn(async move |clock: gpui::WeakEntity<Clock>, cx| {
                                loop {
                                    wait(cx, 250).await;
                                    let ticked = clock.update(cx, |clock, cx| {
                                        clock.ticks += 1;
                                        cx.notify();
                                    });
                                    if ticked.is_err() {
                                        break;
                                    }
                                }
                            })
                            .detach();
                        }
                        Clock { ticks: 0 }
                    });
                    let card = cx.new(|_| Card {
                        open: false,
                        bounds: Rc::default(),
                    });
                    views = Some((menu.clone(), clock.clone()));
                    cx.new(|_| Root {
                        menu,
                        hint,
                        card,
                        clock,
                        keyboard,
                    })
                },
            )
            .unwrap();
        cx.activate(true);
        let (menu, clock) = views.unwrap();
        let window: gpui::AnyWindowHandle = window.into();
        if let Some(case) = perf_case {
            let perf = Rc::new(RefCell::new(Perf {
                case,
                frames: 0,
                last: None,
                cpu: Vec::with_capacity(MEASURED_FRAMES),
                wall: Vec::with_capacity(MEASURED_FRAMES),
            }));
            window
                .update(cx, |_, window, _| {
                    window
                        .on_next_frame(move |window, cx| perf_frame(perf, menu, clock, window, cx));
                })
                .ok();
            return;
        }
        if stats {
            let menu = menu.clone();
            cx.spawn(async move |cx| {
                loop {
                    wait(cx, 1000).await;
                    let Ok((renders, stats)) = window.update(cx, |_, window, cx| {
                        (menu.read(cx).renders, window.layout_stats())
                    }) else {
                        break;
                    };
                    log(format!(
                        "menu rendered {renders} times; scroll layer frames composited {}, \
                         repainted {}",
                        stats.layer_frames_composited, stats.layer_frames_repainted
                    ));
                }
            })
            .detach();
        }
        if run_bench {
            bench(menu, cx);
        }
    });
}

/// The focus row: a single-line text field and a key box, both focusable.
mod keyboard {
    use super::{Theme, log, wait};
    use gpui::{
        App, Bounds, Context, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
        FocusHandle, GlobalElementId, InspectorElementId, KeyDownEvent, KeyUpEvent, Keystroke,
        LayoutId, MouseButton, MouseDownEvent, Pixels, Render, ShapedLine, SharedString, Style,
        Subscription, Task, TextRun, UTF16Selection, UnderlineStyle, Window, div, fill, point,
        prelude::*, px, relative, size,
    };
    use std::ops::Range;

    /// A keystroke for the log, e.g. `shift-a ("A")`.
    pub(super) fn describe(keystroke: &Keystroke) -> String {
        let modifiers = &keystroke.modifiers;
        let mut text = String::new();
        for (held, name) in [
            (modifiers.control, "ctrl-"),
            (modifiers.alt, "alt-"),
            (modifiers.shift, "shift-"),
            (modifiers.platform, "platform-"),
            (modifiers.function, "fn-"),
        ] {
            if held {
                text.push_str(name);
            }
        }
        text.push_str(&keystroke.key);
        if let Some(key_char) = &keystroke.key_char {
            text.push_str(&format!(" ({key_char:?})"));
        }
        text
    }

    pub(super) struct Keyboard {
        field: FocusHandle,
        keys: FocusHandle,
        text: String,
        /// The caret, a byte offset into `text`.
        caret: usize,
        /// The composition in progress, a byte range of `text`.
        marked: Option<Range<usize>>,
        /// What the key box shows.
        last_key: Option<SharedString>,
        caret_shown: bool,
        blink: Option<Task<()>>,
        /// The line and bounds the text field was last painted with.
        line: Option<(ShapedLine, Bounds<Pixels>)>,
        _subscriptions: Vec<Subscription>,
    }

    impl Keyboard {
        pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            let field = cx.focus_handle();
            let keys = cx.focus_handle();
            let subscriptions = vec![
                cx.on_focus(&field, window, |this, _, cx| {
                    log("focus text field");
                    this.blink(cx);
                }),
                cx.on_blur(&field, window, |this, _, cx| {
                    log("blur text field");
                    this.blink = None;
                    cx.notify();
                }),
                cx.on_focus(&keys, window, |_, _, _| log("focus key box")),
                cx.on_blur(&keys, window, |_, _, _| log("blur key box")),
                cx.on_focus_lost(window, |_, _, _| {
                    log("focus lost: nothing in the window is focused")
                }),
                cx.observe_window_activation(window, |this, window, cx| {
                    log(if window.is_window_active() {
                        "window active"
                    } else {
                        "window inactive"
                    });
                    this.caret_shown = true;
                    cx.notify();
                }),
            ];
            window.focus(&field, cx);
            log("text field focused at start");
            let mut this = Self {
                field,
                keys,
                text: String::new(),
                caret: 0,
                marked: None,
                last_key: None,
                caret_shown: true,
                blink: None,
                line: None,
                _subscriptions: subscriptions,
            };
            this.blink(cx);
            this
        }

        /// Whether the text field is composing: its keys are the IME's then.
        pub(super) fn composing(&self) -> bool {
            self.marked.is_some()
        }

        /// Shows the caret, and blinks it from now on.
        fn blink(&mut self, cx: &mut Context<Self>) {
            self.caret_shown = true;
            self.blink = Some(cx.spawn(async move |this, cx| {
                loop {
                    wait(cx, 500).await;
                    let blinked = this.update(cx, |this: &mut Self, cx| {
                        this.caret_shown = !this.caret_shown;
                        cx.notify();
                    });
                    if blinked.is_err() {
                        break;
                    }
                }
            }));
            cx.notify();
        }

        fn previous(&self, offset: usize) -> usize {
            self.text[..offset]
                .chars()
                .next_back()
                .map_or(0, |c| offset - c.len_utf8())
        }

        fn next(&self, offset: usize) -> usize {
            self.text[offset..]
                .chars()
                .next()
                .map_or(offset, |c| offset + c.len_utf8())
        }

        fn field_key_down(
            &mut self,
            event: &KeyDownEvent,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            log(format!(
                "text field: key down {}",
                describe(&event.keystroke)
            ));
            if self.marked.is_some() || event.keystroke.modifiers.modified() {
                return;
            }
            let caret = match event.keystroke.key.as_str() {
                "left" => self.previous(self.caret),
                "right" => self.next(self.caret),
                "home" => 0,
                "end" => self.text.len(),
                "backspace" => {
                    let start = self.previous(self.caret);
                    self.text.replace_range(start..self.caret, "");
                    window.notify_text_input_changed(&self.field);
                    start
                }
                _ => return,
            };
            cx.stop_propagation();
            self.caret = caret;
            window.notify_text_selection_changed(&self.field);
            self.blink(cx);
        }

        fn field_mouse_down(
            &mut self,
            event: &MouseDownEvent,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            if self.marked.is_some() || self.text.is_empty() {
                return;
            }
            if let Some((line, bounds)) = &self.line {
                self.caret = line.closest_index_for_x(event.position.x - bounds.left());
                window.notify_text_selection_changed(&self.field);
                self.blink(cx);
            }
        }

        fn keys_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
            let key = describe(&event.keystroke);
            log(format!("key box: key down {key}"));
            self.last_key = Some(key.into());
            cx.notify();
        }

        fn to_utf16(&self, offset: usize) -> usize {
            self.text[..offset].encode_utf16().count()
        }

        fn from_utf16(&self, offset: usize) -> usize {
            let mut utf16 = 0;
            for (index, c) in self.text.char_indices() {
                if utf16 >= offset {
                    return index;
                }
                utf16 += c.len_utf16();
            }
            self.text.len()
        }

        fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
            self.from_utf16(range.start)..self.from_utf16(range.end)
        }

        /// Replaces `range` (or the composition, or the caret) with `text`,
        /// and returns where it went.
        fn replace(&mut self, range: Option<Range<usize>>, text: &str) -> Range<usize> {
            let range = range
                .map(|range| self.range_from_utf16(&range))
                .or(self.marked.clone())
                .unwrap_or(self.caret..self.caret);
            // A single line.
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            self.text.replace_range(range.clone(), &text);
            range.start..range.start + text.len()
        }
    }

    impl EntityInputHandler for Keyboard {
        fn text_for_range(
            &mut self,
            range: Range<usize>,
            adjusted_range: &mut Option<Range<usize>>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<String> {
            let range = self.range_from_utf16(&range);
            adjusted_range.replace(self.to_utf16(range.start)..self.to_utf16(range.end));
            Some(self.text[range].to_string())
        }

        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<UTF16Selection> {
            let caret = self.to_utf16(self.caret);
            Some(UTF16Selection {
                range: caret..caret,
                reversed: false,
            })
        }

        fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
            self.marked
                .as_ref()
                .map(|range| self.to_utf16(range.start)..self.to_utf16(range.end))
        }

        fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            if let Some(range) = self.marked.take() {
                log(format!("text field: unmarked {:?}", &self.text[range]));
            }
            window.notify_text_input_changed(&self.field);
            cx.notify();
        }

        fn replace_text_in_range(
            &mut self,
            range: Option<Range<usize>>,
            text: &str,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            // The composition is replaced when no range is given (as Windows
            // sends a result string), so it is cleared only after the replace.
            let composed = self.marked.is_some();
            let inserted = self.replace(range, text);
            self.marked = None;
            log(format!(
                "text field: {} {:?}",
                if composed { "committed" } else { "typed" },
                &self.text[inserted.clone()]
            ));
            self.caret = inserted.end;
            window.notify_text_input_changed(&self.field);
            self.blink(cx);
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            range: Option<Range<usize>>,
            text: &str,
            selected: Option<Range<usize>>,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let inserted = self.replace(range, text);
            log(format!(
                "text field: marked {:?}",
                &self.text[inserted.clone()]
            ));
            self.caret = match selected {
                Some(selected) => {
                    let start = self.to_utf16(inserted.start);
                    self.from_utf16(start + selected.end)
                        .clamp(inserted.start, inserted.end)
                }
                None => inserted.end,
            };
            self.marked = (!inserted.is_empty()).then_some(inserted);
            window.notify_text_input_changed(&self.field);
            self.blink(cx);
        }

        fn bounds_for_range(
            &mut self,
            range: Range<usize>,
            bounds: Bounds<Pixels>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<Bounds<Pixels>> {
            let range = self.range_from_utf16(&range);
            let x = |offset: usize| match &self.line {
                Some((line, _)) if line.text == self.text => line.x_for_index(offset),
                _ => px(0.),
            };
            Some(Bounds::from_corners(
                point(bounds.left() + x(range.start), bounds.top()),
                point(bounds.left() + x(range.end), bounds.bottom()),
            ))
        }

        fn character_index_for_point(
            &mut self,
            point: gpui::Point<Pixels>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) -> Option<usize> {
            let (line, bounds) = self.line.as_ref()?;
            if line.text != self.text {
                return None;
            }
            let offset = line.closest_index_for_x(bounds.localize(&point)?.x);
            Some(self.to_utf16(offset))
        }
    }

    impl Render for Keyboard {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::of(window);
            let ring = |focused: bool| if focused { theme.ring } else { theme.border };
            let field_focused = self.field.is_focused(window);
            let field = cx.entity();
            div()
                .flex()
                .gap_2()
                .items_center()
                // Tab moves between the two.
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let modifiers = &event.keystroke.modifiers;
                    if event.keystroke.key == "tab"
                        && !(modifiers.control || modifiers.alt || modifiers.platform)
                    {
                        let next = if this.field.is_focused(window) {
                            &this.keys
                        } else {
                            &this.field
                        };
                        window.focus(next, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .id("text-field")
                        .track_focus(&self.field)
                        .w(px(220.))
                        .h(px(28.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded_md()
                        .border_2()
                        .border_color(ring(field_focused))
                        .bg(theme.surface)
                        .on_key_down(cx.listener(Self::field_key_down))
                        .on_key_up(cx.listener(|_, event: &KeyUpEvent, _, _| {
                            log(format!("text field: key up {}", describe(&event.keystroke)))
                        }))
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::field_mouse_down))
                        .child(Line {
                            field,
                            caret: field_focused && window.is_window_active() && self.caret_shown,
                            placeholder: theme.muted,
                            caret_color: theme.ring,
                        }),
                )
                .child(
                    div()
                        .id("key-box")
                        .track_focus(&self.keys)
                        .h(px(28.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded_md()
                        .border_2()
                        .border_color(ring(self.keys.is_focused(window)))
                        .bg(theme.surface)
                        .on_key_down(cx.listener(Self::keys_key_down))
                        .on_key_up(cx.listener(|_, event: &KeyUpEvent, _, _| {
                            log(format!("key box: key up {}", describe(&event.keystroke)))
                        }))
                        .child(self.last_key.clone().unwrap_or("Keys".into())),
                )
        }
    }

    /// The text field's line: its text, the composition underlined, the
    /// caret, and the input handler the platform's text input goes to.
    struct Line {
        field: Entity<Keyboard>,
        caret: bool,
        placeholder: gpui::Hsla,
        caret_color: gpui::Hsla,
    }

    impl Element for Line {
        type RequestLayoutState = ();
        type PrepaintState = Option<ShapedLine>;

        fn id(&self) -> Option<ElementId> {
            None
        }

        fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
            None
        }

        fn request_layout(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, ()) {
            let mut style = Style::default();
            style.size.width = relative(1.).into();
            style.size.height = window.line_height().into();
            (window.request_layout(style, [], cx), ())
        }

        fn prepaint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            window: &mut Window,
            cx: &mut App,
        ) -> Option<ShapedLine> {
            let field = self.field.read(cx);
            let style = window.text_style();
            let (text, color) = if field.text.is_empty() {
                (SharedString::from("Type here"), self.placeholder)
            } else {
                (SharedString::from(field.text.clone()), style.color)
            };
            let run = TextRun {
                len: text.len(),
                font: style.font(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs = match &field.marked {
                Some(marked) => [
                    (0..marked.start, None),
                    (
                        marked.clone(),
                        Some(UnderlineStyle {
                            color: Some(color),
                            thickness: px(1.),
                            wavy: false,
                        }),
                    ),
                    (marked.end..text.len(), None),
                ]
                .into_iter()
                .filter(|(range, _)| !range.is_empty())
                .map(|(range, underline)| TextRun {
                    len: range.len(),
                    underline,
                    ..run.clone()
                })
                .collect(),
                None => vec![run],
            };
            let font_size = style.font_size.to_pixels(window.rem_size());
            Some(
                window
                    .text_system()
                    .shape_line(text, font_size, &runs, None),
            )
        }

        fn paint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            bounds: Bounds<Pixels>,
            _: &mut (),
            line: &mut Option<ShapedLine>,
            window: &mut Window,
            cx: &mut App,
        ) {
            let Some(line) = line.take() else {
                return;
            };
            let (focus, text, caret) = {
                let field = self.field.read(cx);
                (field.field.clone(), field.text.clone(), field.caret)
            };
            window.handle_input(
                &focus,
                ElementInputHandler::new(bounds, self.field.clone()),
                cx,
            );
            line.paint(
                bounds.origin,
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            )
            .ok();
            if self.caret {
                let x = if text.is_empty() {
                    px(0.)
                } else {
                    line.x_for_index(caret)
                };
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.left() + x, bounds.top()),
                        size(px(2.), bounds.size.height),
                    ),
                    self.caret_color,
                ));
            }
            self.field
                .update(cx, |field, _| field.line = Some((line, bounds)));
        }
    }
}
