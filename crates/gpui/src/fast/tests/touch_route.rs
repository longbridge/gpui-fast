//! A touch goes to the element that claims it with `on_touch`; an element that
//! also handles taps gets both the touches and the click. See [`crate::fast::touch_route`].

use std::{cell::RefCell, rc::Rc};

use crate::interactive::InputEvent as _;
use crate::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, TestAppContext, TouchEvent, TouchId, TouchPhase,
    Window, div, point, px,
};

struct TouchProbe {
    seen: Rc<RefCell<Vec<String>>>,
    with_click: bool,
}

impl Render for TouchProbe {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let (touches, clicks) = (self.seen.clone(), self.seen.clone());
        let probe = div()
            .id("probe")
            .w(px(50.))
            .h(px(50.))
            .on_touch(move |event, _, _| touches.borrow_mut().push(format!("{:?}", event.phase)));
        div().size_full().child(if self.with_click {
            probe.on_click(move |_, _, _| clicks.borrow_mut().push("click".into()))
        } else {
            probe
        })
    }
}

#[crate::test]
fn on_touch_claims_touches_but_shares_them_with_a_clicking_element(cx: &mut TestAppContext) {
    let touch = |phase, x: f32| {
        TouchEvent {
            id: TouchId(1),
            phase,
            position: point(px(x), px(10.)),
            predicted_position: None,
            force: None,
        }
        .to_platform_input()
    };
    let rows: [(&str, bool, f32, &[&str]); 3] = [
        ("tap on_touch element", false, 10., &["Started", "Ended"]),
        ("tap beside it", false, 75., &[]),
        (
            "on_click on the same element still gets the tap, and on_touch the touches",
            true,
            10.,
            &["Started", "Ended", "click"],
        ),
    ];
    for (name, with_click, x, expected) in rows {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let seen = seen.clone();
            move |_, _| TouchProbe { seen, with_click }
        });
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            cx.update_window(window.into(), |_, window, cx| {
                window.dispatch_event(touch(phase, x), cx);
                window.draw(cx).clear(cx);
            })
            .unwrap();
        }
        assert_eq!(*seen.borrow(), expected, "{name}");
    }
}
