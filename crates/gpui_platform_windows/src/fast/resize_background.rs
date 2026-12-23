//! What shows in a window's client area where its last frame does not reach.
//!
//! In a live resize the window's edge and its content reach the screen in
//! different compositions, so for a frame or two part of the client area has
//! no content. Without DirectComposition (`GPUI_DISABLE_DIRECT_COMPOSITION`)
//! that part shows what `WM_ERASEBKGND` painted, the window class's black
//! brush, or the swap chain's own background, black too: a black strip along
//! the edge, on any app that is not black. Both now take the background of the
//! last frame: the root view's color or, without one, the color the frame was
//! cleared to. With DirectComposition the window has no surface of its own to
//! paint, and nothing here runs.

use std::cell::Cell;

use gpui::{Rgba, ScaledPixels, Scene, Size, WindowBackgroundAppearance};
use windows::Win32::{
    Foundation::{COLORREF, RECT, WPARAM},
    Graphics::Gdi::{DC_BRUSH, FillRect, GetStockObject, HBRUSH, HDC, SetDCBrushColor},
    UI::WindowsAndMessaging::GetClientRect,
};

use crate::{WindowsWindow, WindowsWindowInner};

/// The background of the window's last frame, `None` before the first.
#[derive(Default)]
pub(crate) struct ResizeBackground(Cell<Option<Rgba>>);

/// Called with every frame about to be drawn.
pub(crate) fn frame_drawn(window: &WindowsWindow, scene: &Scene) {
    let renderer = window.state.renderer.borrow();
    if gpui_renderer_d3d11::fast::composes(&renderer) {
        return;
    }
    let size = window
        .state
        .logical_size
        .get()
        .scale(window.state.scale_factor.get());
    let color = frame_background(scene, size, window.state.background_appearance.get());
    window.state.fast_resize_background.0.set(Some(color));
    gpui_renderer_d3d11::fast::set_swap_chain_background(&renderer, color);
}

fn frame_background(
    scene: &Scene,
    window: Size<ScaledPixels>,
    appearance: WindowBackgroundAppearance,
) -> Rgba {
    root_color(scene, window).unwrap_or_else(|| {
        // What the renderer clears the frame to.
        let clear = if appearance == WindowBackgroundAppearance::Opaque {
            1.
        } else {
            0.
        };
        Rgba {
            r: clear,
            g: clear,
            b: clear,
            a: 1.,
        }
    })
}

/// The opaque color the root view fills the window with.
fn root_color(scene: &Scene, window: Size<ScaledPixels>) -> Option<Rgba> {
    // A quad with a border or round corners is painted in pieces of one order that all have its
    // bounds: the interior, which shows its background, and thin strips around it.
    let order = scene.quads.first()?.order;
    let interior = scene
        .quads
        .iter()
        .take_while(|quad| quad.order == order)
        .find(|quad| {
            let visible = quad.bounds.intersect(&quad.content_mask.bounds).size;
            // The window's size is rounded to whole pixels on its way through logical ones.
            quad.bounds.origin.x.0 <= 0.5
                && quad.bounds.origin.y.0 <= 0.5
                && quad.bounds.right().0 >= window.width.0 - 0.5
                && quad.bounds.bottom().0 >= window.height.0 - 0.5
                && visible.width.0 > window.width.0 / 2.
                && visible.height.0 > window.height.0 / 2.
        })?;
    let color = interior.background.as_solid()?;
    color.is_opaque().then(|| color.into())
}

/// Handles `WM_ERASEBKGND`; `None` leaves it to the class brush.
pub(crate) fn erase(window: &WindowsWindowInner, wparam: WPARAM) -> Option<isize> {
    let color = window.state.fast_resize_background.0.get()?;
    let hdc = HDC(wparam.0 as _);
    let mut client = RECT::default();
    unsafe {
        GetClientRect(window.hwnd, &mut client).ok()?;
        SetDCBrushColor(hdc, colorref(color));
        FillRect(hdc, &client, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
    Some(1)
}

fn colorref(color: Rgba) -> COLORREF {
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u32;
    COLORREF(channel(color.r) | channel(color.g) << 8 | channel(color.b) << 16)
}

#[cfg(test)]
mod tests {
    use gpui::{
        Background, Bounds, ContentMask, Quad, ScaledPixels, Scene, WindowBackgroundAppearance,
        hsla, point, rgb, size,
    };

    use super::{colorref, frame_background};

    type TestQuad = (u32, Bounds<ScaledPixels>, Bounds<ScaledPixels>, Background);

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn background(quads: &[TestQuad], appearance: WindowBackgroundAppearance) -> u32 {
        let mut scene = Scene::default();
        for (order, bounds, mask, background) in quads {
            scene.quads.push(Quad {
                order: *order,
                border_style: Default::default(),
                bounds: *bounds,
                content_mask: ContentMask { bounds: *mask },
                background: *background,
                border_color: Default::default(),
                corner_radii: Default::default(),
                border_widths: Default::default(),
            });
        }
        let window = size(ScaledPixels(800.), ScaledPixels(600.));
        colorref(frame_background(&scene, window, appearance)).0
    }

    #[test]
    fn resizing_shows_the_root_color_or_what_the_frame_was_cleared_to() {
        use WindowBackgroundAppearance::{Opaque, Transparent};
        let whole = bounds(0., 0., 800., 600.);
        let root = (1, whole, whole, rgb(0x123456).into());
        let child_bounds = bounds(0., 0., 80., 60.);
        let child = (2, child_bounds, child_bounds, rgb(0xff0000).into());

        assert_eq!(background(&[root, child], Opaque), 0x563412);
        assert_eq!(background(&[root], Transparent), 0x563412);

        // A bordered root: a strip of the border's color may come before the interior.
        let strip = (1, whole, bounds(0., 0., 800., 1.), rgb(0x00ff00).into());
        let interior = (1, whole, bounds(1., 1., 798., 598.), rgb(0x123456).into());
        assert_eq!(background(&[strip, interior, child], Opaque), 0x563412);

        // No root color: opaque windows start white, others clear.
        let translucent = (1, whole, whole, hsla(0.5, 1., 0.5, 0.5).into());
        for quads in [&[][..], &[child], &[translucent]] {
            assert_eq!(background(quads, Opaque), 0xffffff);
            assert_eq!(background(quads, Transparent), 0);
        }
    }
}
