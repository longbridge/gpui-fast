//! Popups shown beyond a window on X11.
//!
//! Each popup is a transparent override-redirect window with the window's
//! ARGB visual, like the window composition's overlay window
//! (`fast::composition::x11::OverlayWindow`), drawn by a renderer sharing the
//! window's sprite atlas: transient for the window (or for the popup it was
//! opened from), typed `_NET_WM_WINDOW_TYPE_POPUP_MENU` (`_TOOLTIP` when
//! nothing in it can be hit), taking no input focus. Its input shape is what
//! can be hit in it, so elsewhere the pointer reaches whatever is below, and
//! its pointer input is the window's, moved by where it is in the window.
//!
//! It takes a compositing manager to blend such a window over what is below;
//! without one, the window has no room for popups and they stay in it. The
//! room is the work area (`_NET_WORKAREA`) on the RandR monitor the window
//! is on. Popups follow the window as it moves (`ConfigureNotify`), and a
//! window that loses the input focus to another (another application's)
//! hands its popups the press it could not see.

use std::{cell::RefCell, rc::Rc};

use collections::FxHashMap;
use gpui::{
    Bounds, DevicePixels, PlatformPopupHost, PlatformWindow as _, PopupFrame, Scene, point, px,
    size,
};
use gpui_util::ResultExt as _;
use gpui_wgpu::WgpuRenderer;
use x11rb::{
    protocol::{
        randr::ConnectionExt as _,
        xproto::{self, AtomEnum, ConnectionExt as _},
    },
    xcb_ffi::XCBConnection,
};

use crate::{
    fast::composition::x11::{OverlayWindow, PopupVisual, StackPlace, restack, route_popup},
    linux::{X11Window, X11WindowStatePtr, get_reply, xcb_flush},
};

/// The most renderers of hidden popups a window keeps for its next ones:
/// a renderer's pipelines take tens of milliseconds to make.
const SPARE_RENDERERS: usize = 4;

thread_local! {
    /// The popups of each window, by its X window.
    static HOSTS: RefCell<FxHashMap<xproto::Window, Host>> = RefCell::default();
}

#[derive(Default)]
struct Host {
    shown: FxHashMap<u64, Popup>,
    spare: Vec<WgpuRenderer>,
    /// The room, until the window moves.
    room: Option<Option<Bounds<gpui::Pixels>>>,
    scale: f32,
    root: xproto::Window,
}

struct Popup {
    window: OverlayWindow,
    /// Where it is in the window, in device pixels.
    bounds: Bounds<DevicePixels>,
    tooltip: Option<bool>,
}

impl PlatformPopupHost for X11Window {
    fn popup_room(&self) -> Option<Bounds<gpui::Pixels>> {
        let visual = popup_visual(self)?;
        let x_window = self.0.x_window;
        let scale = self.scale_factor();
        if let Some(room) = HOSTS.with_borrow_mut(|hosts| {
            let host = hosts.entry(x_window).or_default();
            host.root = visual.root;
            if host.scale != scale {
                host.scale = scale;
                host.room = None;
            }
            host.room
        }) {
            return room;
        }
        let room = room(&self.0.xcb, x_window, visual.root, scale)
            .log_err()
            .flatten();
        HOSTS.with_borrow_mut(|hosts| hosts.entry(x_window).or_default().room = Some(room));
        room
    }

    fn present_popup(&self, popup: &PopupFrame, scene: &Scene) {
        present(self, popup, scene).log_err();
    }

    fn hide_popup(&self, popup: u64) {
        let xcb = &self.0.xcb;
        HOSTS.with_borrow_mut(|hosts| {
            let Some(host) = hosts.get_mut(&self.0.x_window) else {
                return;
            };
            let Some(popup) = host.shown.remove(&popup) else {
                return;
            };
            let mut renderer = popup.window.destroy(xcb);
            if host.spare.len() < SPARE_RENDERERS && !renderer.device_lost() {
                host.spare.push(renderer);
            } else {
                renderer.destroy();
            }
        });
        xcb_flush(xcb);
    }
}

fn popup_visual(window: &X11Window) -> Option<PopupVisual> {
    window.0.state.borrow().fast_composition.popup_visual()
}

fn present(window: &X11Window, popup: &PopupFrame, scene: &Scene) -> anyhow::Result<()> {
    let visual = popup_visual(window).ok_or_else(|| anyhow::anyhow!("no popup visual"))?;
    let ptr = &window.0;
    let xcb = &ptr.xcb;
    let scale = window.scale_factor();
    let frame = popup.bounds();
    let bounds = Bounds::new(
        point(
            DevicePixels((frame.origin.x.as_f32() * scale).round() as i32),
            DevicePixels((frame.origin.y.as_f32() * scale).round() as i32),
        ),
        size(
            DevicePixels(((frame.size.width.as_f32() * scale).round() as i32).max(1)),
            DevicePixels(((frame.size.height.as_f32() * scale).round() as i32).max(1)),
        ),
    );
    let (taken, spare, owner) = HOSTS.with_borrow_mut(|hosts| {
        let host = hosts.entry(ptr.x_window).or_default();
        host.scale = scale;
        host.root = visual.root;
        let taken = host.shown.remove(&popup.id());
        let owner = popup
            .parent()
            .and_then(|parent| host.shown.get(&parent))
            .map_or(ptr.x_window, |parent| parent.window.x_window);
        let spare = if taken.is_none() {
            host.spare.pop()
        } else {
            None
        };
        (taken, spare, owner)
    });
    let mut popup_window = match taken {
        Some(popup) if !popup.window.renderer.device_lost() => popup,
        lost => {
            if let Some(lost) = lost {
                lost.window.destroy(xcb).destroy();
            }
            let state = ptr.state.borrow();
            let renderer = state
                .renderer
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("the window has no renderer"))?;
            if renderer.device_lost() {
                return Ok(());
            }
            let spare = spare.filter(|spare| !spare.device_lost());
            let created = OverlayWindow::new(
                xcb,
                renderer,
                spare,
                owner,
                visual.root,
                visual.colormap,
                visual.depth,
                visual.visual_id,
                bounds.size,
            )?;
            Popup {
                window: created,
                bounds: Bounds::default(),
                tooltip: None,
            }
        }
    };
    let result = place_and_draw(ptr, &mut popup_window, popup, bounds, scene);
    HOSTS.with_borrow_mut(|hosts| {
        hosts
            .entry(ptr.x_window)
            .or_default()
            .shown
            .insert(popup.id(), popup_window)
    });
    result
}

fn place_and_draw(
    ptr: &X11WindowStatePtr,
    popup: &mut Popup,
    frame: &PopupFrame,
    bounds: Bounds<DevicePixels>,
    scene: &Scene,
) -> anyhow::Result<()> {
    let xcb = &ptr.xcb;
    let scale = bounds.size.width.0 as f32 / frame.bounds().size.width.as_f32().max(1.);
    let tooltip = frame.input_regions().is_empty();
    if popup.tooltip != Some(tooltip) {
        popup.window.set_window_type(
            xcb,
            if tooltip {
                "_NET_WM_WINDOW_TYPE_TOOLTIP"
            } else {
                "_NET_WM_WINDOW_TYPE_POPUP_MENU"
            },
        )?;
        popup.tooltip = Some(tooltip);
    }
    let root = HOSTS.with_borrow(|hosts| hosts.get(&ptr.x_window).map(|host| host.root));
    let origin = window_origin(xcb, ptr.x_window, root.unwrap_or_default())?;
    popup.window.set_geometry(
        xcb,
        point(origin.x + bounds.origin.x, origin.y + bounds.origin.y),
        bounds.size,
    )?;
    let input = frame
        .input_regions()
        .iter()
        .map(|region| {
            let region = region.scale(scale);
            Bounds::new(
                point(
                    DevicePixels(region.origin.x.0.round() as i32) - bounds.origin.x,
                    DevicePixels(region.origin.y.0.round() as i32) - bounds.origin.y,
                ),
                size(
                    DevicePixels(region.size.width.0.round() as i32),
                    DevicePixels(region.size.height.0.round() as i32),
                ),
            )
        })
        .collect();
    popup.window.set_input(xcb, input)?;
    route_popup(popup.window.x_window, ptr, frame.bounds().origin);
    popup.bounds = bounds;
    // Mapped before its first frame, which is otherwise lost: the renderer
    // can present from another thread, and a window's content drawn while it
    // is unmapped is not kept under a compositing manager. Until then it is
    // its transparent background.
    popup.window.map(xcb, ptr.x_window, StackPlace::Top)?;
    popup.window.renderer.draw(scene);
    xcb_flush(xcb);
    Ok(())
}

/// Where window `x_window`'s origin is on the screen, in device pixels.
fn window_origin(
    xcb: &XCBConnection,
    x_window: xproto::Window,
    root: xproto::Window,
) -> anyhow::Result<gpui::Point<DevicePixels>> {
    let origin = get_reply(
        || "X11 TranslateCoordinates for a popup window failed.",
        xcb.translate_coordinates(x_window, root, 0, 0),
    )?;
    Ok(point(
        DevicePixels(origin.dst_x.into()),
        DevicePixels(origin.dst_y.into()),
    ))
}

/// The work area on the RandR monitor window `x_window` is on, in its
/// logical pixels.
fn room(
    xcb: &XCBConnection,
    x_window: xproto::Window,
    root: xproto::Window,
    scale: f32,
) -> anyhow::Result<Option<Bounds<gpui::Pixels>>> {
    let origin = window_origin(xcb, x_window, root)?;
    let geometry = get_reply(
        || "X11 GetGeometry for a popup's window failed.",
        xcb.get_geometry(x_window),
    )?;
    let center = point(
        origin.x.0 + i32::from(geometry.width) / 2,
        origin.y.0 + i32::from(geometry.height) / 2,
    );
    let monitors = get_reply(
        || "X11 RandR GetMonitors failed.",
        xcb.randr_get_monitors(root, true),
    )?
    .monitors;
    let monitor = monitors
        .iter()
        .map(|monitor| {
            Bounds::new(
                point(i32::from(monitor.x), i32::from(monitor.y)),
                size(i32::from(monitor.width), i32::from(monitor.height)),
            )
        })
        .find(|monitor| monitor.contains(&center));
    let monitor = match monitor {
        Some(monitor) => monitor,
        None => {
            let root = get_reply(
                || "X11 GetGeometry for the root window failed.",
                xcb.get_geometry(root),
            )?;
            Bounds::new(
                point(0, 0),
                size(i32::from(root.width), i32::from(root.height)),
            )
        }
    };
    let area = match work_area(xcb, root)? {
        Some(work_area) => monitor.intersect(&work_area),
        None => monitor,
    };
    if area.size.width <= 0 || area.size.height <= 0 {
        return Ok(None);
    }
    Ok(Some(Bounds::new(
        point(
            px((area.origin.x - origin.x.0) as f32 / scale),
            px((area.origin.y - origin.y.0) as f32 / scale),
        ),
        size(
            px(area.size.width as f32 / scale),
            px(area.size.height as f32 / scale),
        ),
    )))
}

/// `_NET_WORKAREA` of the current desktop, if the window manager sets it.
fn work_area(xcb: &XCBConnection, root: xproto::Window) -> anyhow::Result<Option<Bounds<i32>>> {
    let atom = |name: &str| -> anyhow::Result<xproto::Atom> {
        Ok(get_reply(
            || format!("X11 InternAtom {name} failed."),
            xcb.intern_atom(false, name.as_bytes()),
        )?
        .atom)
    };
    let desktop = get_reply(
        || "X11 GetProperty _NET_CURRENT_DESKTOP failed.",
        xcb.get_property(
            false,
            root,
            atom("_NET_CURRENT_DESKTOP")?,
            AtomEnum::CARDINAL,
            0,
            1,
        ),
    )?
    .value32()
    .and_then(|mut values| values.next())
    .unwrap_or(0) as usize;
    let areas = get_reply(
        || "X11 GetProperty _NET_WORKAREA failed.",
        xcb.get_property(
            false,
            root,
            atom("_NET_WORKAREA")?,
            AtomEnum::CARDINAL,
            0,
            u32::MAX / 4,
        ),
    )?;
    let Some(values) = areas.value32() else {
        return Ok(None);
    };
    let values: Vec<u32> = values.collect();
    let area = values
        .chunks_exact(4)
        .nth(desktop)
        .or_else(|| values.chunks_exact(4).next());
    Ok(area.map(|area| {
        Bounds::new(
            point(area[0] as i32, area[1] as i32),
            size(area[2] as i32, area[3] as i32),
        )
    }))
}

/// Forwarded to by `X11WindowStatePtr::set_bounds` (`ConfigureNotify`): the
/// window's popups follow it, and its room is asked again.
pub(crate) fn moved(window: &X11WindowStatePtr) {
    let xcb = &window.xcb;
    let placed = HOSTS.with_borrow_mut(|hosts| {
        let host = hosts.get_mut(&window.x_window)?;
        host.room = None;
        if host.shown.is_empty() {
            return None;
        }
        let origin = window_origin(xcb, window.x_window, host.root).log_err()?;
        for popup in host.shown.values_mut() {
            let bounds = popup.bounds;
            popup
                .window
                .set_geometry(
                    xcb,
                    point(origin.x + bounds.origin.x, origin.y + bounds.origin.y),
                    bounds.size,
                )
                .log_err();
        }
        Some(())
    });
    if placed.is_some() {
        xcb_flush(xcb);
    }
}

/// Forwarded to by `X11WindowStatePtr::set_active`: a window that lost the
/// input focus (to another window or application) hands its popups the
/// press it could not see, and one that got it, which the window manager
/// may have raised, has its overlay window and popups restacked over it.
pub(crate) fn activated(window: &X11WindowStatePtr, active: bool) {
    if active {
        restack(&window.xcb, window.x_window);
        return;
    }
    let shown = HOSTS.with_borrow(|hosts| {
        hosts
            .get(&window.x_window)
            .is_some_and(|host| !host.shown.is_empty())
    });
    if shown {
        window.handle_input(PopupFrame::outside_press());
    }
}

/// Forwarded to by `fast::composition::x11` as window `x_window` is dropped,
/// before its colormap and renderer go.
pub(crate) fn destroyed(xcb: &Rc<XCBConnection>, x_window: xproto::Window) {
    let Some(host) = HOSTS.with_borrow_mut(|hosts| hosts.remove(&x_window)) else {
        return;
    };
    for popup in host.shown.into_values() {
        popup.window.destroy(xcb).destroy();
    }
    for mut renderer in host.spare {
        renderer.destroy();
    }
    xcb_flush(xcb);
}
