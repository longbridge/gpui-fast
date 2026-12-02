//! Scroll layers: a scroll container's content painted once into cached
//! tiles and composited at the scroll offset on frames where only the
//! offset changed. See docs/superpowers/specs/2026-09-30-scroll-layers-design.md.
//!
//! `scene` is the contract with renderers; each other module belongs to one
//! work stream of the plan (docs/superpowers/plans/2026-09-30-scroll-layers.md).

pub(crate) mod background;
pub(crate) mod decision_log;
pub(crate) mod hover_freeze;
pub(crate) mod input;
pub(crate) mod invalidate;
pub(crate) mod lists;
pub(crate) mod overlay;
pub(crate) mod paint;
pub(crate) mod policy;
pub(crate) mod record;
pub(crate) mod reuse;
pub mod scene;
pub(crate) mod scroll_to_bottom;
pub(crate) mod tiles;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod verify;
pub(crate) mod wheel;
pub(crate) mod work;

use crate::{App, GlobalElementId, Window};
use collections::FxHashMap;

/// Whether scroll layers are compiled in: Linux (wgpu), macOS (Metal),
/// Windows (Direct3D 11) and Android (wgpu; off there unless
/// `GPUI_SCROLL_LAYERS` is set to something but `0`, see [`layers_on`]).
/// Elsewhere every layer entry point is a no-op and today's path runs.
pub(crate) const COMPILED: bool = cfg!(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "windows",
    target_os = "android"
));

/// Whether this process runs scroll layers: compiled in, and where the
/// default is off (Android) switched on by `GPUI_SCROLL_LAYERS`, read once, at
/// the first call, so an app sets it before its first window. Everything that
/// only exists for layers (offset read logs, snapping scroll offsets and quad
/// interiors to device pixels, the bookkeeping around wheel events) is gated by
/// this, not by [`COMPILED`], so that a build with layers compiled but off draws
/// exactly as one without them. Elsewhere it is [`COMPILED`], and
/// `GPUI_SCROLL_LAYERS=0` only stops a window deciding on layers (see
/// [`WindowLayers::enabled`]), as it always did.
#[inline]
pub(crate) fn layers_on() -> bool {
    if !cfg!(target_os = "android") {
        return COMPILED;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| COMPILED && std::env::var("GPUI_SCROLL_LAYERS").is_ok_and(|v| v != "0"))
}

/// Whether a list's layer is composited from tiles of its rows rather than by
/// replaying them: Android only, with the layers on, and only when
/// `GPUI_SCROLL_LAYER_TILES=1` (read once; off unless set). The tiles are
/// strips [`paint::STRIP_HEIGHT`] tall. See [`paint::insert_layer`].
#[inline]
pub(crate) fn tiles_on() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = TILES_FORCED.with(std::cell::Cell::get) {
        return forced;
    }
    if !cfg!(target_os = "android") {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        layers_on()
            && std::env::var("GPUI_SCROLL_LAYER_TILES").is_ok_and(|value| value.trim() == "1")
    })
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Tests: tile mode forced on or off on this thread.
    pub(crate) static TILES_FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether lists run in tile mode (so an app can log what is in effect): see
/// [`tiles_on`]. Call it after setting `GPUI_SCROLL_LAYER_TILES`; the answer
/// is fixed by the first call.
pub fn scroll_layer_tiles_on() -> bool {
    tiles_on()
}

/// Whether this process runs scroll layers (so an app can log what is in
/// effect): see [`layers_on`]. Call it after setting
/// `GPUI_SCROLL_LAYERS`; the answer is fixed by the first call.
pub fn scroll_layers_on() -> bool {
    layers_on()
}

/// The level `GPUI_SCROLL_LAYERS_LOG` asks for (so an app can log more where
/// the layers log is on): `0` off, `1` the changes of what each list decides
/// (see [`decision_log`]). Read once, at the first call.
pub fn scroll_layers_log_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(decision_log::level_from_env)
}

/// A window's scroll layers, by the scroll container's global id.
#[allow(
    dead_code,
    reason = "the skeleton the work streams fill in; remove once they use it"
)]
pub(crate) struct WindowLayers {
    pub(crate) layers: FxHashMap<GlobalElementId, Layer>,
    pub(crate) texture_dependencies: Option<crate::fast::dynamic_textures::TextureDependencies>,
    /// The key the next layer gets, so keys stay unique in the window.
    pub(crate) next_key: u32,
    /// Off in tests that compare against today's path, and where
    /// `GPUI_SCROLL_LAYERS=0`; on by default where compiled, except on Android
    /// (see [`layers_on`]).
    pub(crate) enabled: bool,
    /// The scrolls and offset reads of the frame being drawn.
    pub(crate) scrolls: invalidate::ScrollLog,
    /// The layer being painted, if any.
    pub(crate) painting: Option<paint::Painting>,
    /// What every scroll container decides, in tests of one stream that
    /// cannot wait for the policy to decide it.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) forced_decision: Option<policy::Decision>,
    /// Tests: why each list decided what it did, in the order the lists were
    /// looked at, since a test last took them.
    #[cfg(test)]
    pub(crate) reasons: Vec<&'static str>,
    /// Counts the frames drawn, for layers to tell how long ago something was.
    pub(crate) frame: u64,
    /// The window's size and scale factor the layers were painted at.
    pub(crate) window_size: Option<(crate::Size<crate::Pixels>, f32)>,
    /// The wheel event being dispatched, if any.
    pub(crate) wheel: wheel::WheelDispatch,
    /// When the last wheel event came, for hover to be held still a while.
    pub(crate) hover_freeze: hover_freeze::HoverFreeze,
    /// Logs what each list decides, and why, when it changes
    /// (`GPUI_SCROLL_LAYERS_LOG=1`).
    pub(crate) decision_log: decision_log::DecisionLog,
}

impl Default for WindowLayers {
    fn default() -> Self {
        Self {
            layers: FxHashMap::default(),
            texture_dependencies: None,
            next_key: 0,
            enabled: layers_on()
                && std::env::var("GPUI_SCROLL_LAYERS").map_or(true, |value| value != "0"),
            scrolls: invalidate::ScrollLog::default(),
            painting: None,
            #[cfg(any(test, feature = "test-support"))]
            forced_decision: None,
            #[cfg(test)]
            reasons: Vec::new(),
            frame: 0,
            window_size: None,
            wheel: wheel::WheelDispatch::default(),
            hover_freeze: hover_freeze::HoverFreeze::default(),
            decision_log: decision_log::DecisionLog::from_env(),
        }
    }
}

/// The cached content of one scroll container and what it takes to
/// composite it and route input into it.
#[allow(
    dead_code,
    reason = "the skeleton the work streams fill in; remove once they use it"
)]
pub(crate) struct Layer {
    pub(crate) key: scene::LayerKey,
    /// The generation of the latest content, counted for the layer rather
    /// than its record: a renderer keeps tiles by key and generation, so a
    /// record dropped and painted again must not start over at a
    /// generation the renderer holds tiles of. See [`Layer::next_generation`].
    pub(crate) generation: u64,
    /// The content as last painted, once it has been.
    pub(crate) record: Option<record::LayerRecord>,
    pub(crate) policy: policy::LayerPolicy,
    pub(crate) input: input::LayerInput,
    pub(crate) rows: lists::LayerRows,
    /// The last frame the layer's tiles were composited in.
    pub(crate) last_composited_frame: u64,
    /// What the frame being drawn prepainted the container for, for its
    /// paint to finish.
    pub(crate) prepainted: Option<paint::Prepainted>,
}

impl Layer {
    /// A generation this layer's content has never had.
    pub(crate) fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }
}

/// Whether layers may be used in `window` this frame (spec §6.5, first bullet).
#[allow(
    dead_code,
    reason = "the skeleton the work streams fill in; remove once they use it"
)]
pub(crate) fn active(window: &Window, cx: &App) -> bool {
    inactive_reason(window, cx).is_none()
}

/// Why layers may not be used in `window` this frame, as a short static
/// reason (for the decision log, see [`decision_log`]), if they may not:
/// the conditions of [`active`], in order.
pub(crate) fn inactive_reason(window: &Window, cx: &App) -> Option<&'static str> {
    if !layers_on() {
        Some("inactive:off")
    } else if !window.fast_layers.enabled {
        Some("inactive:window_off")
    } else if !window.retained_state.view_retention {
        Some("inactive:no_view_retention")
    } else if window.refreshing {
        Some("inactive:refreshing")
    } else if cx.has_active_drag() {
        Some("inactive:drag")
    } else if crate::fast::a11y::stale(&window.a11y) {
        Some("inactive:a11y_stale")
    } else if window.fonts_stale() {
        Some("inactive:fonts_stale")
    } else if window.is_inspector_picking(cx) {
        Some("inactive:inspector")
    } else {
        None
    }
}

/// Ends the frame being drawn: the scrolls before it are taken in, and the
/// layers not composited for long, or painted for another window size or
/// scale factor, are dropped.
pub(crate) fn finish_frame(window: &mut Window) {
    scroll_to_bottom::drop_quiet_scrolls_to_bottom();
    policy::drop_layers_on_resize(window);
    let layers = &mut window.fast_layers;
    let frame = layers.frame;
    policy::finish_frame(layers);
    layers.layers.retain(|_, layer| policy::keep(layer, frame));
    let live = &layers.layers;
    layers
        .scrolls
        .finish_frame(frame, |id| live.contains_key(id));
    layers.frame += 1;
}

impl Window {
    /// Turns scroll layers on or off for this window, dropping every layer,
    /// and redraws it: tests compare the two paths with it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_scroll_layers(&mut self, enabled: bool) {
        self.fast_layers.enabled = enabled;
        self.fast_layers.layers.clear();
        self.refresh();
    }
}

/// `Window::paint_layer`'s body: a layer over `bounds`, the device pixels the
/// layer covers (fast keeps upstream's layer bounds for its scroll layers), or
/// none when the layer is clipped away.
pub(crate) fn paint_layer<R>(
    window: &mut Window,
    bounds: Option<crate::Bounds<crate::ScaledPixels>>,
    f: impl FnOnce(&mut Window) -> R,
) -> R {
    if let Some(bounds) = bounds {
        window.next_frame.scene.push_layer(bounds);
    }
    let result = f(window);
    if bounds.is_some() {
        window.next_frame.scene.pop_layer();
    }
    result
}
