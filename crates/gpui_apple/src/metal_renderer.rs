#[path = "fast/frame.rs"]
mod fast_frame;
use crate::metal_atlas::MetalAtlas;
use anyhow::{Context as _, Result};
use block2::RcBlock;
use collections::FxHashMap;
use gpui::{
    AtlasTextureId, BlurPasses, Bounds, ContentMask, DevicePixels, GAUSSIAN_REACH, KAWASE_LEVELS,
    Kawase, LayerEffect, PaintSurface, PaintedPath, PrimitiveBatch, ScaledPixels, Scene, ShaderId,
    Size, point, quad_depth, quad_depth_scale, size,
};
#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
use image::RgbaImage;
use objc2::{Message, rc::Retained, runtime::ProtocolObject};
use objc2_core_foundation::{CFRetained, CGSize};
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceDisplayP3};
use objc2_core_video::{
    CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferGetWidthOfPlane, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, kCVReturnSuccess,
};
use objc2_foundation::{NSRange, NSString};
#[cfg(target_os = "macos")]
use objc2_metal::MTLCopyAllDevices;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBuffer, MTLClearColor, MTLCommandBuffer,
    MTLCommandEncoder, MTLCommandQueue, MTLCompareFunction, MTLCreateSystemDefaultDevice,
    MTLDepthStencilDescriptor, MTLDepthStencilState, MTLDevice, MTLDrawable, MTLGPUFamily,
    MTLLibrary, MTLLoadAction, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLResourceOptions, MTLScissorRect, MTLStorageMode, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
use objc2_metal::{MTLBlitCommandEncoder, MTLOrigin, MTLRegion, MTLSize};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use parking_lot::Mutex;

use std::{
    cell::Cell,
    mem,
    mem::MaybeUninit,
    ops::Range,
    ptr, slice,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(not(feature = "runtime_shaders"))]
const SHADERS_METALLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/shaders.metallib"));
#[cfg(feature = "runtime_shaders")]
const SHADERS_SOURCE_FILE: &str = include_str!(concat!(env!("OUT_DIR"), "/stitched_shaders.metal"));
/// Metal requires the offset a buffer is bound at to be 256-byte aligned.
const INSTANCE_BUFFER_ALIGNMENT: usize = 256;
const MAX_INSTANCE_BUFFER_SIZE: usize = 256 * 1024 * 1024;
const INITIAL_INSTANCE_BUFFER_SIZE: usize = 2 * 1024 * 1024;
/// How long the instance buffer pool watches its peak use before deciding whether to shrink.
const INSTANCE_BUFFER_SETTLE: Duration = Duration::from_secs(5);
/// How long an offscreen target may go unused before its memory is given back. A frame with a
/// blur or layer on screen touches its targets every time, so only targets that nothing on
/// screen draws through are released.
const IDLE_RELEASE: Duration = Duration::from_secs(2);
/// How deeply filtered layers can nest before the innermost ones stop being filtered.
const LAYER_DEPTH: usize = 4;
/// How long a frame may stay on the GPU before the window draws again without waiting for it, so a
/// completion that never arrives cannot freeze the window.
const FRAME_STALL: Duration = Duration::from_millis(250);

pub type Context = Arc<Mutex<InstanceBufferPool>>;
pub type Renderer = MetalRenderer;

pub fn new_renderer(
    context: self::Context,
    transparent: bool,
    use_display_p3: bool,
) -> Result<Renderer> {
    MetalRenderer::new(context, transparent, use_display_p3)
}

pub fn new_overlay_renderer(context: self::Context, base: &Renderer) -> Result<Renderer> {
    crate::fast::composition::new_overlay_renderer(context, base)
}

pub struct InstanceBufferPool {
    buffer_size: usize,
    buffers: Vec<InstanceBuffer>,
    /// The most any frame has written since `window` began.
    peak: usize,
    window: Instant,
}

impl Default for InstanceBufferPool {
    fn default() -> Self {
        Self {
            buffer_size: INITIAL_INSTANCE_BUFFER_SIZE,
            buffers: Vec::new(),
            peak: 0,
            window: Instant::now(),
        }
    }
}

pub(crate) struct InstanceBuffer {
    metal_buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    size: usize,
}

// SAFETY: Each buffer has one CPU writer and returns to the mutex-protected pool only after GPU completion.
unsafe impl Send for InstanceBuffer {}

impl InstanceBufferPool {
    pub(crate) fn reset(&mut self, buffer_size: usize) {
        self.buffer_size = buffer_size;
        self.buffers.clear();
    }

    fn acquire(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        unified_memory: bool,
    ) -> Result<InstanceBuffer> {
        if let Some(buffer) = self.buffers.pop() {
            return Ok(buffer);
        }
        let options = if unified_memory {
            MTLResourceOptions::StorageModeShared
                // Buffers are write only which can benefit from the combined cache
                // https://developer.apple.com/documentation/metal/mtlresourceoptions/cpucachemodewritecombined
                | MTLResourceOptions::CPUCacheModeWriteCombined
        } else {
            MTLResourceOptions::StorageModeManaged
        };
        let buffer = device
            .newBufferWithLength_options(self.buffer_size, options)
            .with_context(|| format!("allocating {}-byte instance buffer", self.buffer_size))?;
        Ok(InstanceBuffer {
            metal_buffer: buffer,
            size: self.buffer_size,
        })
    }

    pub(crate) fn release(&mut self, buffer: InstanceBuffer) {
        if buffer.size == self.buffer_size {
            self.buffers.push(buffer)
        }
    }

    /// Shrinks the buffers once every frame over the last `INSTANCE_BUFFER_SETTLE` has needed
    /// under a quarter of one. `used` is what the frame just encoded wrote, and the new size keeps
    /// twice the peak so the next busy frame does not grow it straight back. Buffers still in
    /// flight are dropped when they come back, since their size no longer matches.
    pub(crate) fn settle(&mut self, used: usize) {
        self.peak = self.peak.max(used);
        let now = Instant::now();
        if now.duration_since(self.window) < INSTANCE_BUFFER_SETTLE {
            return;
        }
        let peak = mem::take(&mut self.peak);
        self.window = now;

        let buffer_size = (peak * 2)
            .next_power_of_two()
            .clamp(INITIAL_INSTANCE_BUFFER_SIZE, MAX_INSTANCE_BUFFER_SIZE);
        if peak * 4 > self.buffer_size || buffer_size >= self.buffer_size {
            return;
        }
        log::info!("decreased instance buffer size to {buffer_size}");
        self.reset(buffer_size);
    }
}

enum DisplayLinkMode {
    Detached,
    Attached {
        drawable: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>>,
    },
}

pub struct MetalRenderer {
    pub(crate) device: Retained<ProtocolObject<dyn MTLDevice>>,
    pub(crate) layer: Option<Retained<CAMetalLayer>>,
    is_apple_gpu: bool,
    pub(crate) is_unified_memory: bool,
    presents_with_transaction: bool,
    display_link_mode: DisplayLinkMode,
    /// For headless rendering, tracks whether output should be opaque
    opaque: bool,
    /// Whether the last scene drawn to the layer let native views show through it.
    shows_native_views: bool,
    pub(crate) fast_layers: crate::fast::layers::TileCache,
    pub(crate) command_queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    path_tiles_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    shadows_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    quads_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    opaque_quads_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    underlines_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    monochrome_sprites_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    // Shared with fast::layers when drawing sprites backed by tile textures.
    pub(crate) polychrome_sprites_pipeline_state:
        Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    surfaces_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    native_views_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    backdrops_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    backdrop_punch_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    gaussian_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    kawase_down_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    kawase_up_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    blit_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    composite_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    /// A pipeline per custom shader, built from its MSL translation the first time a frame draws
    /// it. A shader that failed to build is kept as `None`, so it is not built again every frame.
    custom_pipeline_states:
        FxHashMap<ShaderId, Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>>,
    filter_targets: FilterTargets,
    /// Frames `draw` has committed that the GPU has not finished yet, and what wakes the window
    /// once they are done.
    frame_pacing: Arc<FramePacing>,
    /// When `draw` last committed a frame.
    committed_at: Instant,
    /// When the frame being encoded started, which stamps every offscreen target it touches.
    frame_time: Instant,
    depth_write_state: Retained<ProtocolObject<dyn MTLDepthStencilState>>,
    depth_test_state: Retained<ProtocolObject<dyn MTLDepthStencilState>>,
    depth_texture: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
    pub(crate) instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
    pub(crate) sprite_atlas: Arc<MetalAtlas>,
    core_video_texture_cache: CFRetained<CVMetalTextureCache>,
    /// Offscreen render target reused across `render_scene` calls when
    /// rendering headlessly without reading pixels back.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    headless_render_target: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
}

/// Frames on the GPU and the window's request for one more. The window skips a display tick
/// while a frame is still running, and the frame that finishes asks for the one it held back.
#[derive(Default)]
struct FramePacing {
    in_flight: AtomicUsize,
    waiting: AtomicBool,
    wake: Mutex<Option<FrameWaker>>,
}

/// Asks the window for a frame from a Metal completion thread.
type FrameWaker = Box<dyn Fn() + Send + Sync>;

impl FramePacing {
    /// Counts a frame off the GPU and asks for the frame a skipped display tick held back.
    fn frame_done(&self) {
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        if self.waiting.swap(false, Ordering::SeqCst)
            && let Some(wake) = self.wake.lock().as_ref()
        {
            wake();
        }
    }
}

impl MetalRenderer {
    /// Creates a new MetalRenderer with a CAMetalLayer for window-based rendering.
    pub fn new(
        instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
        transparent: bool,
        use_display_p3: bool,
    ) -> Result<Self> {
        let device = Self::create_device()?;
        let layer = CAMetalLayer::new();
        Self::configure_layer(&layer, &device, transparent, use_display_p3);
        Self::new_internal(device, Some(layer), !transparent, instance_buffer_pool)
    }

    /// Creates a renderer for a CAMetalLayer owned by a platform view, such as
    /// the backing layer UIKit creates for a view whose `layerClass` is
    /// `CAMetalLayer`. The renderer retains the layer.
    pub fn from_layer(
        instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
        layer: &CAMetalLayer,
        transparent: bool,
    ) -> Result<Self> {
        let device = Self::create_device()?;
        let layer = layer.retain();
        Self::configure_layer(&layer, &device, transparent, false);
        Self::new_internal(device, Some(layer), !transparent, instance_buffer_pool)
    }

    pub(crate) fn configure_layer(
        layer: &CAMetalLayer,
        device: &ProtocolObject<dyn MTLDevice>,
        transparent: bool,
        use_display_p3: bool,
    ) {
        layer.setDevice(Some(device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        if use_display_p3 {
            // SAFETY: The constant is extern, from Core Graphics
            let display_p3_name = unsafe { kCGColorSpaceDisplayP3 };
            if let Some(display_p3_color_space) = CGColorSpace::with_name(Some(display_p3_name)) {
                layer.setColorspace(Some(&display_p3_color_space));
            } else {
                log::error!("unable to create the Display P3 color space");
            }
        }
        // Support direct-to-display rendering if the window is not transparent
        // https://developer.apple.com/documentation/metal/managing-your-game-window-for-metal-in-macos
        layer.setOpaque(!transparent);
        layer.setMaximumDrawableCount(3);
        // Allow texture reading for visual tests and UI automation screenshots
        // (captures without ScreenCaptureKit). Only debug builds pay the
        // presentation cost, even when `test-support` is compiled in.
        #[cfg(all(feature = "test-support", debug_assertions))]
        layer.setFramebufferOnly(false);
        layer.setAllowsNextDrawableTimeout(false);
        layer.setNeedsDisplayOnBoundsChange(true);
        // UIKit sizes a view's backing layer itself; only AppKit-hosted
        // layers need to track their superlayer's bounds.
        #[cfg(target_os = "macos")]
        layer.setAutoresizingMask(
            objc2_quartz_core::CAAutoresizingMask::LayerWidthSizable
                | objc2_quartz_core::CAAutoresizingMask::LayerHeightSizable,
        );
    }

    /// Creates a new headless MetalRenderer for offscreen rendering without a window.
    ///
    /// This renderer can render scenes to images without requiring a CAMetalLayer,
    /// window, or AppKit. Use `render_scene_to_image()` to render scenes.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub fn new_headless(instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>) -> Result<Self> {
        let device = Self::create_device()?;
        Self::new_internal(device, None, true, instance_buffer_pool)
    }

    #[cfg(target_os = "macos")]
    fn create_device() -> Result<Retained<ProtocolObject<dyn MTLDevice>>> {
        // Prefer low‐power integrated GPUs on Intel Mac. On Apple
        // Silicon, there is only ever one GPU, so this is equivalent to
        // `metal::Device::system_default()`.
        if let Some(device) = MTLCopyAllDevices()
            .iter()
            .min_by_key(|device| (device.isRemovable(), !device.isLowPower()))
        {
            Ok(device)
        } else {
            // For some reason `all()` can return an empty list, see https://github.com/zed-industries/zed/issues/37689
            // In that case, we fall back to the system default device.
            log::error!(
                "Unable to enumerate Metal devices; attempting to use system default device"
            );
            Self::system_default_device()
        }
    }

    #[cfg(target_os = "ios")]
    fn create_device() -> Result<Retained<ProtocolObject<dyn MTLDevice>>> {
        Self::system_default_device()
    }

    fn system_default_device() -> Result<Retained<ProtocolObject<dyn MTLDevice>>> {
        MTLCreateSystemDefaultDevice().context("accessing a compatible Metal device")
    }

    pub(crate) fn new_internal(
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        layer: Option<Retained<CAMetalLayer>>,
        opaque: bool,
        instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
    ) -> Result<Self> {
        #[cfg(feature = "runtime_shaders")]
        let library = device
            .newLibraryWithSource_options_error(
                &NSString::from_str(SHADERS_SOURCE_FILE),
                Some(&objc2_metal::MTLCompileOptions::new()),
            )
            .context("building Metal library")?;
        #[cfg(not(feature = "runtime_shaders"))]
        let library = device
            .newLibraryWithData_error(&dispatch2::DispatchData::from_static_bytes(
                SHADERS_METALLIB,
            ))
            .context("loading Metal library")?;

        // Shared memory can be used only if CPU and GPU share the same memory space.
        // https://developer.apple.com/documentation/metal/setting-resource-storage-modes
        // iOS does not support managed resources. Its simulator may report a
        // non-unified host GPU even though resources must still use shared storage.
        let is_unified_memory = cfg!(target_os = "ios") || device.hasUnifiedMemory();
        // Only Apple GPUs can create shared-storage textures on macOS.
        // https://developer.apple.com/documentation/metal/mtlgpufamily
        let is_apple_gpu = device.supportsFamily(MTLGPUFamily::Apple1);

        let path_tiles_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "path_tiles",
            "path_tile_vertex",
            "path_tile_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let shadows_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "shadows",
            "shadow_vertex",
            "shadow_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let quads_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "quads",
            "quad_vertex",
            "quad_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let opaque_quads_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "opaque_quads",
            "opaque_quad_vertex",
            "opaque_quad_fragment",
            MTLPixelFormat::BGRA8Unorm,
            false,
        )?;
        let underlines_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "underlines",
            "underline_vertex",
            "underline_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let monochrome_sprites_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "monochrome_sprites",
            "monochrome_sprite_vertex",
            "monochrome_sprite_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let polychrome_sprites_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "polychrome_sprites",
            "polychrome_sprite_vertex",
            "polychrome_sprite_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let surfaces_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "surfaces",
            "surface_vertex",
            "surface_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let native_views_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "native_views",
            "native_view_vertex",
            "native_view_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true, // fast rounded clips blend partially covered native-view holes.
        )?;

        // A backdrop mixes the blurred copy into what it covers rather than laying it over:
        // the punch scales the destination by `1 - k`, the draw after it adds `blurred * k`.
        // Laying it over cost a see-through window its transparency. Backdrops are drawn in
        // the scene's own passes, so they share its depth attachment; the other filter
        // pipelines run in passes of their own, without one.
        let filter_pipeline = |label, vertex, fragment, blend, in_scene| {
            build_filter_pipeline_state(&device, &library, label, vertex, fragment, blend, in_scene)
        };
        let backdrops_pipeline_state = filter_pipeline(
            "backdrops",
            "backdrop_vertex",
            "backdrop_fragment",
            FilterBlend::Add,
            true,
        )?;
        let backdrop_punch_pipeline_state = filter_pipeline(
            "backdrop_punch",
            "backdrop_vertex",
            "backdrop_punch_fragment",
            FilterBlend::Punch,
            true,
        )?;
        let gaussian_pipeline_state = filter_pipeline(
            "gaussian",
            "filter_vertex",
            "gaussian_fragment",
            FilterBlend::Replace,
            false,
        )?;
        let kawase_down_pipeline_state = filter_pipeline(
            "kawase_down",
            "filter_vertex",
            "kawase_down_fragment",
            FilterBlend::Replace,
            false,
        )?;
        let kawase_up_pipeline_state = filter_pipeline(
            "kawase_up",
            "filter_vertex",
            "kawase_up_fragment",
            FilterBlend::Replace,
            false,
        )?;
        let blit_pipeline_state = filter_pipeline(
            "blit",
            "filter_vertex",
            "blit_fragment",
            FilterBlend::Replace,
            false,
        )?;
        let composite_pipeline_state = filter_pipeline(
            "composite",
            "filter_vertex",
            "mask_fragment",
            FilterBlend::Over,
            false,
        )?;

        let depth_write_state = build_depth_stencil_state(&device, true)?;
        let depth_test_state = build_depth_stencil_state(&device, false)?;

        let command_queue = crate::fast::dynamic_textures::command_queue(&device)?;
        let supports_shared_storage = cfg!(target_os = "ios") || is_apple_gpu;
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "PlatformWindow::sprite_atlas requires Arc, not Send or Sync"
        )]
        let sprite_atlas = Arc::new(MetalAtlas::new(device.clone(), supports_shared_storage));
        crate::fast::dynamic_textures::init(device.clone(), supports_shared_storage);
        let mut cache = ptr::null_mut();
        // SAFETY: The output pointer is writable and both optional attribute dictionaries are absent.
        let status = unsafe {
            CVMetalTextureCache::create(None, None, &device, None, ptr::NonNull::from(&mut cache))
        };
        anyhow::ensure!(
            status == kCVReturnSuccess,
            "creating CoreVideo Metal texture cache: status {status}"
        );
        let cache = ptr::NonNull::new(cache).context("retrieving CoreVideo Metal texture cache")?;
        // SAFETY: The successful create call transfers ownership of this non-null cache.
        let core_video_texture_cache = unsafe { CFRetained::from_raw(cache) };

        Ok(Self {
            device,
            layer,
            presents_with_transaction: false,
            display_link_mode: DisplayLinkMode::Detached,
            is_apple_gpu,
            is_unified_memory,
            opaque,
            shows_native_views: false,
            fast_layers: Default::default(),
            command_queue,
            path_tiles_pipeline_state,
            shadows_pipeline_state,
            quads_pipeline_state,
            opaque_quads_pipeline_state,
            underlines_pipeline_state,
            monochrome_sprites_pipeline_state,
            polychrome_sprites_pipeline_state,
            surfaces_pipeline_state,
            native_views_pipeline_state,
            backdrops_pipeline_state,
            backdrop_punch_pipeline_state,
            gaussian_pipeline_state,
            kawase_down_pipeline_state,
            kawase_up_pipeline_state,
            blit_pipeline_state,
            composite_pipeline_state,
            custom_pipeline_states: FxHashMap::default(),
            filter_targets: FilterTargets::default(),
            frame_pacing: Arc::default(),
            committed_at: Instant::now(),
            frame_time: Instant::now(),
            depth_write_state,
            depth_test_state,
            depth_texture: None,
            instance_buffer_pool,
            sprite_atlas,
            core_video_texture_cache,
            #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
            headless_render_target: None,
        })
    }

    pub fn layer(&self) -> Option<&CAMetalLayer> {
        self.layer.as_deref()
    }

    pub fn layer_ptr(&self) -> *mut CAMetalLayer {
        self.layer
            .as_ref()
            .map(|layer| Retained::as_ptr(layer).cast_mut())
            .unwrap_or(ptr::null_mut())
    }

    pub fn sprite_atlas(&self) -> &Arc<MetalAtlas> {
        &self.sprite_atlas
    }

    /// Draw the next frame into `drawable` instead of asking the layer for one.
    ///
    /// A `CAMetalDisplayLink` hands out each frame's drawable early enough for
    /// the frame to reach the display on time; `nextDrawable` would instead
    /// wait for the compositor to release one. Pass `None` once the frame is
    /// done, so a drawable the frame did not use goes back to the layer.
    ///
    /// Returns the drawable this replaces: after a frame, `Some` means the
    /// frame neither drew nor presented.
    ///
    /// This is a setter rather than a guard scoped to one frame because the
    /// window releases its lock on the renderer while GPUI draws.
    pub fn set_frame_drawable(
        &mut self,
        drawable: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>>,
    ) -> Option<Retained<ProtocolObject<dyn CAMetalDrawable>>> {
        match &mut self.display_link_mode {
            DisplayLinkMode::Attached { drawable: current } => mem::replace(current, drawable),
            DisplayLinkMode::Detached => {
                // Only a live link hands out drawables, and a link is detached
                // only after it has been invalidated.
                debug_assert!(
                    drawable.is_none(),
                    "received a display link drawable while detached"
                );
                None
            }
        }
    }

    /// Record whether a `CAMetalDisplayLink` drives the layer. While one
    /// does, frames are drawn only into the drawables it hands out.
    pub fn set_display_link_attached(&mut self, attached: bool) {
        self.display_link_mode = if attached {
            DisplayLinkMode::Attached { drawable: None }
        } else {
            DisplayLinkMode::Detached
        };
    }

    pub fn is_display_link_attached(&self) -> bool {
        matches!(self.display_link_mode, DisplayLinkMode::Attached { .. })
    }

    pub fn presents_with_transaction(&self) -> bool {
        self.presents_with_transaction
    }

    pub fn set_presents_with_transaction(&mut self, presents_with_transaction: bool) {
        self.presents_with_transaction = presents_with_transaction;
        if let Some(layer) = &self.layer {
            layer.setPresentsWithTransaction(presents_with_transaction);
        }
    }

    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        crate::fast::layers::TileCache::clear(&mut self.fast_layers);
        if let Some(layer) = &self.layer {
            layer.setDrawableSize(CGSize::new(size.width.0 as f64, size.height.0 as f64));
        }
        // Targets made for the old size are freed now rather than held until the next frame
        // that draws a filter rebuilds them.
        if self.filter_targets.size != size {
            self.filter_targets = FilterTargets::default();
        }
    }

    /// One filter target for a drawable of `viewport_size`, created if no frame has drawn
    /// through it at that size since it was last released.
    fn filter_texture(
        &mut self,
        target: FilterTarget,
        viewport_size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        if self.filter_targets.size != viewport_size {
            self.filter_targets = FilterTargets {
                size: viewport_size,
                ..FilterTargets::default()
            };
        }
        let slot = self.filter_targets.slot(target);
        if slot.is_none() {
            let shrink = target.shrink() as usize;
            let descriptor = MTLTextureDescriptor::new();
            // SAFETY: Both sides are at least one texel and this descriptor creates a 2D texture.
            unsafe {
                descriptor
                    .setWidth((i32::from(viewport_size.width).max(1) as usize / shrink).max(1));
                descriptor
                    .setHeight((i32::from(viewport_size.height).max(1) as usize / shrink).max(1));
            }
            descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            descriptor.setStorageMode(MTLStorageMode::Private);
            descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            let texture = self
                .device
                .newTextureWithDescriptor(&descriptor)
                .context("allocating filter target")?;
            *slot = Some(Scratch {
                texture,
                used: self.frame_time,
            });
        }
        let scratch = slot.as_mut().context("filter target")?;
        scratch.used = self.frame_time;
        Ok(scratch.texture.clone())
    }

    /// Frees offscreen targets that no frame has drawn through for `IDLE_RELEASE`. Every frame
    /// checks this itself, so a caller only needs it for a window that has stopped drawing.
    pub fn release_idle_targets(&mut self) {
        self.release_targets_idle_at(Instant::now());
    }

    /// Drops every offscreen target that no frame has drawn through within `IDLE_RELEASE` of
    /// `now`. A command buffer retains what it encodes, so a target an earlier frame still uses
    /// on the GPU stays alive until that frame completes.
    fn release_targets_idle_at(&mut self, now: Instant) {
        for slot in self.filter_targets.slots() {
            if slot
                .as_ref()
                .is_some_and(|scratch| now.duration_since(scratch.used) >= IDLE_RELEASE)
            {
                *slot = None;
            }
        }
    }

    pub fn update_transparency(&mut self, transparent: bool) {
        self.opaque = !transparent;
        if let Some(layer) = &self.layer {
            layer.setOpaque(self.opaque && !self.shows_native_views);
        }
    }

    pub fn destroy(&self) {
        // nothing to do
    }

    pub fn draw(&mut self, scene: &Scene) {
        let layer = match &self.layer {
            Some(l) => l.clone(),
            None => {
                log::error!(
                    "draw() called on headless renderer - use render_scene_to_image() instead"
                );
                return;
            }
        };
        // Native views sit beneath the layer, so it can only be opaque, and
        // eligible for direct-to-display presentation, while none are showing.
        let shows_native_views = !scene.native_views.is_empty();
        if shows_native_views != self.shows_native_views {
            self.shows_native_views = shows_native_views;
            layer.setOpaque(self.opaque && !shows_native_views);
        }
        let drawable = match &mut self.display_link_mode {
            DisplayLinkMode::Attached { drawable } => {
                let Some(drawable) = drawable.take() else {
                    log::error!("skipped a frame drawn outside its display link's update");
                    return;
                };
                drawable
            }
            DisplayLinkMode::Detached => {
                let Some(drawable) = layer.nextDrawable() else {
                    log::error!(
                        "failed to retrieve next drawable, drawable size: {:?}",
                        layer.drawableSize()
                    );
                    return;
                };
                drawable
            }
        };
        // A display link's drawable was sized when the link handed it out,
        // which can be before a resize the layer has since taken.
        let texture = drawable.texture();
        let viewport_size: Size<DevicePixels> = size(
            (texture.width() as i32).into(),
            (texture.height() as i32).into(),
        );

        let command_buffer = match self.render_frame(scene, &drawable.texture(), viewport_size) {
            Ok(command_buffer) => command_buffer,
            Err(error) => {
                log::error!("failed to render: {error:#}");
                return;
            }
        };

        self.frame_pacing.in_flight.fetch_add(1, Ordering::SeqCst);
        let pacing = self.frame_pacing.clone();
        let block = RcBlock::new(
            move |_: ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| pacing.frame_done(),
        );
        // SAFETY: Metal copies the live block and invokes it once after this frame completes.
        unsafe {
            command_buffer.addCompletedHandler(RcBlock::as_ptr(&block));
        }
        self.committed_at = Instant::now();

        if self.presents_with_transaction {
            command_buffer.commit();
            command_buffer.waitUntilScheduled();
            drawable.present();
        } else {
            command_buffer.presentDrawable(ProtocolObject::from_ref(&*drawable));
            command_buffer.commit();
        }
    }

    /// Whether the GPU is still running the last frame `draw` committed. Drawing another one now
    /// would queue it behind that frame and block in `next_drawable` once the drawables run out,
    /// which holds input back by every frame in the queue. A `true` arms the waker set with
    /// `set_frame_waker`, so the window draws as soon as the GPU is done rather than a whole
    /// display tick later.
    pub fn gpu_behind(&self) -> bool {
        if self.committed_at.elapsed() >= FRAME_STALL {
            return false;
        }
        let pacing = &self.frame_pacing;
        pacing.waiting.store(true, Ordering::SeqCst);
        if pacing.in_flight.load(Ordering::SeqCst) == 0 {
            pacing.waiting.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// Sets what asks the window for a frame once a frame `gpu_behind` held back has finished on
    /// the GPU. It runs on a Metal completion thread.
    pub fn set_frame_waker(&self, wake: impl Fn() + Send + Sync + 'static) {
        *self.frame_pacing.wake.lock() = Some(Box::new(wake));
    }

    pub(crate) fn render_frame(
        &mut self,
        scene: &Scene,
        texture: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        self.frame_time = Instant::now();
        crate::fast::layers::raster::rasterize_tiles(self, scene);
        let mut writer = InstanceBufferWriter::new(
            &self.device,
            &self.instance_buffer_pool,
            self.is_unified_memory,
        )?;
        let instance_bindings = write_instances(scene, &mut writer).with_context(|| {
            format!(
                "writing instance data: {} paths, {} shadows, {} quads, {} underlines, {} mono, {} poly, {} surfaces",
                scene.paths.len(),
                scene.shadows.len(),
                scene.quads.len(),
                scene.underlines.len(),
                scene.monochrome_sprites.len(),
                scene.polychrome_sprites.len(),
                scene.surfaces.len(),
            )
        })?;
        let mut surface_textures = Vec::new();
        let command_buffer = self.fast_frame(
            scene,
            &instance_bindings,
            &mut writer, // fast child scenes append their own instance bindings.
            texture,
            viewport_size,
            &mut surface_textures,
        )?;

        self.release_targets_idle_at(self.frame_time);

        let instance_buffer_pool = self.instance_buffer_pool.clone();
        let used = writer.offset;
        let frame_resources = Cell::new(Some((writer.finish(), surface_textures)));
        instance_buffer_pool.lock().settle(used);
        let block = RcBlock::new(
            move |_: ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                if let Some((instance_buffer, _surface_textures)) = frame_resources.take() {
                    instance_buffer_pool.lock().release(instance_buffer);
                }
            },
        );
        // SAFETY: Metal copies the live block and invokes it once after this frame completes.
        // Its captures own the frame resources and use the pool mutex when returning the buffer.
        unsafe {
            command_buffer.addCompletedHandler(RcBlock::as_ptr(&block));
        }

        Ok(command_buffer)
    }

    /// Renders the scene to a texture and returns the pixel data as an RGBA image.
    /// This does not present the frame to screen - useful for visual testing
    /// where we want to capture what would be rendered without displaying it.
    ///
    /// Note: This requires a layer-backed renderer. For headless rendering,
    /// use `render_scene_to_image()` instead.
    #[cfg(any(test, feature = "test-support"))]
    pub fn render_to_image(&mut self, scene: &Scene) -> Result<RgbaImage> {
        let layer = self
            .layer
            .clone()
            .ok_or_else(|| anyhow::anyhow!("render_to_image requires a layer-backed renderer"))?;
        let viewport_size = layer.drawableSize();
        let viewport_size: Size<DevicePixels> = size(
            (viewport_size.width.ceil() as i32).into(),
            (viewport_size.height.ceil() as i32).into(),
        );
        // CAMetalDisplayLink owns the drawable, so render into a texture we own.
        self.render_offscreen(scene, viewport_size)
    }

    /// Renders a scene to an image without requiring a window or CAMetalLayer.
    ///
    /// This is the primary method for headless rendering. It creates an offscreen
    /// texture, renders the scene to it, and returns the pixel data as an RGBA image.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<RgbaImage> {
        if size.width.0 <= 0 || size.height.0 <= 0 {
            anyhow::bail!("Invalid size for render_scene_to_image: {:?}", size);
        }

        // Headless callers do not have a Cocoa event-loop pool to release
        // autoreleased command buffers and render-pass descriptors.
        objc2::rc::autoreleasepool(|_| self.render_offscreen(scene, size))
    }

    /// Renders a scene into a new offscreen texture of `size` and reads it
    /// back, without presenting anything.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    fn render_offscreen(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<RgbaImage> {
        if size.width.0 <= 0 || size.height.0 <= 0 {
            anyhow::bail!("Invalid size for render_offscreen: {:?}", size);
        }

        let texture_descriptor = MTLTextureDescriptor::new();
        // SAFETY: The dimensions are positive and this descriptor creates a 2D texture.
        unsafe {
            texture_descriptor.setWidth(size.width.0 as usize);
            texture_descriptor.setHeight(size.height.0 as usize);
        }
        texture_descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        texture_descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
        // Like the atlas, only Apple GPUs can create shared textures on macOS;
        // Intel Macs cannot, even with unified memory. iOS has no managed storage.
        let uses_shared_storage = cfg!(target_os = "ios") || self.is_apple_gpu;
        texture_descriptor.setStorageMode(if uses_shared_storage {
            MTLStorageMode::Shared
        } else {
            MTLStorageMode::Managed
        });
        let target_texture = self
            .device
            .newTextureWithDescriptor(&texture_descriptor)
            .context("allocating offscreen render target")?;

        let command_buffer = self.render_frame(scene, &target_texture, size)?;

        // Managed textures require an explicit blit synchronize before the CPU
        // can read back the rendered data. Without this, get_bytes returns
        // stale zeros.
        if !uses_shared_storage {
            let blit = command_buffer
                .blitCommandEncoder()
                .context("creating blit command encoder")?;
            blit.synchronizeResource(ProtocolObject::from_ref(&*target_texture));
            blit.endEncoding();
        }

        command_buffer.commit();
        command_buffer.waitUntilCompleted();

        read_texture_to_image(&target_texture)
    }

    /// Renders a scene to a reused offscreen texture without reading pixels
    /// back or blocking on GPU completion.
    ///
    /// This mirrors the CPU cost of presenting a frame to a window (scene
    /// encoding, instance buffer writes, command submission) and is used by
    /// headless benchmark rendering, where the produced pixels are never
    /// inspected.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        if size.width.0 <= 0 || size.height.0 <= 0 {
            anyhow::bail!("Invalid size for render_scene: {:?}", size);
        }

        objc2::rc::autoreleasepool(|_| {
            let needs_new_target = self.headless_render_target.as_ref().is_none_or(|texture| {
                texture.width() != size.width.0 as usize
                    || texture.height() != size.height.0 as usize
            });
            if needs_new_target {
                let texture_descriptor = MTLTextureDescriptor::new();
                unsafe {
                    texture_descriptor.setWidth(size.width.0 as usize);
                    texture_descriptor.setHeight(size.height.0 as usize);
                }
                texture_descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                texture_descriptor
                    .setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
                texture_descriptor.setStorageMode(MTLStorageMode::Private);
                self.headless_render_target = Some(
                    self.device
                        .newTextureWithDescriptor(&texture_descriptor)
                        .context("allocating headless render target")?,
                );
            }
            let target_texture = self
                .headless_render_target
                .clone()
                .context("retrieving headless render target")?;

            let command_buffer = self.render_frame(scene, &target_texture, size)?;

            // Commit without waiting, mirroring presentation to a real window where
            // the CPU doesn't block on the GPU.
            command_buffer.commit();
            Ok(())
        })
    }

    fn draw_primitives_to_texture(
        &mut self,
        scene: &Scene,
        instance_bindings: &InstanceBindings,
        texture: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
        surface_textures: &mut Vec<CFRetained<CVMetalTexture>>,
    ) -> Result<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        let command_queue = self.command_queue.clone();
        let command_buffer = command_queue
            .commandBuffer()
            .context("creating command buffer")?;
        crate::fast::dynamic_textures::encode_uploads(&command_buffer);
        let alpha = if self.opaque { 1. } else { 0. };

        // Filtered layers are drawn offscreen and composited back at their place in the drawing
        // order, and backdrops blur what the frame has drawn up to theirs. The opaque pass draws
        // opaque quads ahead of their place, which neither survives, so a frame with either
        // draws every quad in order with blending and leaves the depth buffer untested.
        let filtered =
            filters_enabled() && (!scene.effects.is_empty() || !scene.backdrops.is_empty());
        // Backdrops read what the frame has drawn so far, which a drawable cannot be sampled from,
        // so a frame carrying them is drawn offscreen and blitted back at the end.
        let mirrored = filtered && !scene.backdrops.is_empty();
        let main_texture = match mirrored {
            true => self.filter_texture(FilterTarget::Frame, viewport_size)?,
            false => texture.retain(),
        };
        // A zero scale also keeps the quad pass from culling the quads the opaque pass would draw.
        let depth_scale = match filtered {
            true => 0.,
            false => quad_depth_scale(scene.quads.len()),
        };

        let command_encoder = self.scene_encoder(
            &command_buffer,
            &main_texture,
            viewport_size,
            Some(MTLClearColor {
                red: 0.,
                green: 0.,
                blue: 0.,
                alpha,
            }),
            depth_scale,
        )?;
        if !filtered {
            self.draw_opaque_quads(scene.quads.len(), instance_bindings, &command_encoder);
            command_encoder.setDepthStencilState(Some(&self.depth_test_state));
        }

        let mut encoder = Some(command_encoder);
        let result = self.draw_batches(
            scene,
            instance_bindings,
            &command_buffer,
            &main_texture,
            viewport_size,
            depth_scale,
            filtered,
            surface_textures,
            &mut encoder,
        );
        end_encoding(&mut encoder);
        result?;

        if mirrored {
            self.filter_pass(
                &command_buffer,
                &self.blit_pipeline_state,
                &main_texture,
                texture,
                None,
                None,
            )?;
        }

        Ok(command_buffer)
    }

    /// Starts a pass of scene primitives into `texture`, cleared to `clear` or keeping what it
    /// holds, with the vertex globals every scene pipeline reads bound.
    fn scene_encoder(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        texture: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
        clear: Option<MTLClearColor>,
        depth_scale: f32,
    ) -> Result<Encoder> {
        let depth_texture = self.depth_texture_matching(texture)?;
        let encoder = new_render_pass(
            command_buffer,
            texture,
            Some(&depth_texture),
            viewport_size,
            match clear {
                Some(_) => MTLLoadAction::Clear,
                None => MTLLoadAction::Load,
            },
            clear.unwrap_or(TRANSPARENT),
        )?;
        crate::fast::rounded_clip::default_mask(&encoder);
        bind_globals(&encoder, viewport_size, depth_scale);
        Ok(encoder)
    }

    /// Draws the scene's batches in order. In a `filtered` frame, a batch inside filtered layers
    /// is drawn into their offscreen targets, which are filtered and composited back once the
    /// batches leave them. `encoder` is the open pass, which this replaces as it goes.
    #[allow(clippy::too_many_arguments)]
    fn draw_batches(
        &mut self,
        scene: &Scene,
        instance_bindings: &InstanceBindings,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        main_texture: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
        depth_scale: f32,
        filtered: bool,
        surface_textures: &mut Vec<CFRetained<CVMetalTexture>>,
        encoder: &mut Option<Encoder>,
    ) -> Result<()> {
        let mut stack: Vec<usize> = Vec::new();
        // What each open layer will be composited through: neighbours that ask for the same filter
        // share one target, so a list of separately blurred rows costs one pass, not one per row.
        let mut spans: Vec<Bounds<ScaledPixels>> = Vec::new();
        let mut quad_cursor: u32 = 0;
        let mut path_tile_cursor = 0;

        for batch in scene.batches() {
            if filtered {
                let wanted = scene
                    .filtered(scene.batch_order(&batch))
                    .map(|index| scene.filter_chain(index))
                    .unwrap_or_default();
                let shared = stack
                    .iter()
                    .zip(wanted.iter())
                    .take_while(|(open, next)| open == next)
                    .count();

                let mut merged = false;
                while stack.len() > shared {
                    if stack.len() == shared + 1
                        && wanted.len() == stack.len()
                        && let Some(open) = stack.last_mut()
                        && let Some(span) = spans.last_mut()
                    {
                        let next = scene.effects[wanted[shared]];
                        if scene.effects[*open].can_merge_with(&next) {
                            *open = wanted[shared];
                            *span = span.union(&next.destination_clip());
                            merged = true;
                            break;
                        }
                    }

                    let Some(index) = stack.pop() else { break };
                    let layer = scene.effects[index];
                    let clip = spans.pop().unwrap_or_else(|| layer.destination_clip());
                    end_encoding(encoder);
                    let onto = self.close_layer(
                        command_buffer,
                        layer,
                        clip,
                        stack.len(),
                        main_texture,
                        viewport_size,
                    )?;
                    *encoder = Some(self.scene_encoder(
                        command_buffer,
                        &onto,
                        viewport_size,
                        None,
                        depth_scale,
                    )?);
                }

                for index in wanted.iter().skip(shared + usize::from(merged)) {
                    if stack.len() >= LAYER_DEPTH {
                        break;
                    }
                    let target =
                        self.filter_texture(FilterTarget::Layer(stack.len()), viewport_size)?;
                    end_encoding(encoder);
                    *encoder = Some(self.scene_encoder(
                        command_buffer,
                        &target,
                        viewport_size,
                        Some(TRANSPARENT),
                        depth_scale,
                    )?);
                    stack.push(*index);
                    spans.push(scene.effects[*index].destination_clip());
                }
            }

            let command_encoder = encoder.as_deref().context("no open render pass")?;
            // Quad shaders assign each quad its own depth.
            // In every other batch type, the depth is fixed to the position of the quad cursor.
            let (znear, zfar) = if matches!(&batch, PrimitiveBatch::Quads(_)) {
                (0.0, 1.0)
            } else {
                let depth = quad_depth(quad_cursor, depth_scale) as f64;
                (depth, depth)
            };
            command_encoder.setViewport(MTLViewport {
                originX: 0.0,
                originY: 0.0,
                width: i32::from(viewport_size.width) as f64,
                height: i32::from(viewport_size.height) as f64,
                znear,
                zfar,
            });

            match batch {
                PrimitiveBatch::Shadows(range) => {
                    self.draw_shadows(range, instance_bindings, command_encoder)
                }
                PrimitiveBatch::Quads(range) => {
                    quad_cursor += range.len() as u32;
                    self.draw_quads(range, instance_bindings, command_encoder)
                }
                PrimitiveBatch::Shaders { shader, range } => self.draw_shader_batch(
                    shader,
                    range,
                    instance_bindings,
                    viewport_size,
                    depth_scale,
                    command_encoder,
                ),
                PrimitiveBatch::Paths(range) => {
                    let tiles_start = path_tile_cursor;
                    path_tile_cursor += scene.paths[range]
                        .iter()
                        .map(PaintedPath::tile_count)
                        .sum::<usize>();
                    self.draw_path_tiles(
                        tiles_start..path_tile_cursor,
                        instance_bindings,
                        command_encoder,
                    )
                }
                PrimitiveBatch::Underlines(range) => {
                    self.draw_underlines(range, instance_bindings, command_encoder)
                }
                PrimitiveBatch::MonochromeSprites { texture_id, range } => self
                    .draw_monochrome_sprites(texture_id, range, instance_bindings, command_encoder),
                PrimitiveBatch::PolychromeSprites { texture_id, range } => self
                    .draw_polychrome_sprites(texture_id, range, instance_bindings, command_encoder),
                PrimitiveBatch::Surfaces(range) => self.draw_surfaces(
                    &scene.surfaces[range.clone()],
                    range.start,
                    instance_bindings,
                    command_encoder,
                    surface_textures,
                )?,
                PrimitiveBatch::NativeViews(range) => {
                    self.draw_native_views(range, instance_bindings, command_encoder)
                }
                PrimitiveBatch::Backdrops(range) => {
                    if !filtered {
                        continue;
                    }
                    let backdrops = &scene.backdrops[range.clone()];
                    let sigma = backdrops
                        .iter()
                        .fold(0., |widest: f32, backdrop| widest.max(backdrop.blur));
                    // A backdrop samples the blur only within its own bounds, so the passes
                    // are scissored to the union of the batch's, grown by the kernel inside
                    // `blur_source`, rather than run over the whole frame.
                    let clip = backdrops
                        .iter()
                        .map(|backdrop| backdrop.bounds)
                        .reduce(|union, bounds| union.union(&bounds));

                    end_encoding(encoder);
                    let source = self.backdrop_source(
                        command_buffer,
                        main_texture,
                        stack.len(),
                        viewport_size,
                        clip.map(|clip| clip.dilate(BlurPasses::for_sigma(sigma).source_margin())),
                    )?;
                    let blurred = self.blur_source(
                        command_buffer,
                        &source,
                        false,
                        sigma,
                        clip,
                        viewport_size,
                    )?;
                    let target = match stack.len().checked_sub(1) {
                        Some(depth) => {
                            self.filter_texture(FilterTarget::Layer(depth), viewport_size)?
                        }
                        None => main_texture.retain(),
                    };
                    let resumed = self.scene_encoder(
                        command_buffer,
                        &target,
                        viewport_size,
                        None,
                        depth_scale,
                    )?;
                    self.draw_backdrops(
                        range,
                        instance_bindings,
                        &blurred,
                        viewport_size,
                        &resumed,
                    );
                    *encoder = Some(resumed);
                }
                PrimitiveBatch::SubpixelSprites { .. } => unreachable!(),
            }
        }

        while let Some(index) = stack.pop() {
            let layer = scene.effects[index];
            let clip = spans.pop().unwrap_or_else(|| layer.destination_clip());
            end_encoding(encoder);
            let onto = self.close_layer(
                command_buffer,
                layer,
                clip,
                stack.len(),
                main_texture,
                viewport_size,
            )?;
            *encoder = Some(self.scene_encoder(
                command_buffer,
                &onto,
                viewport_size,
                None,
                depth_scale,
            )?);
        }

        Ok(())
    }

    /// Blurs a filtered layer that has just closed, when its filter asks for a blur, composites
    /// it into its parent and returns the parent, so the caller can resume drawing there.
    /// `depth` is the closed layer's own nesting depth.
    fn close_layer(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        layer: LayerEffect,
        clip: Bounds<ScaledPixels>,
        depth: usize,
        main_texture: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        let source = self.filter_texture(
            FilterTarget::Layer(depth.min(LAYER_DEPTH - 1)),
            viewport_size,
        )?;
        let onto = match depth.checked_sub(1) {
            Some(parent) => self.filter_texture(
                FilterTarget::Layer(parent.min(LAYER_DEPTH - 1)),
                viewport_size,
            )?,
            None => main_texture.retain(),
        };
        let blurred = match layer.filter.blurs() {
            true => self.blur_source(
                command_buffer,
                &source,
                true,
                layer.filter.blur,
                Some(layer.blur_bounds(clip)),
                viewport_size,
            )?,
            false => source,
        };
        self.composite_layer(command_buffer, &blurred, &onto, layer, clip, viewport_size)?;
        Ok(onto)
    }

    /// Clamps a region to the target it is drawn into, shrunk to the blur step it runs at.
    fn scissor(
        bounds: Bounds<ScaledPixels>,
        viewport_size: Size<DevicePixels>,
        shrink: u32,
    ) -> Option<MTLScissorRect> {
        let shrink = shrink as f32;
        let width = (i32::from(viewport_size.width) as f32 / shrink).floor();
        let height = (i32::from(viewport_size.height) as f32 / shrink).floor();
        let left = (bounds.origin.x.0 / shrink).floor().clamp(0., width);
        let top = (bounds.origin.y.0 / shrink).floor().clamp(0., height);
        let right = ((bounds.origin.x.0 + bounds.size.width.0) / shrink)
            .ceil()
            .clamp(left, width);
        let bottom = ((bounds.origin.y.0 + bounds.size.height.0) / shrink)
            .ceil()
            .clamp(top, height);
        if right <= left || bottom <= top {
            return None;
        }

        Some(MTLScissorRect {
            x: left as usize,
            y: top as usize,
            width: (right - left) as usize,
            height: (bottom - top) as usize,
        })
    }

    /// Draws one full-screen pass of a filter from `source` into `target`.
    fn filter_pass(
        &self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
        source: &ProtocolObject<dyn MTLTexture>,
        target: &ProtocolObject<dyn MTLTexture>,
        params: Option<&BlurParams>,
        within: Option<MTLScissorRect>,
    ) -> Result<()> {
        let target_size = size(
            DevicePixels(target.width() as i32),
            DevicePixels(target.height() as i32),
        );
        // A scissored pass leaves the rest of its target alone, and the passes after it read only
        // what the passes before them wrote. Clearing the whole target first is a full write of a
        // window-sized texture, which on a tiled GPU costs more than a narrow blur itself.
        let load = match within {
            Some(_) => MTLLoadAction::DontCare,
            None => MTLLoadAction::Clear,
        };
        let encoder =
            new_render_pass(command_buffer, target, None, target_size, load, TRANSPARENT)?;
        encoder.setRenderPipelineState(pipeline);
        // SAFETY: The texture and the copied parameters match the filter shaders' slots.
        unsafe {
            encoder.setFragmentTexture_atIndex(Some(source), FilterInputIndex::Source as usize);
            if let Some(params) = params {
                encoder.setFragmentBytes_length_atIndex(
                    ptr::NonNull::from(params).cast(),
                    mem::size_of::<BlurParams>(),
                    FilterInputIndex::Params as usize,
                );
            }
        }
        if let Some(within) = within {
            encoder.setScissorRect(within);
        }
        // SAFETY: The filter vertex shader makes the full-target strip from its vertex ids alone.
        unsafe {
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, 4);
        }
        encoder.endEncoding();
        Ok(())
    }

    /// Blurs a source and returns the target holding the result. A narrow blur comes back at
    /// full size, a wide one at the level [`Kawase::settled`] names, and whatever samples it
    /// stretches it back up. A `spare` source is a layer nothing reads again, so a gaussian
    /// writes its result back into it rather than into a full-size target of its own.
    fn blur_source(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        source: &ProtocolObject<dyn MTLTexture>,
        spare: bool,
        sigma: f32,
        clip: Option<Bounds<ScaledPixels>>,
        viewport_size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        match BlurPasses::for_sigma(sigma) {
            BlurPasses::Gaussian(sigma) => {
                self.gaussian_blur(command_buffer, source, spare, sigma, clip, viewport_size)
            }
            BlurPasses::Kawase(kawase) => {
                self.kawase_blur(command_buffer, source, kawase, clip, viewport_size)
            }
        }
    }

    /// Blurs a source across into the scratch target and down into level zero, or back into a
    /// `spare` source, both at full size. The pass across covers the clip grown by the kernel,
    /// since the pass down reads that far above and below it.
    fn gaussian_blur(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        source: &ProtocolObject<dyn MTLTexture>,
        spare: bool,
        sigma: f32,
        clip: Option<Bounds<ScaledPixels>>,
        viewport_size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        let across = BlurParams {
            direction: [1., 0.],
            radius: sigma,
            pad: 0.,
        };
        let down = BlurParams {
            direction: [0., 1.],
            radius: sigma,
            pad: 0.,
        };
        let scratch = self.filter_texture(FilterTarget::Scratch, viewport_size)?;
        let settled = match spare {
            true => source.retain(),
            false => self.filter_texture(FilterTarget::Level(0), viewport_size)?,
        };
        let within = |margin: f32| {
            clip.and_then(|clip| Self::scissor(clip.dilate(ScaledPixels(margin)), viewport_size, 1))
        };
        let reach = (sigma * GAUSSIAN_REACH).ceil() + 1.;

        self.filter_pass(
            command_buffer,
            &self.gaussian_pipeline_state,
            source,
            &scratch,
            Some(&across),
            within(reach),
        )?;
        self.filter_pass(
            command_buffer,
            &self.gaussian_pipeline_state,
            &scratch,
            &settled,
            Some(&down),
            within(1.),
        )?;
        Ok(settled)
    }

    /// Blurs a source with a dual Kawase blur and returns the level it settled at.
    fn kawase_blur(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        source: &ProtocolObject<dyn MTLTexture>,
        kawase: Kawase,
        clip: Option<Bounds<ScaledPixels>>,
        viewport_size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        let params = BlurParams {
            direction: [0., 0.],
            radius: kawase.offset,
            pad: 0.,
        };
        let levels = (1..=kawase.levels)
            .map(|level| self.filter_texture(FilterTarget::Level(level), viewport_size))
            .collect::<Result<Vec<_>>>()?;
        // Every pass covers the clip grown by what all the passes together read, which is at
        // least what the ones after it still need. A texel more keeps the bilinear taps on the
        // clip's own edge off texels nothing has written.
        let reach = kawase.reach();
        let within = |level: usize| {
            let shrink = 1u32 << level;
            let grown = ScaledPixels(reach + shrink as f32);
            clip.and_then(|clip| Self::scissor(clip.dilate(grown), viewport_size, shrink))
        };

        let mut from = source;
        for (level, to) in (1..).zip(&levels) {
            self.filter_pass(
                command_buffer,
                &self.kawase_down_pipeline_state,
                from,
                to,
                Some(&params),
                within(level),
            )?;
            from = to;
        }
        let settled = &levels[kawase.settled - 1];
        self.filter_pass(
            command_buffer,
            &self.kawase_up_pipeline_state,
            from,
            settled,
            Some(&params),
            within(kawase.settled),
        )?;
        Ok(settled.clone())
    }

    /// Draws a filtered layer back into its parent, clipped to the layer's bounds.
    fn composite_layer(
        &self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        source: &ProtocolObject<dyn MTLTexture>,
        onto: &ProtocolObject<dyn MTLTexture>,
        layer: LayerEffect,
        clip: Bounds<ScaledPixels>,
        viewport_size: Size<DevicePixels>,
    ) -> Result<()> {
        let Some(within) = Self::scissor(layer.destination_scissor_bounds(clip), viewport_size, 1)
        else {
            return Ok(());
        };
        let encoder = new_render_pass(
            command_buffer,
            onto,
            None,
            viewport_size,
            MTLLoadAction::Load,
            TRANSPARENT,
        )?;
        encoder.setRenderPipelineState(&self.composite_pipeline_state);
        encoder.setScissorRect(within);
        self.draw_mask(
            &encoder,
            &[source],
            &mask_params(layer, clip),
            viewport_size,
        );
        encoder.endEncoding();
        Ok(())
    }

    /// Flattens open layers in source coordinates without changing their eventual composites.
    fn backdrop_source(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        frame: &ProtocolObject<dyn MTLTexture>,
        depth: usize,
        viewport_size: Size<DevicePixels>,
        clip: Option<Bounds<ScaledPixels>>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        if depth == 0 {
            return Ok(frame.retain());
        }
        let target = self.filter_texture(FilterTarget::Backdrop, viewport_size)?;
        let bounds = Bounds::new(
            point(ScaledPixels(0.), ScaledPixels(0.)),
            size(
                ScaledPixels(viewport_size.width.0 as f32),
                ScaledPixels(viewport_size.height.0 as f32),
            ),
        );
        let params = MaskParams {
            source_bounds: bounds,
            fade_bounds: bounds,
            scale: 1.,
            ..Default::default()
        };
        let mut sources = vec![frame.retain()];
        for level in 0..depth {
            sources.push(self.filter_texture(FilterTarget::Layer(level), viewport_size)?);
        }
        let sources: Vec<&ProtocolObject<dyn MTLTexture>> =
            sources.iter().map(|source| &**source).collect();
        let encoder = new_render_pass(
            command_buffer,
            &target,
            None,
            viewport_size,
            MTLLoadAction::Clear,
            TRANSPARENT,
        )?;
        if let Some(within) = clip.and_then(|clip| Self::scissor(clip, viewport_size, 1)) {
            encoder.setScissorRect(within);
        }
        encoder.setRenderPipelineState(&self.composite_pipeline_state);
        self.draw_mask(&encoder, &sources, &params, viewport_size);
        encoder.endEncoding();
        Ok(target)
    }

    /// Draws each source through `mask_fragment` over the whole target, in order.
    fn draw_mask(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        sources: &[&ProtocolObject<dyn MTLTexture>],
        params: &MaskParams,
        viewport_size: Size<DevicePixels>,
    ) {
        // SAFETY: The copied values and the textures match `mask_fragment`'s slots, and the
        // filter vertex shader makes the full-target strip from its vertex ids alone.
        unsafe {
            encoder.setFragmentBytes_length_atIndex(
                ptr::NonNull::from(&viewport_size).cast(),
                mem::size_of_val(&viewport_size),
                FilterInputIndex::ViewportSize as usize,
            );
            encoder.setFragmentBytes_length_atIndex(
                ptr::NonNull::from(params).cast(),
                mem::size_of::<MaskParams>(),
                FilterInputIndex::Params as usize,
            );
            for source in sources {
                encoder
                    .setFragmentTexture_atIndex(Some(*source), FilterInputIndex::Source as usize);
                encoder.drawPrimitives_vertexStart_vertexCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                );
            }
        }
    }

    fn draw_backdrops(
        &self,
        backdrops: Range<usize>,
        instance_bindings: &InstanceBindings,
        source: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if backdrops.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.backdrop_punch_pipeline_state);
        // SAFETY: The scene's backdrop range, the copied viewport and the blurred texture match
        // the backdrop shaders' slots. Metal retains the buffer and texture, and writer.finish
        // publishes the instance writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.backdrops.buffer),
                instance_bindings.backdrops.offset,
                FilterInputIndex::Backdrops as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.backdrops.buffer),
                instance_bindings.backdrops.offset,
                FilterInputIndex::Backdrops as usize,
            );
            command_encoder.setFragmentBytes_length_atIndex(
                ptr::NonNull::from(&viewport_size).cast(),
                mem::size_of_val(&viewport_size),
                FilterInputIndex::ViewportSize as usize,
            );
            command_encoder
                .setFragmentTexture_atIndex(Some(source), FilterInputIndex::Source as usize);
            // The hole first, the blurred copy into it second: together they are
            // `dst = mix(dst, blurred, k)`, which leaves a see-through window as clear as it was.
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                backdrops.len(),
                backdrops.start,
            );
            command_encoder.setRenderPipelineState(&self.backdrops_pipeline_state);
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                backdrops.len(),
                backdrops.start,
            );
        }
    }

    /// The pipeline of a custom shader, built the first time a frame draws it. `None` means it
    /// failed to build, which is logged once and leaves its instances undrawn.
    fn custom_pipeline_state(
        &mut self,
        shader: ShaderId,
    ) -> Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
        if let Some(pipeline) = self.custom_pipeline_states.get(&shader) {
            return pipeline.clone();
        }
        let pipeline = build_custom_pipeline_state(&self.device, shader)
            .inspect_err(|error| log::error!("{error:#}"))
            .ok();
        self.custom_pipeline_states.insert(shader, pipeline.clone());
        pipeline
    }

    /// Draws a batch of one custom shader. Its pipeline's buffer slots overlap the vertex
    /// globals of the pass, so they are bound again for the batches after it.
    pub(crate) fn draw_shader_batch(
        &mut self,
        shader: ShaderId,
        shaders: Range<usize>,
        instance_bindings: &InstanceBindings,
        viewport_size: Size<DevicePixels>,
        depth_scale: f32,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if shaders.is_empty() {
            return;
        }
        let Some(pipeline) = self.custom_pipeline_state(shader) else {
            return;
        };

        // Quads blend straight alpha on Metal, so the prelude leaves its colour unpremultiplied.
        let globals = CustomShaderGlobals {
            viewport_size: [
                i32::from(viewport_size.width) as f32,
                i32::from(viewport_size.height) as f32,
            ],
            premultiplied_alpha: 0,
            pad: 0,
        };
        let buffer = &instance_bindings.shaders;
        // naga reads the length of the instance buffer from here, though nothing it emits for
        // the prelude bounds checks against it.
        let length = buffer.buffer.length().saturating_sub(buffer.offset) as u32;
        let globals_slot = gpui::MslShader::GLOBALS_BUFFER as usize;
        let sizes_slot = gpui::MslShader::SIZES_BUFFER as usize;
        let instances_slot = gpui::MslShader::INSTANCES_BUFFER as usize;

        command_encoder.setRenderPipelineState(&pipeline);
        // SAFETY: The copied globals and length and the scene's shader range match the slots
        // naga's translation reads. Metal retains the buffer, and writer.finish publishes it.
        unsafe {
            let globals_bytes = ptr::NonNull::from(&globals).cast();
            let length_bytes = ptr::NonNull::from(&length).cast();
            let (globals_size, length_size) =
                (mem::size_of_val(&globals), mem::size_of_val(&length));
            command_encoder.setVertexBytes_length_atIndex(
                globals_bytes,
                globals_size,
                globals_slot,
            );
            command_encoder.setFragmentBytes_length_atIndex(
                globals_bytes,
                globals_size,
                globals_slot,
            );
            command_encoder.setVertexBytes_length_atIndex(length_bytes, length_size, sizes_slot);
            command_encoder.setFragmentBytes_length_atIndex(length_bytes, length_size, sizes_slot);
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&buffer.buffer),
                buffer.offset,
                instances_slot,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&buffer.buffer),
                buffer.offset,
                instances_slot,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                shaders.len(),
                shaders.start,
            );
        }
        bind_globals(command_encoder, viewport_size, depth_scale);
    }

    fn depth_texture_matching(
        &mut self,
        target: &ProtocolObject<dyn MTLTexture>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        if let Some(depth_texture) = &self.depth_texture
            && depth_texture.width() == target.width()
            && depth_texture.height() == target.height()
        {
            return Ok(depth_texture.clone());
        }
        let descriptor = MTLTextureDescriptor::new();
        // SAFETY: The size is the size of an existing render target, which the device supports.
        unsafe {
            descriptor.setWidth(target.width());
            descriptor.setHeight(target.height());
        }
        descriptor.setPixelFormat(MTLPixelFormat::Depth32Float);
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        // The depth buffer never leaves its render pass, so Apple GPUs can keep
        // it in tile memory without allocating any backing store.
        descriptor.setStorageMode(if self.is_apple_gpu {
            MTLStorageMode::Memoryless
        } else {
            MTLStorageMode::Private
        });
        let depth_texture = self
            .device
            .newTextureWithDescriptor(&descriptor)
            .context("allocating depth texture")?;
        self.depth_texture = Some(depth_texture.clone());
        Ok(depth_texture)
    }

    fn draw_opaque_quads(
        &self,
        quad_count: usize,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if quad_count == 0 {
            return;
        }
        let quad_count_value = quad_count as u32;

        command_encoder.setRenderPipelineState(&self.opaque_quads_pipeline_state);
        command_encoder.setDepthStencilState(Some(&self.depth_write_state));
        // SAFETY: The scene's quads and the copied count match the shader layouts and slots.
        // Metal retains the buffer, and writer.finish publishes its writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.quads.buffer),
                instance_bindings.quads.offset,
                QuadInputIndex::Quads as usize,
            );
            command_encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&quad_count_value).cast(),
                mem::size_of_val(&quad_count_value),
                QuadInputIndex::QuadCount as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                quad_count,
                0,
            );
        }
    }

    fn draw_native_views(
        &self,
        native_views: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if native_views.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.native_views_pipeline_state);
        // SAFETY: The SurfaceBounds instances match the shader layout and slot.
        // Metal retains the buffer, and writer.finish publishes its writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.native_views.buffer),
                instance_bindings.native_views.offset,
                SurfaceInputIndex::Surfaces as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                native_views.len(),
                native_views.start,
            );
        }
    }

    fn draw_path_tiles(
        &self,
        tiles: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if tiles.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.path_tiles_pipeline_state);
        // SAFETY: The scene's tile range and its curves and paints match the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.path_tiles.buffer),
                instance_bindings.path_tiles.offset,
                PathTileInputIndex::Tiles as usize,
            );
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.path_paints.buffer),
                instance_bindings.path_paints.offset,
                PathTileInputIndex::Paints as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.path_tiles.buffer),
                instance_bindings.path_tiles.offset,
                PathTileInputIndex::Tiles as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.path_curves.buffer),
                instance_bindings.path_curves.offset,
                PathTileInputIndex::Curves as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.path_paints.buffer),
                instance_bindings.path_paints.offset,
                PathTileInputIndex::Paints as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                tiles.len(),
                tiles.start,
            );
        }
    }

    fn draw_shadows(
        &self,
        shadows: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if shadows.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.shadows_pipeline_state);
        // SAFETY: The scene's shadow range matches the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.shadows.buffer),
                instance_bindings.shadows.offset,
                ShadowInputIndex::Shadows as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.shadows.buffer),
                instance_bindings.shadows.offset,
                ShadowInputIndex::Shadows as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                shadows.len(),
                shadows.start,
            );
        }
    }

    fn draw_quads(
        &self,
        quads: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if quads.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.quads_pipeline_state);
        // SAFETY: The scene's quad range matches the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.quads.buffer),
                instance_bindings.quads.offset,
                QuadInputIndex::Quads as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.quads.buffer),
                instance_bindings.quads.offset,
                QuadInputIndex::Quads as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                quads.len(),
                quads.start,
            );
        }
    }

    fn draw_underlines(
        &self,
        underlines: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if underlines.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.underlines_pipeline_state);
        // SAFETY: The scene's underline range matches the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.underlines.buffer),
                instance_bindings.underlines.offset,
                UnderlineInputIndex::Underlines as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.underlines.buffer),
                instance_bindings.underlines.offset,
                UnderlineInputIndex::Underlines as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                underlines.len(),
                underlines.start,
            );
        }
    }

    fn draw_monochrome_sprites(
        &self,
        texture_id: AtlasTextureId,
        sprites: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if sprites.is_empty() {
            return;
        }

        let Some(texture) = crate::fast::dynamic_textures::metal_texture(&self.device, texture_id)
            .or_else(|| self.sprite_atlas.metal_texture(texture_id))
        else {
            return;
        };
        let texture_size = size(
            DevicePixels(texture.width() as i32),
            DevicePixels(texture.height() as i32),
        );
        command_encoder.setRenderPipelineState(&self.monochrome_sprites_pipeline_state);
        // SAFETY: The scene's sprite range and copied sizes match the shader layouts and slots.
        // Metal retains the buffers and texture, and writer.finish publishes the instance writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.monochrome_sprites.buffer),
                instance_bindings.monochrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&texture_size).cast(),
                mem::size_of_val(&texture_size),
                SpriteInputIndex::AtlasTextureSize as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.monochrome_sprites.buffer),
                instance_bindings.monochrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setFragmentTexture_atIndex(
                Some(&texture),
                SpriteInputIndex::AtlasTexture as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                sprites.len(),
                sprites.start,
            );
        }
    }

    fn draw_polychrome_sprites(
        &self,
        texture_id: AtlasTextureId,
        sprites: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if sprites.is_empty() {
            return;
        }

        if crate::fast::layers::composite::draw_tiles(
            self,
            texture_id,
            &sprites,
            instance_bindings,
            command_encoder,
        ) {
            return;
        }
        let Some(texture) = crate::fast::dynamic_textures::metal_texture(&self.device, texture_id)
            .or_else(|| self.sprite_atlas.metal_texture(texture_id))
        else {
            return;
        };
        let texture_size = size(
            DevicePixels(texture.width() as i32),
            DevicePixels(texture.height() as i32),
        );
        command_encoder.setRenderPipelineState(&self.polychrome_sprites_pipeline_state);
        // SAFETY: The scene's sprite range and copied sizes match the shader layouts and slots.
        // Metal retains the buffers and texture, and writer.finish publishes the instance writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.polychrome_sprites.buffer),
                instance_bindings.polychrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&texture_size).cast(),
                mem::size_of_val(&texture_size),
                SpriteInputIndex::AtlasTextureSize as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.polychrome_sprites.buffer),
                instance_bindings.polychrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setFragmentTexture_atIndex(
                Some(&texture),
                SpriteInputIndex::AtlasTexture as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                sprites.len(),
                sprites.start,
            );
        }
    }

    fn draw_surfaces(
        &mut self,
        surfaces: &[PaintSurface],
        first_surface: usize,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        surface_textures: &mut Vec<CFRetained<CVMetalTexture>>,
    ) -> Result<()> {
        if surfaces.is_empty() {
            return Ok(());
        }

        command_encoder.setRenderPipelineState(&self.surfaces_pipeline_state);
        // SAFETY: The SurfaceBounds instances match the shader layout and slot.
        // Metal retains the buffers, and writer.finish publishes CPU writes before submission.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.surfaces.buffer),
                instance_bindings.surfaces.offset,
                SurfaceInputIndex::Surfaces as usize,
            );
        }

        for (index, surface) in surfaces.iter().enumerate() {
            let image_buffer = &surface.image_buffer;
            let texture_size = size(
                DevicePixels::from(CVPixelBufferGetWidth(image_buffer) as i32),
                DevicePixels::from(CVPixelBufferGetHeight(image_buffer) as i32),
            );

            let pixel_format = CVPixelBufferGetPixelFormatType(image_buffer);
            anyhow::ensure!(
                pixel_format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                "unsupported surface pixel format: {pixel_format:#x}"
            );

            let plane_texture = |plane, format| -> Result<CFRetained<CVMetalTexture>> {
                let width = CVPixelBufferGetWidthOfPlane(image_buffer, plane);
                let height = CVPixelBufferGetHeightOfPlane(image_buffer, plane);
                let mut texture = ptr::null_mut();
                // SAFETY: The buffer has two planes matching these formats and dimensions, and the output pointer is writable.
                let status = unsafe {
                    CVMetalTextureCache::create_texture_from_image(
                        None,
                        &self.core_video_texture_cache,
                        image_buffer,
                        None,
                        format,
                        width,
                        height,
                        plane,
                        ptr::NonNull::from(&mut texture),
                    )
                };
                anyhow::ensure!(
                    status == kCVReturnSuccess,
                    "creating CoreVideo Metal texture for plane {plane}: status {status}"
                );
                let texture =
                    ptr::NonNull::new(texture).context("retrieving CoreVideo Metal texture")?;
                // SAFETY: The successful create call transfers ownership of this non-null texture.
                Ok(unsafe { CFRetained::from_raw(texture) })
            };
            let y_texture = plane_texture(0, MTLPixelFormat::R8Unorm)?;
            let cb_cr_texture = plane_texture(1, MTLPixelFormat::RG8Unorm)?;
            let y_metal_texture =
                CVMetalTextureGetTexture(&y_texture).context("retrieving luma Metal texture")?;
            let cb_cr_metal_texture = CVMetalTextureGetTexture(&cb_cr_texture)
                .context("retrieving chroma Metal texture")?;

            // SAFETY: The size is copied from a live value, and both planes match their shader texture slots.
            // The frame completion handler retains the CoreVideo wrappers until GPU reads finish.
            unsafe {
                command_encoder.setVertexBytes_length_atIndex(
                    ptr::NonNull::from(&texture_size).cast(),
                    mem::size_of_val(&texture_size),
                    SurfaceInputIndex::TextureSize as usize,
                );
                command_encoder.setFragmentTexture_atIndex(
                    Some(&y_metal_texture),
                    SurfaceInputIndex::YTexture as usize,
                );
                command_encoder.setFragmentTexture_atIndex(
                    Some(&cb_cr_metal_texture),
                    SurfaceInputIndex::CbCrTexture as usize,
                );
            }
            surface_textures.extend([y_texture, cb_cr_texture]);

            // SAFETY: This draws one instance within the uploaded scene's surface range.
            unsafe {
                command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                    1,
                    first_surface + index,
                );
            }
        }
        Ok(())
    }
}

type Encoder = Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>;

const TRANSPARENT: MTLClearColor = MTLClearColor {
    red: 0.,
    green: 0.,
    blue: 0.,
    alpha: 0.,
};

/// Layer filters can be switched off from the environment to tell a rendering problem from a
/// compositing one.
fn filters_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("GPUI_FILTERS").as_deref() != Ok("0"))
}

fn end_encoding(encoder: &mut Option<Encoder>) {
    if let Some(encoder) = encoder.take() {
        encoder.endEncoding();
    }
}

/// Binds the vertex globals every scene pipeline reads.
fn bind_globals(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    viewport_size: Size<DevicePixels>,
    depth_scale: f32,
) {
    // SAFETY: Metal copies both values, which match every vertex shader's
    // `GlobalInputIndex_ViewportSize` and `GlobalInputIndex_DepthScale` arguments.
    unsafe {
        encoder.setVertexBytes_length_atIndex(
            ptr::NonNull::from(&viewport_size).cast(),
            mem::size_of_val(&viewport_size),
            GlobalInputIndex::ViewportSize as usize,
        );
        encoder.setVertexBytes_length_atIndex(
            ptr::NonNull::from(&depth_scale).cast(),
            mem::size_of_val(&depth_scale),
            GlobalInputIndex::DepthScale as usize,
        );
    }
}

fn new_command_encoder_for_texture(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    texture: &ProtocolObject<dyn MTLTexture>,
    depth_texture: &ProtocolObject<dyn MTLTexture>,
    viewport_size: Size<DevicePixels>,
    clear_color: MTLClearColor,
) -> Result<Encoder> {
    new_render_pass(
        command_buffer,
        texture,
        Some(depth_texture),
        viewport_size,
        MTLLoadAction::Clear,
        clear_color,
    )
}

/// Starts a render pass into `texture`. Scene passes carry a depth attachment, which never
/// outlives its pass; filter passes run without one.
fn new_render_pass(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    texture: &ProtocolObject<dyn MTLTexture>,
    depth_texture: Option<&ProtocolObject<dyn MTLTexture>>,
    viewport_size: Size<DevicePixels>,
    load: MTLLoadAction,
    clear_color: MTLClearColor,
) -> Result<Encoder> {
    let render_pass_descriptor = MTLRenderPassDescriptor::new();
    // SAFETY: Index zero is within the render pass's color attachment array.
    let color_attachment = unsafe {
        render_pass_descriptor
            .colorAttachments()
            .objectAtIndexedSubscript(0)
    };
    color_attachment.setTexture(Some(texture));
    color_attachment.setStoreAction(MTLStoreAction::Store);
    color_attachment.setLoadAction(load);
    color_attachment.setClearColor(clear_color);

    if let Some(depth_texture) = depth_texture {
        let depth_attachment = render_pass_descriptor.depthAttachment();
        depth_attachment.setTexture(Some(depth_texture));
        depth_attachment.setLoadAction(MTLLoadAction::Clear);
        depth_attachment.setClearDepth(0.0);
        // The depth buffer is only needed within this pass.
        depth_attachment.setStoreAction(MTLStoreAction::DontCare);
    }

    let command_encoder = command_buffer
        .renderCommandEncoderWithDescriptor(&render_pass_descriptor)
        .context("creating render command encoder")?;
    command_encoder.setViewport(MTLViewport {
        originX: 0.0,
        originY: 0.0,
        width: i32::from(viewport_size.width) as f64,
        height: i32::from(viewport_size.height) as f64,
        znear: 0.0,
        zfar: 1.0,
    });
    Ok(command_encoder)
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
fn read_texture_to_image(texture: &ProtocolObject<dyn MTLTexture>) -> Result<RgbaImage> {
    let width = texture.width() as u32;
    let height = texture.height() as u32;
    let bytes_per_row = width as usize * 4;
    let mut pixels = vec![0u8; height as usize * bytes_per_row];

    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width: width as usize,
            height: height as usize,
            depth: 1,
        },
    };
    unsafe {
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            ptr::NonNull::from(pixels.as_mut_slice()).cast(),
            bytes_per_row,
            region,
            0,
        );
    }

    // Convert BGRA to RGBA (swap B and R channels)
    for chunk in pixels.chunks_exact_mut(4) {
        chunk.swap(0, 2);
    }

    RgbaImage::from_raw(width, height, pixels).context("creating RGBA image from pixel data")
}

fn build_pipeline_state(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    label: &str,
    vertex_fn_name: &str,
    fragment_fn_name: &str,
    pixel_format: MTLPixelFormat,
    blending: bool,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vertex_fn = library
        .newFunctionWithName(&NSString::from_str(vertex_fn_name))
        .with_context(|| format!("locating vertex function {vertex_fn_name}"))?;
    let fragment_fn = library
        .newFunctionWithName(&NSString::from_str(fragment_fn_name))
        .with_context(|| format!("locating fragment function {fragment_fn_name}"))?;

    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setLabel(Some(&NSString::from_str(label)));
    descriptor.setVertexFunction(Some(vertex_fn.as_ref()));
    descriptor.setFragmentFunction(Some(fragment_fn.as_ref()));
    // SAFETY: Index zero is within the pipeline's color attachment array.
    let color_attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    color_attachment.setPixelFormat(pixel_format);
    color_attachment.setBlendingEnabled(blending);
    color_attachment.setRgbBlendOperation(MTLBlendOperation::Add);
    color_attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
    color_attachment.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
    color_attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
    color_attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    color_attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    crate::fast::rounded_clip::configure_native_hole_blend(label, &color_attachment);
    descriptor.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);

    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .with_context(|| format!("creating {label} render pipeline"))
}

fn build_depth_stencil_state(
    device: &ProtocolObject<dyn MTLDevice>,
    write_depth: bool,
) -> Result<Retained<ProtocolObject<dyn MTLDepthStencilState>>> {
    let descriptor = MTLDepthStencilDescriptor::new();
    descriptor.setDepthCompareFunction(MTLCompareFunction::Greater);
    descriptor.setDepthWriteEnabled(write_depth);
    device
        .newDepthStencilStateWithDescriptor(&descriptor)
        .context("creating depth stencil state")
}

/// The globals the custom shader prelude reads, laid out as its `GpuiShaderGlobals`.
#[repr(C)]
struct CustomShaderGlobals {
    viewport_size: [f32; 2],
    premultiplied_alpha: u32,
    pad: u32,
}

/// Translates a custom shader to MSL, compiles it and builds a pipeline that blends it the way
/// quads are blended.
fn build_custom_pipeline_state(
    device: &ProtocolObject<dyn MTLDevice>,
    shader: ShaderId,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let program = gpui::shader_program(shader)
        .with_context(|| format!("custom shader {} was never registered", shader.0))?;
    let msl = program.to_msl()?;
    let library = device
        .newLibraryWithSource_options_error(
            &NSString::from_str(&msl.source),
            Some(&objc2_metal::MTLCompileOptions::new()),
        )
        .with_context(|| format!("compiling custom shader `{}`", program.label))?;
    build_pipeline_state(
        device,
        &library,
        &program.label,
        &msl.vertex_entry,
        &msl.fragment_entry,
        MTLPixelFormat::BGRA8Unorm,
        true,
    )
}

/// An offscreen target created the first time a frame needs it and released once it has gone
/// `IDLE_RELEASE` without use.
struct Scratch {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    used: Instant,
}

/// One of the offscreen targets filters draw through.
#[derive(Clone, Copy)]
enum FilterTarget {
    /// The accumulated background of all open layers before a backdrop samples it.
    Backdrop,
    /// The frame itself, drawn offscreen so a backdrop can sample what lies under it.
    Frame,
    /// The target a filtered layer is drawn into, by nesting depth.
    Layer(usize),
    /// One blur level, the frame's size halved as many times as its index. Level zero holds a
    /// finished gaussian.
    Level(usize),
    /// Where a gaussian keeps its pass across before the pass down.
    Scratch,
}

impl FilterTarget {
    /// How many times smaller than the frame the target is on each side.
    fn shrink(self) -> u32 {
        match self {
            Self::Level(level) => 1 << level,
            Self::Frame | Self::Layer(_) | Self::Scratch | Self::Backdrop => 1,
        }
    }
}

/// Offscreen targets a frame needs to blur and mask what it has drawn, all made for one
/// drawable size. Each one is allocated the first time a frame draws through it, so a frame
/// with one shallow blur pays for the targets it touches rather than for every depth and level.
#[derive(Default)]
struct FilterTargets {
    size: Size<DevicePixels>,
    frame: Option<Scratch>,
    backdrop: Option<Scratch>,
    layers: [Option<Scratch>; LAYER_DEPTH],
    levels: [Option<Scratch>; KAWASE_LEVELS + 1],
    scratch: Option<Scratch>,
}

impl FilterTargets {
    fn slot(&mut self, target: FilterTarget) -> &mut Option<Scratch> {
        match target {
            FilterTarget::Backdrop => &mut self.backdrop,
            FilterTarget::Frame => &mut self.frame,
            FilterTarget::Layer(depth) => &mut self.layers[depth],
            FilterTarget::Level(level) => &mut self.levels[level],
            FilterTarget::Scratch => &mut self.scratch,
        }
    }

    fn slots(&mut self) -> impl Iterator<Item = &mut Option<Scratch>> {
        std::iter::once(&mut self.frame)
            .chain(std::iter::once(&mut self.backdrop))
            .chain(self.layers.iter_mut())
            .chain(self.levels.iter_mut())
            .chain(std::iter::once(&mut self.scratch))
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BlurParams {
    pub direction: [f32; 2],
    pub radius: f32,
    pub pad: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MaskParams {
    pub source_bounds: Bounds<ScaledPixels>,
    pub fade_bounds: Bounds<ScaledPixels>,
    pub transform_origin: [f32; 2],
    pub translation: [f32; 2],
    pub scale: f32,
    pub fade_top: f32,
    pub fade_bottom: f32,
    pub fade_left: f32,
    pub fade_right: f32,
    pub pad: f32,
}

const _: () = {
    assert!(mem::size_of::<MaskParams>() == 18 * mem::size_of::<f32>());
    assert!(mem::offset_of!(MaskParams, source_bounds) == 0);
    assert!(mem::offset_of!(MaskParams, fade_bounds) == 16);
    assert!(mem::offset_of!(MaskParams, transform_origin) == 32);
    assert!(mem::offset_of!(MaskParams, translation) == 40);
    assert!(mem::offset_of!(MaskParams, scale) == 48);
    assert!(mem::offset_of!(MaskParams, fade_top) == 52);
    assert!(mem::offset_of!(MaskParams, fade_bottom) == 56);
    assert!(mem::offset_of!(MaskParams, fade_left) == 60);
    assert!(mem::offset_of!(MaskParams, fade_right) == 64);
    assert!(mem::offset_of!(MaskParams, pad) == 68);
};

/// Slots of the filter shaders. Backdrops are drawn in scene passes, so their slots start after
/// the vertex globals, the way every primitive's do.
#[repr(C)]
pub enum FilterInputIndex {
    Backdrops = 2,
    ViewportSize = 3,
    Params = 4,
    Source = 5,
}

fn mask_params(layer: LayerEffect, destination_clip: Bounds<ScaledPixels>) -> MaskParams {
    // Unscaled layers keep the destination clip. A transformed layer must clip and fade in
    // source coordinates, before the final transform.
    let bounds = match layer.filter.transforms() {
        true => layer.source_bounds,
        false => destination_clip,
    };
    MaskParams {
        source_bounds: bounds,
        fade_bounds: bounds,
        transform_origin: [layer.transform_origin.x.0, layer.transform_origin.y.0],
        translation: [layer.filter.translate.x.0, layer.filter.translate.y.0],
        scale: layer.filter.scale,
        fade_top: layer.filter.fade_top,
        fade_bottom: layer.filter.fade_bottom,
        fade_left: layer.filter.fade_left,
        fade_right: layer.filter.fade_right,
        pad: 0.0,
    }
}

/// How a filter pipeline lands on what it covers.
#[derive(Clone, Copy, PartialEq)]
enum FilterBlend {
    /// Replaces the destination outright.
    Replace,
    /// Premultiplied source-over.
    Over,
    /// Adds itself to the destination, for the second half of a backdrop's mix.
    Add,
    /// Keeps `1 - src.a` of the destination and contributes nothing of its own, for the first
    /// half of a backdrop's mix.
    Punch,
}

/// Builds a filter pipeline. `in_scene` ones are drawn in scene passes, which carry the depth
/// attachment; the rest run in passes of their own.
fn build_filter_pipeline_state(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    label: &str,
    vertex_fn_name: &str,
    fragment_fn_name: &str,
    blend: FilterBlend,
    in_scene: bool,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vertex_fn = library
        .newFunctionWithName(&NSString::from_str(vertex_fn_name))
        .with_context(|| format!("locating vertex function {vertex_fn_name}"))?;
    let fragment_fn = library
        .newFunctionWithName(&NSString::from_str(fragment_fn_name))
        .with_context(|| format!("locating fragment function {fragment_fn_name}"))?;

    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setLabel(Some(&NSString::from_str(label)));
    descriptor.setVertexFunction(Some(vertex_fn.as_ref()));
    descriptor.setFragmentFunction(Some(fragment_fn.as_ref()));
    // SAFETY: Index zero is within the pipeline's color attachment array.
    let color_attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    color_attachment.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    color_attachment.setBlendingEnabled(blend != FilterBlend::Replace);
    if let Some((source, destination)) = match blend {
        FilterBlend::Replace => None,
        FilterBlend::Over => Some((MTLBlendFactor::One, MTLBlendFactor::OneMinusSourceAlpha)),
        FilterBlend::Add => Some((MTLBlendFactor::One, MTLBlendFactor::One)),
        FilterBlend::Punch => Some((MTLBlendFactor::Zero, MTLBlendFactor::OneMinusSourceAlpha)),
    } {
        color_attachment.setRgbBlendOperation(MTLBlendOperation::Add);
        color_attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
        color_attachment.setSourceRGBBlendFactor(source);
        color_attachment.setSourceAlphaBlendFactor(source);
        color_attachment.setDestinationRGBBlendFactor(destination);
        color_attachment.setDestinationAlphaBlendFactor(destination);
    }
    if in_scene {
        descriptor.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);
    }

    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .with_context(|| format!("creating {label} render pipeline"))
}

#[derive(Clone)]
pub(crate) struct InstanceBinding {
    pub(crate) buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    pub(crate) offset: usize,
}

pub(crate) struct InstanceBindings {
    backdrops: InstanceBinding,
    quads: InstanceBinding,
    shaders: InstanceBinding,
    path_tiles: InstanceBinding,
    path_curves: InstanceBinding,
    path_paints: InstanceBinding,
    shadows: InstanceBinding,
    underlines: InstanceBinding,
    monochrome_sprites: InstanceBinding,
    pub(crate) polychrome_sprites: InstanceBinding,
    surfaces: InstanceBinding,
    native_views: InstanceBinding,
}

// Shared by fast layer tiles and clipped child scenes.
pub(crate) fn write_instances(
    scene: &Scene,
    writer: &mut InstanceBufferWriter,
) -> Result<InstanceBindings> {
    let mut path_paints = Vec::with_capacity(scene.paths.len());
    let mut path_curves = Vec::new();
    let mut path_tiles = Vec::new();
    for path in &scene.paths {
        path.append_to(&mut path_paints, &mut path_curves, &mut path_tiles);
    }
    Ok(InstanceBindings {
        backdrops: writer.write(&scene.backdrops)?,
        quads: writer.write(&scene.quads)?,
        shaders: writer.write(&scene.shaders)?,
        path_tiles: writer.write(&path_tiles)?,
        path_curves: writer.write(&path_curves)?,
        path_paints: writer.write(&path_paints)?,
        shadows: writer.write(&scene.shadows)?,
        underlines: writer.write(&scene.underlines)?,
        monochrome_sprites: writer.write(&scene.monochrome_sprites)?,
        polychrome_sprites: writer.write(&scene.polychrome_sprites)?,
        surfaces: writer.write_iter(scene.surfaces.iter().map(|surface| SurfaceBounds {
            bounds: surface.bounds,
            content_mask: surface.content_mask,
        }))?,
        native_views: writer.write_iter(scene.native_views.iter().map(|native_view| {
            SurfaceBounds {
                bounds: native_view.bounds,
                content_mask: native_view.content_mask,
            }
        }))?,
    })
}

pub(crate) struct InstanceBufferWriter {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    pool: Arc<Mutex<InstanceBufferPool>>,
    unified_memory: bool,
    filled: Vec<(InstanceBuffer, usize)>,
    current: InstanceBuffer,
    offset: usize,
}

impl InstanceBufferWriter {
    pub(crate) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        pool: &Arc<Mutex<InstanceBufferPool>>,
        unified_memory: bool,
    ) -> Result<Self> {
        let current = pool.lock().acquire(device, unified_memory)?;
        Ok(Self {
            device: device.retain(),
            pool: pool.clone(),
            unified_memory,
            filled: Vec::new(),
            current,
            offset: 0,
        })
    }

    fn allocate<T>(&mut self, count: usize) -> Result<(InstanceBinding, &mut [MaybeUninit<T>])> {
        let size = mem::size_of::<T>() * count;
        let mut offset = self.offset.next_multiple_of(INSTANCE_BUFFER_ALIGNMENT);
        if offset + size > self.current.size {
            self.grow(size)?;
            offset = 0;
        }
        self.offset = offset + size;

        let binding = InstanceBinding {
            buffer: self.current.metal_buffer.clone(),
            offset,
        };
        // SAFETY: The aligned reservation lies within this frame's exclusively owned buffer and does not overlap prior writes.
        let values = unsafe {
            let start = self
                .current
                .metal_buffer
                .contents()
                .as_ptr()
                .cast::<u8>()
                .add(offset);
            slice::from_raw_parts_mut(start.cast::<MaybeUninit<T>>(), count)
        };
        Ok((binding, values))
    }

    fn write<T>(&mut self, values: &[T]) -> Result<InstanceBinding> {
        let (binding, destination) = self.allocate::<T>(values.len())?;
        // SAFETY: The disjoint source and destination hold the same number of T values, and the destination stays MaybeUninit.
        unsafe {
            ptr::copy_nonoverlapping(
                values.as_ptr(),
                destination.as_mut_ptr().cast::<T>(),
                values.len(),
            );
        }
        Ok(binding)
    }

    fn write_iter<T>(
        &mut self,
        values: impl ExactSizeIterator<Item = T>,
    ) -> Result<InstanceBinding> {
        let (binding, destination) = self.allocate::<T>(values.len())?;
        for (slot, value) in destination.iter_mut().zip(values) {
            slot.write(value);
        }
        Ok(binding)
    }

    fn grow(&mut self, required: usize) -> Result<()> {
        let mut pool = self.pool.lock();
        let buffer_size = (pool.buffer_size * 2)
            .max(required.next_power_of_two())
            .min(MAX_INSTANCE_BUFFER_SIZE);
        anyhow::ensure!(
            buffer_size >= required,
            "instance buffer needs {required} bytes, above the maximum of {MAX_INSTANCE_BUFFER_SIZE}"
        );
        anyhow::ensure!(
            buffer_size > self.current.size,
            "frame instance data exceeds the {MAX_INSTANCE_BUFFER_SIZE}-byte maximum"
        );
        if buffer_size != pool.buffer_size {
            log::info!("increased instance buffer size to {buffer_size}");
            pool.reset(buffer_size);
        }
        let buffer = pool.acquire(&self.device, self.unified_memory)?;
        drop(pool);

        let filled = mem::replace(&mut self.current, buffer);
        self.filled.push((filled, self.offset));
        self.offset = 0;
        Ok(())
    }

    pub(crate) fn finish(self) -> InstanceBuffer {
        let Self {
            unified_memory,
            filled,
            current,
            offset,
            ..
        } = self;

        if !unified_memory {
            for (buffer, written) in &filled {
                if *written == 0 {
                    continue;
                }
                buffer.metal_buffer.didModifyRange(NSRange {
                    location: 0,
                    length: *written,
                });
            }
            if offset > 0 {
                current.metal_buffer.didModifyRange(NSRange {
                    location: 0,
                    length: offset,
                });
            }
        }

        // Metal retains encoded resources until the command buffer completes.
        // Only the final, largest buffer is worth keeping in the pool.
        drop(filled);
        current
    }
}

/// Vertex buffer slots bound once per render pass and shared by every
/// pipeline. Each primitive's own slots start after these.
#[repr(C)]
enum GlobalInputIndex {
    ViewportSize = 0,
    DepthScale = 1,
}

#[repr(C)]
enum ShadowInputIndex {
    Shadows = 2,
}

#[repr(C)]
enum QuadInputIndex {
    Quads = 2,
    QuadCount = 3,
}

#[repr(C)]
enum UnderlineInputIndex {
    Underlines = 2,
}

#[repr(C)]
// Shared by atlas sprites and fast layer tile sprites.
pub(crate) enum SpriteInputIndex {
    Sprites = 2,
    AtlasTextureSize = 3,
    AtlasTexture = 4,
}

#[repr(C)]
enum SurfaceInputIndex {
    Surfaces = 2,
    TextureSize = 3,
    YTexture = 4,
    CbCrTexture = 5,
}

#[repr(C)]
enum PathTileInputIndex {
    Tiles = 2,
    Curves = 3,
    Paints = 4,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct SurfaceBounds {
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
pub struct MetalHeadlessRenderer {
    renderer: MetalRenderer,
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
impl MetalHeadlessRenderer {
    pub fn new() -> Result<Self> {
        let instance_buffer_pool = Arc::new(Mutex::new(InstanceBufferPool::default()));
        let renderer = MetalRenderer::new_headless(instance_buffer_pool)?;
        Ok(Self { renderer })
    }
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
impl gpui::PlatformHeadlessRenderer for MetalHeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<image::RgbaImage> {
        self.renderer.render_scene_to_image(scene, size)
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.renderer.render_scene(scene, size)
    }

    fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
        self.renderer.sprite_atlas().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Point;
    use objc2_core_foundation::{CFDictionary, CFType};
    use objc2_core_video::{
        CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
        CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    };
    use objc2_metal::MTLCommandBufferStatus;

    #[test]
    fn render_to_image_rejects_zero_sized_layer() -> Result<()> {
        let mut renderer = MetalRenderer::new(Default::default(), false, false)?;
        for (width, height) in [(0, 0), (0, 64), (64, 0)] {
            renderer.update_drawable_size(size(DevicePixels(width), DevicePixels(height)));
            assert!(renderer.render_to_image(&Scene::default()).is_err());
        }
        Ok(())
    }

    #[test]
    fn display_link_mode_consumes_and_clears_drawables() -> Result<()> {
        let mut renderer = MetalRenderer::new(Default::default(), false, false)?;
        renderer.update_drawable_size(size(DevicePixels(64), DevicePixels(64)));
        let drawable = renderer
            .layer()
            .and_then(|layer| layer.nextDrawable())
            .context("window renderer must supply a drawable")?;

        renderer.set_display_link_attached(true);
        assert!(matches!(
            renderer.display_link_mode,
            DisplayLinkMode::Attached { drawable: None }
        ));
        assert!(
            renderer
                .set_frame_drawable(Some(drawable.clone()))
                .is_none()
        );
        assert!(matches!(
            renderer.display_link_mode,
            DisplayLinkMode::Attached { drawable: Some(_) }
        ));
        renderer.draw(&Scene::default());
        assert!(matches!(
            renderer.display_link_mode,
            DisplayLinkMode::Attached { drawable: None }
        ));
        // A frame that drew consumed its drawable; one that didn't hands it back.
        assert!(
            renderer
                .set_frame_drawable(Some(drawable.clone()))
                .is_none()
        );
        assert!(renderer.set_frame_drawable(None).is_some());

        renderer.set_frame_drawable(Some(drawable));
        renderer.set_display_link_attached(false);
        assert!(matches!(
            renderer.display_link_mode,
            DisplayLinkMode::Detached
        ));
        Ok(())
    }

    #[test]
    fn render_core_video_surface() {
        let surface_properties_key = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
        let attributes = CFDictionary::from_slices(
            &[surface_properties_key],
            &[&*CFDictionary::<CFType, CFType>::empty()],
        );
        let mut image_buffer = ptr::null_mut();
        assert_eq!(
            unsafe {
                CVPixelBufferCreate(
                    None,
                    16,
                    16,
                    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                    Some(attributes.as_opaque()),
                    ptr::NonNull::from(&mut image_buffer),
                )
            },
            kCVReturnSuccess
        );
        let image_buffer = ptr::NonNull::new(image_buffer).unwrap();
        let image_buffer = unsafe { CFRetained::from_raw(image_buffer) };
        unsafe {
            assert_eq!(
                CVPixelBufferLockBaseAddress(&image_buffer, CVPixelBufferLockFlags::empty()),
                kCVReturnSuccess
            );
            for plane in 0..2 {
                let bytes = CVPixelBufferGetBaseAddressOfPlane(&image_buffer, plane).cast::<u8>();
                let length = CVPixelBufferGetBytesPerRowOfPlane(&image_buffer, plane)
                    * CVPixelBufferGetHeightOfPlane(&image_buffer, plane);
                slice::from_raw_parts_mut(bytes, length).fill(128);
            }
            assert_eq!(
                CVPixelBufferUnlockBaseAddress(&image_buffer, CVPixelBufferLockFlags::empty()),
                kCVReturnSuccess
            );
        }

        let bounds = Bounds {
            origin: Point::default(),
            size: size(ScaledPixels(16.0), ScaledPixels(16.0)),
        };
        let mut scene = Scene::default();
        scene.insert_primitive(PaintSurface {
            order: 0,
            bounds,
            content_mask: ContentMask { bounds },
            image_buffer: image_buffer.clone(),
        });
        drop(image_buffer);
        scene.finish();

        let mut renderer =
            MetalRenderer::new_headless(Arc::new(Mutex::new(InstanceBufferPool::default())))
                .unwrap();
        let image = renderer
            .render_scene_to_image(&scene, size(DevicePixels(16), DevicePixels(16)))
            .unwrap();
        for image::Rgba([red, green, blue, alpha]) in image.pixels() {
            assert!(red.abs_diff(128) <= 2);
            assert!(green.abs_diff(128) <= 2);
            assert!(blue.abs_diff(128) <= 2);
            assert_eq!(*alpha, 255);
        }

        let descriptor = MTLTextureDescriptor::new();
        unsafe {
            descriptor.setWidth(16);
            descriptor.setHeight(16);
        }
        descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        let uses_shared_storage = cfg!(target_os = "ios") || renderer.is_apple_gpu;
        descriptor.setStorageMode(if uses_shared_storage {
            MTLStorageMode::Shared
        } else {
            MTLStorageMode::Managed
        });
        let target_texture = renderer
            .device
            .newTextureWithDescriptor(&descriptor)
            .unwrap();
        let command_buffer = renderer
            .render_frame(
                &scene,
                &target_texture,
                size(DevicePixels(16), DevicePixels(16)),
            )
            .unwrap();
        if !uses_shared_storage {
            let blit = command_buffer.blitCommandEncoder().unwrap();
            blit.synchronizeResource(ProtocolObject::from_ref(&*target_texture));
            blit.endEncoding();
        }
        drop(scene);
        drop(renderer);
        command_buffer.commit();
        command_buffer.waitUntilCompleted();
        assert_eq!(command_buffer.status(), MTLCommandBufferStatus::Completed);
        assert_eq!(read_texture_to_image(&target_texture).unwrap(), image);
    }
}

#[cfg(test)]
#[path = "../../gpui/src/backdrop_test_fixture.rs"]
mod backdrop_fixture;

#[cfg(test)]
#[test]
fn nested_backdrops_sample_ancestor_layers() -> anyhow::Result<()> {
    use gpui::PlatformHeadlessRenderer as _;
    let mut renderer = MetalHeadlessRenderer::new()?;
    for blur in [3., 12.] {
        for depth in [0, 1, 2] {
            for inside in [false, true] {
                let scene = backdrop_fixture::scene(depth, blur, inside);
                let image = renderer.render_scene_to_image(
                    &scene,
                    gpui::size(gpui::DevicePixels(64), gpui::DevicePixels(64)),
                )?;
                backdrop_fixture::check(&image);
            }
        }
    }
    Ok(())
}

/// A custom shader drawn between two opaque quads: the quad after it must still cover it, so
/// the depth test and the vertex globals it overwrites both survive the shader batch.
#[cfg(test)]
#[test]
fn custom_shader_between_opaque_quads() -> anyhow::Result<()> {
    use gpui::{BorderStyle, Corners, Edges, Hsla, PlatformHeadlessRenderer as _, ShaderQuad};
    let shader = gpui::Shader::new(gpui::ShaderSource::new(
        "green",
        "fn shade(input: ShaderInput) -> vec4<f32> { return vec4<f32>(0.0, 1.0, 0.0, 1.0); }",
    ))?;
    let at = |x: f32, y: f32, width: f32, height: f32| {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    };
    let full = at(0., 0., 32., 32.);
    let quad = |bounds, color: Hsla| gpui::Quad {
        order: 0,
        border_style: BorderStyle::Solid,
        bounds,
        content_mask: ContentMask { bounds: full },
        background: color.into(),
        border_color: color,
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
        corner_smoothing: 0.,
        pad: 0,
    };
    let mut scene = Scene::default();
    scene.insert_primitive(quad(full, gpui::red()));
    scene.insert_primitive(ShaderQuad {
        order: 0,
        shader: shader.id(),
        opacity: 1.,
        time: 0.,
        bounds: at(0., 0., 16., 32.),
        content_mask: ContentMask { bounds: full },
        corner_radii: Corners::default(),
        scale_factor: 1.,
        pad: [0; 3],
        params: [0.; gpui::SHADER_PARAM_COUNT],
        colors: [[0.; 4]; gpui::SHADER_COLOR_COUNT],
    });
    // Rounded, so the quad pass draws it after the shader rather than the opaque pass before.
    scene.insert_primitive(gpui::Quad {
        corner_radii: Corners::all(ScaledPixels(1.)),
        ..quad(at(8., 8., 8., 8.), gpui::blue())
    });
    scene.finish();

    let mut renderer = MetalHeadlessRenderer::new()?;
    let image = renderer.render_scene_to_image(&scene, size(DevicePixels(32), DevicePixels(32)))?;
    assert_eq!(image.get_pixel(4, 24).0, [0, 255, 0, 255]);
    assert_eq!(image.get_pixel(24, 24).0, [255, 0, 0, 255]);
    assert_eq!(image.get_pixel(12, 12).0, [0, 0, 255, 255]);
    Ok(())
}
