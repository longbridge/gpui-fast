//! Screens of buttons that ask whether they are focused, as a component
//! library's do: one of their views changing, the focus moving between them,
//! and the keyboard and the pointer taking turns.

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, FocusHandle, IntoElement, KeyDownEvent,
    Keystroke, Modifiers, MouseMoveEvent, PlatformInput, Render, Window, div, hsla, point,
    prelude::*, px,
};

pub fn scenarios() -> Vec<Box<dyn crate::Scenario>> {
    vec![
        Box::new(Buttons(Step::Change)),
        Box::new(Buttons(Step::MoveFocus)),
        Box::new(Buttons(Step::KeyThenPointer)),
    ]
}

const GROUPS: usize = 50;
const BUTTONS: usize = 20;

#[derive(Clone, Copy)]
enum Step {
    Change,
    MoveFocus,
    KeyThenPointer,
}

struct Buttons(Step);

impl crate::Scenario for Buttons {
    fn name(&self) -> &'static str {
        match self.0 {
            Step::Change => "buttons-change",
            Step::MoveFocus => "buttons-focus",
            Step::KeyThenPointer => "buttons-modality",
        }
    }

    fn description(&self) -> &'static str {
        match self.0 {
            Step::Change => "1,000 buttons in 50 views of 20, one view changing every frame.",
            Step::MoveFocus => "1,000 buttons in 50 views of 20, the focus moving every frame.",
            Step::KeyThenPointer => {
                "1,000 buttons in 50 views of 20, a key and a pointer move in turn."
            }
        }
    }

    fn build(&self, _: &mut Window, cx: &mut App) -> AnyView {
        cx.new(|cx| Screen {
            groups: (0..GROUPS)
                .map(|_| {
                    cx.new(|cx| Group {
                        buttons: (0..BUTTONS)
                            .map(|_| cx.focus_handle().tab_stop(true))
                            .collect(),
                        tick: 0,
                    })
                })
                .collect(),
        })
        .into()
    }

    fn step(&self, root: &AnyView, frame: usize, window: &mut Window, cx: &mut App) {
        let screen: Entity<Screen> = root.clone().downcast().unwrap();
        let group = screen.read(cx).groups[frame % GROUPS].clone();
        match self.0 {
            Step::Change => group.update(cx, |group, cx| {
                group.tick += 1;
                cx.notify();
            }),
            Step::MoveFocus => {
                let button = group.read(cx).buttons[frame % BUTTONS].clone();
                window.focus(&button, cx);
            }
            Step::KeyThenPointer => {
                let input = if frame.is_multiple_of(2) {
                    PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: Keystroke::parse("a").unwrap(),
                        is_held: false,
                        prefer_character_input: false,
                    })
                } else {
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(12.), px(12. + (frame % 4) as f32)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    })
                };
                window.dispatch_event(input, cx);
            }
        }
    }
}

struct Screen {
    groups: Vec<Entity<Group>>,
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .p(px(4.))
            .children(self.groups.iter().cloned())
    }
}

struct Group {
    buttons: Vec<FocusHandle>,
    tick: usize,
}

impl Render for Group {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let tick = self.tick;
        div().flex().flex_wrap().w(px(120.)).gap(px(2.)).children(
            self.buttons.iter().enumerate().map(|(ix, button)| {
                div()
                    .id(ix)
                    .track_focus(button)
                    .size(px(20.))
                    .border_1()
                    .bg(hsla(((ix + tick) % 12) as f32 / 12., 0.4, 0.4, 1.))
                    .hover(|style| style.bg(hsla(0.6, 0.5, 0.5, 1.)))
                    .focus_visible(|style| style.border_color(hsla(0.6, 0.9, 0.6, 1.)))
                    .when(button.is_focused(window), |button| button.opacity(0.9))
            }),
        )
    }
}
