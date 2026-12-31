//! Whether the pointer is in the window, for hit testing.
//!
//! `MouseExited` carries the exit position, which lies on the window edge and
//! so is still inside hitboxes flush with that edge (such as maximized title
//! bar buttons on X11). Hit testing ignores the last position from the exit
//! until the next pointer event, so those hitboxes stop showing as hovered.

use crate::{
    DispatchPhase, FileDropEvent, Frame, HitTest, Interactivity, MouseExitEvent, MouseMoveEvent,
    Overflow, PlatformInput, StyleRefinement, Window,
};
use refineable::IsEmpty as _;

/// Records whether `event` moves the pointer out of the window or back in.
pub(crate) fn note_input(window: &mut Window, event: &PlatformInput) {
    match event {
        PlatformInput::MouseExited(_) => window.fast_pointer_outside = true,
        PlatformInput::KeyDown(_)
        | PlatformInput::KeyUp(_)
        | PlatformInput::ModifiersChanged(_)
        | PlatformInput::MousePressure(_)
        | PlatformInput::FileDrop(FileDropEvent::Exited | FileDropEvent::Ended) => {}
        _ => window.fast_pointer_outside = false,
    }
}

/// Hit tests `frame` at the pointer, or nothing while the pointer is outside.
pub(crate) fn hit_test(window: &Window, frame: &Frame) -> HitTest {
    if window.fast_pointer_outside {
        HitTest::default()
    } else {
        frame.hit_test(window.mouse_position)
    }
}

/// Records the hover state an element paints with, so the next mouse move compares against
/// what is on screen. An element can become hovered without a mouse move (an occluding overlay
/// closes under a still pointer); if the move that leaves it compared against a stale `false`,
/// nothing would be redrawn and the hover style would stay (gpui-kit#4072).
///
/// The pointer can also leave the window straight from a hovered element, with no mouse move
/// outside it first (macOS only sends `MouseExited`). Upstream only updates hover styles on
/// mouse moves, so `hover` and `group_hover` stayed on; clear them on the exit too
/// (gpui-kit#3552).
///
/// An element is laid out by the hover it was last painted with and painted by the current one, so
/// the frame its hover changes in has the text and size of the hover before. Upstream corrects
/// them in the next frame, whatever that is drawn for; a retained subtree would keep them, so
/// what it was laid out by is noted as well. See [`note_laid_out_hover`].
pub(crate) fn note_painted_hover(
    interactivity: &Interactivity,
    state: &Option<std::rc::Rc<std::cell::RefCell<crate::ElementHoverState>>>,
    group: bool,
    hitbox: &crate::HitboxId,
    window: &mut Window,
) {
    let Some(state) = state else {
        return;
    };
    let hovered = !window.last_input_was_touch() && hitbox.is_hovered(window);
    let was_hovered = {
        let mut state = state.borrow_mut();
        let painted = if group {
            &mut state.group
        } else {
            &mut state.element
        };
        std::mem::replace(painted, hovered)
    };
    let laid_out_hovered = was_hovered && !window.last_input_was_touch();
    if laid_out_hovered != hovered {
        note_laid_out_hover(interactivity, group, hitbox, laid_out_hovered, window);
    }

    let state = state.clone();
    let current_view = window.current_view();
    let subtrees = crate::fast::retained::enclosing_retained_subtrees(window);
    window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        let was_hovered = {
            let mut state = state.borrow_mut();
            let hovered = if group {
                &mut state.group
            } else {
                &mut state.element
            };
            std::mem::replace(hovered, false)
        };
        if was_hovered {
            crate::fast::retained::invalidate_retained_subtrees(window, &subtrees);
            cx.notify(current_view);
        }
    });
}

/// Notes that an element painted with one hover was laid out by the other, `hovered`, when its
/// hover style changes more than its own paint. The retained subtrees around it then depend on
/// the hitbox being both hovered and not, so the next frame builds them again.
///
/// No frame is asked for, as upstream asks for none: a hover style that moves the element out
/// from under the pointer would keep the window drawing forever. The next mouse move draws one,
/// which upstream also does, there because the move finds the hover of the frame before.
#[cold]
#[inline(never)]
fn note_laid_out_hover(
    interactivity: &Interactivity,
    group: bool,
    hitbox: &crate::HitboxId,
    hovered: bool,
    window: &mut Window,
) {
    let style = if group {
        interactivity
            .group_hover_style
            .as_ref()
            .map(|group| &*group.style)
    } else {
        interactivity.hover_style.as_deref()
    };
    if style.is_none_or(|style| only_paints(style, interactivity)) {
        return;
    }
    crate::fast::retained::note_hover(window, *hitbox, hovered);

    let current_view = window.current_view();
    let subtrees = crate::fast::retained::enclosing_retained_subtrees(window);
    // Once: a list layer carries the listeners of a row it holds out of view without building the
    // row again. It is built again before it shows.
    let mut asked = false;
    window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture && !std::mem::replace(&mut asked, true) {
            crate::fast::retained::invalidate_retained_subtrees(window, &subtrees);
            cx.notify(current_view);
        }
    });
}

/// Whether `style` changes nothing but how the element it refines is painted itself: not its
/// layout, its text, or where its children are drawn and hit.
fn only_paints(style: &StyleRefinement, interactivity: &Interactivity) -> bool {
    // A visible border narrows what an element that hides its overflow clips its children to.
    // See `Style::overflow_mask`.
    if style.border_color.is_some() {
        let clips = |style: &StyleRefinement| {
            [style.overflow.x, style.overflow.y]
                .iter()
                .any(|overflow| overflow.is_some_and(|overflow| overflow != Overflow::Visible))
        };
        let state_styles = [
            interactivity.focus_style.as_deref(),
            interactivity.in_focus_style.as_deref(),
            interactivity.focus_visible_style.as_deref(),
            interactivity.active_style.as_deref(),
            interactivity
                .group_active_style
                .as_ref()
                .map(|group| &*group.style),
        ];
        if clips(&interactivity.base_style) || state_styles.into_iter().flatten().any(clips) {
            return false;
        }
    }
    let mut rest = style.clone();
    rest.visibility = None;
    rest.background = None;
    rest.border_color = None;
    rest.border_style = None;
    rest.corner_radii = Default::default();
    rest.box_shadow = None;
    rest.mouse_cursor = None;
    rest.is_empty()
}
