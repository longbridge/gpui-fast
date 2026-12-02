//! The renderer's render pipelines, each made when something needs it.
//!
//! A pipeline is a `(set, kind)` pair: the PLAIN or the CLIPPED set
//! (`fast::lean_shaders::PipelineSet`) and one of the kinds of
//! [`PipelineKind`]. Making one costs what compiling and linking its programs
//! costs: on GL, where wgpu has no pipeline cache and the driver's own binary
//! cache is cleared by every install, 150-300 ms on an Adreno 506 for each of
//! the 20 of them (4.4-4.6 s before the first frame after an install), on
//! Vulkan with an empty driver cache 35-270 ms each on a Mali-G72.
//!
//! [`PipelineSlots`] holds a slot for each pair and everything needed to fill
//! one ([`PipelineFactory`]). A slot is filled
//!
//! * eagerly, all of them before the renderer is returned
//!   ([`Policy::Eager`]: Metal and desktop Vulkan, the tests,
//!   `GPUI_PIPELINES=eager`);
//! * or on first use, by [`PipelineSlots::get`] from the frame that draws with
//!   it, and, in the time the window has to spare, by
//!   [`gpui::IdleGpuWork::run`] (the window calls it when nothing has been
//!   drawn for a while, nothing is touched and nothing animates), in the order
//!   of [`PRIORITY`], so that most of what a page will use is made before it
//!   is needed ([`Policy::Lazy`]: GL);
//! * or the first frame's set before the renderer is returned (the first
//!   [`FIRST_FRAME`] of [`PRIORITY`]: what a first screen of text, cards and
//!   images draws with) and the rest as the lazy policy does
//!   ([`Policy::FirstFrame`]: Vulkan on Android, where the driver's pipeline
//!   cache is emptied by an install, an update and clearing the app's data).
//!
//! The shader modules are made the same way, when the first pipeline of their
//! set is.
//!
//! Every pipeline made is logged once with how it was made and how long it
//! took (`wgpu: pipeline plain/quads_flat made in 181 ms (on demand)`), the
//! first use of each once (`... first used`), and the moment the last one was
//! made once (`wgpu: all 19 render pipelines ready ...`).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::fast::lean_shaders::PipelineSet;
use crate::wgpu_renderer::{DEPTH_FORMAT, WgpuBindGroupLayouts};

/// What a pipeline draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PipelineKind {
    /// Quads that are none of the other two classes: the complete program.
    Quads,
    /// Quads with no rounded corner and no border.
    QuadsFlat,
    /// Quads with a rounded corner and/or an even border.
    QuadsShaped,
    Shadows,
    PathTiles,
    Underlines,
    MonoSprites,
    /// Only with dual-source blending (not on GL).
    SubpixelSprites,
    PolySprites,
    /// Images with no rounded corner and in colour.
    PolySpritesSimple,
    /// The opaque pass; only in the plain set.
    Opaque,
}

impl PipelineKind {
    pub(crate) const ALL: [PipelineKind; KINDS] = [
        PipelineKind::Quads,
        PipelineKind::QuadsFlat,
        PipelineKind::QuadsShaped,
        PipelineKind::Shadows,
        PipelineKind::PathTiles,
        PipelineKind::Underlines,
        PipelineKind::MonoSprites,
        PipelineKind::SubpixelSprites,
        PipelineKind::PolySprites,
        PipelineKind::PolySpritesSimple,
        PipelineKind::Opaque,
    ];

    fn name(self) -> &'static str {
        match self {
            PipelineKind::Quads => "quads",
            PipelineKind::QuadsFlat => "quads_flat",
            PipelineKind::QuadsShaped => "quads_shaped",
            PipelineKind::Shadows => "shadows",
            PipelineKind::PathTiles => "path_tiles",
            PipelineKind::Underlines => "underlines",
            PipelineKind::MonoSprites => "mono_sprites",
            PipelineKind::SubpixelSprites => "subpixel_sprites",
            PipelineKind::PolySprites => "poly_sprites",
            PipelineKind::PolySpritesSimple => "poly_sprites_simple",
            PipelineKind::Opaque => "opaque_quads",
        }
    }
}

const KINDS: usize = 11;

fn set_index(set: PipelineSet) -> usize {
    match set {
        PipelineSet::Plain => 0,
        PipelineSet::Clipped => 1,
    }
}

fn bit(set: PipelineSet, kind: PipelineKind) -> u32 {
    1 << (set_index(set) * KINDS + kind as usize)
}

/// The order the idle time makes pipelines in, which is the order a typical
/// first screen needs them in (measured on an app's first screen): the first frame uses the plain opaque pass, flat quads, shadows,
/// shaped quads and text and the clipped set's flat quads, shaped quads and
/// text (it is the content of a rounded clip scope); the images come in the
/// next 200 ms (plain and clipped, simple and complete), then paths; the
/// strike-through is an underline; complete quads, whatever
/// is clipped and rare, and subpixel text come last.
pub(crate) const PRIORITY: [(PipelineSet, PipelineKind); 21] = [
    (PipelineSet::Plain, PipelineKind::QuadsFlat),
    (PipelineSet::Plain, PipelineKind::QuadsShaped),
    (PipelineSet::Plain, PipelineKind::MonoSprites),
    (PipelineSet::Plain, PipelineKind::Opaque),
    (PipelineSet::Plain, PipelineKind::Shadows),
    (PipelineSet::Clipped, PipelineKind::QuadsFlat),
    (PipelineSet::Clipped, PipelineKind::QuadsShaped),
    (PipelineSet::Clipped, PipelineKind::MonoSprites),
    (PipelineSet::Plain, PipelineKind::PolySpritesSimple),
    (PipelineSet::Clipped, PipelineKind::PolySpritesSimple),
    (PipelineSet::Plain, PipelineKind::PolySprites),
    (PipelineSet::Clipped, PipelineKind::PolySprites),
    (PipelineSet::Plain, PipelineKind::PathTiles),
    (PipelineSet::Plain, PipelineKind::Underlines),
    (PipelineSet::Clipped, PipelineKind::Shadows),
    (PipelineSet::Plain, PipelineKind::Quads),
    (PipelineSet::Clipped, PipelineKind::Underlines),
    (PipelineSet::Clipped, PipelineKind::Quads),
    (PipelineSet::Clipped, PipelineKind::PathTiles),
    (PipelineSet::Plain, PipelineKind::SubpixelSprites),
    (PipelineSet::Clipped, PipelineKind::SubpixelSprites),
];

/// How many pipelines of [`PRIORITY`] the first frame of a typical screen uses: the plain
/// set's flat quads, shaped quads, text, opaque pass and shadows, and the
/// clipped set's flat quads, shaped quads and text. Measured on an app's
/// first screen on two phones: the `wgpu: pipeline ... first used` lines
/// of the first frame.
pub(crate) const FIRST_FRAME: usize = 8;

/// When pipelines are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Policy {
    /// All of them, before the renderer is returned.
    Eager,
    /// Each when first used, and the others in idle time.
    Lazy,
    /// The first [`FIRST_FRAME`] of [`PRIORITY`] before the renderer is
    /// returned, each of the others when first used or in idle time.
    FirstFrame,
}

impl Policy {
    /// What the renderer on `backend` does: lazy on GL (no pipeline cache,
    /// the driver's binary cache is gone after every install), the first
    /// frame's set and then lazy on Vulkan on Android (its cache is gone after
    /// every install too), eager elsewhere; `GPUI_PIPELINES=eager|lazy` in the
    /// environment says otherwise.
    pub(crate) fn for_backend(backend: wgpu::Backend) -> Policy {
        match std::env::var("GPUI_PIPELINES").as_deref() {
            Ok("eager") => Policy::Eager,
            Ok("lazy") => Policy::Lazy,
            _ if backend == wgpu::Backend::Gl => Policy::Lazy,
            _ if backend == wgpu::Backend::Vulkan && cfg!(target_os = "android") => {
                Policy::FirstFrame
            }
            _ => Policy::Eager,
        }
    }
}

/// How a pipeline came to be made, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Eager,
    /// A frame needed it.
    OnDemand,
    /// The window had time to spare.
    Idle,
}

impl Origin {
    fn name(self) -> &'static str {
        match self {
            Origin::Eager => "eager",
            Origin::OnDemand => "on demand",
            Origin::Idle => "idle",
        }
    }
}

/// Everything a pipeline is made from.
pub(crate) struct PipelineFactory {
    device: wgpu::Device,
    backend: wgpu::Backend,
    globals: wgpu::BindGroupLayout,
    instances: wgpu::BindGroupLayout,
    path_tiles: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
    clip: wgpu::BindGroupLayout,
    surface_format: wgpu::TextureFormat,
    color_target: wgpu::ColorTargetState,
    /// Shader sources, as the renderer's modules are made from them.
    shader_source: std::borrow::Cow<'static, str>,
    subpixel_source: std::borrow::Cow<'static, str>,
    dual_source_blending: bool,
    lean: bool,
    modules: [OnceLock<wgpu::ShaderModule>; 2],
    subpixel_modules: [OnceLock<wgpu::ShaderModule>; 2],
}

impl PipelineFactory {
    pub(crate) fn new(
        device: &wgpu::Device,
        layouts: &WgpuBindGroupLayouts,
        surface_format: wgpu::TextureFormat,
        premultiplied_alpha: bool,
        dual_source_blending: bool,
        shader_source: std::borrow::Cow<'static, str>,
        subpixel_source: std::borrow::Cow<'static, str>,
    ) -> Self {
        let blend_mode = if premultiplied_alpha {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        } else {
            wgpu::BlendState::ALPHA_BLENDING
        };
        let color_target = wgpu::ColorTargetState {
            format: surface_format,
            blend: Some(blend_mode),
            write_mask: wgpu::ColorWrites::ALL,
        };
        Self {
            device: device.clone(),
            backend: device.adapter_info().backend,
            globals: layouts.globals.clone(),
            instances: layouts.instances.clone(),
            path_tiles: layouts.path_tiles.clone(),
            texture: layouts.texture.clone(),
            clip: layouts.fast_rounded_clip.layout.clone(),
            surface_format,
            color_target,
            shader_source,
            subpixel_source,
            dual_source_blending,
            lean: crate::gpu_debug::lean_shaders(),
            modules: [OnceLock::new(), OnceLock::new()],
            subpixel_modules: [OnceLock::new(), OnceLock::new()],
        }
    }

    /// Whether the pair exists on this device: the opaque pass is the plain
    /// set's alone, and the subpixel pipeline needs dual-source blending.
    fn available(&self, set: PipelineSet, kind: PipelineKind) -> bool {
        match kind {
            PipelineKind::Opaque => set == PipelineSet::Plain,
            PipelineKind::SubpixelSprites => self.dual_source_blending,
            _ => true,
        }
    }

    fn module(&self, set: PipelineSet, subpixel: bool) -> &wgpu::ShaderModule {
        let (cells, source) = if subpixel {
            (&self.subpixel_modules, &self.subpixel_source)
        } else {
            (&self.modules, &self.shader_source)
        };
        cells[set_index(set)].get_or_init(|| {
            let started = Instant::now();
            let name = if subpixel {
                format!("gpui_subpixel_shaders_{}", set.name())
            } else {
                format!("gpui_shaders_{}", set.name())
            };
            let module = self
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: crate::debug_labels::hal_label(self.backend, &name),
                    source: crate::fast::lean_shaders::module_source_for(source, set, self.lean),
                });
            log::info!(
                "wgpu: shader module {name} made in {} ms",
                started.elapsed().as_millis()
            );
            module
        })
    }

    fn create(&self, set: PipelineSet, kind: PipelineKind) -> wgpu::RenderPipeline {
        let subpixel = kind == PipelineKind::SubpixelSprites;
        let module = self.module(set, subpixel);
        let (vs_entry, fs_entry) = match kind {
            PipelineKind::Quads => ("vs_quad", "fs_quad"),
            PipelineKind::QuadsFlat => ("vs_quad_flat", "fs_quad_flat"),
            PipelineKind::QuadsShaped => ("vs_quad_shaped", "fs_quad_shaped"),
            PipelineKind::Shadows => ("vs_shadow", "fs_shadow"),
            PipelineKind::PathTiles => ("vs_path_tile", "fs_path_tile"),
            PipelineKind::Underlines => ("vs_underline", "fs_underline"),
            PipelineKind::MonoSprites => ("vs_mono_sprite", "fs_mono_sprite"),
            PipelineKind::SubpixelSprites => ("vs_mono_sprite", "fs_subpixel_sprite"),
            PipelineKind::PolySprites => ("vs_poly_sprite", "fs_poly_sprite"),
            PipelineKind::PolySpritesSimple => ("vs_poly_sprite", "fs_poly_sprite_simple"),
            PipelineKind::Opaque => ("vs_opaque_quad", "fs_opaque_quad"),
        };
        let data_layout = if kind == PipelineKind::PathTiles {
            &self.path_tiles
        } else {
            &self.instances
        };
        let has_texture = matches!(
            kind,
            PipelineKind::MonoSprites
                | PipelineKind::SubpixelSprites
                | PipelineKind::PolySprites
                | PipelineKind::PolySpritesSimple
        );
        let color_target = match kind {
            PipelineKind::Opaque => wgpu::ColorTargetState {
                format: self.surface_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            },
            PipelineKind::SubpixelSprites => wgpu::ColorTargetState {
                format: self.surface_format,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Src1,
                        dst_factor: wgpu::BlendFactor::OneMinusSrc1,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                }),
                write_mask: wgpu::ColorWrites::COLOR,
            },
            _ => self.color_target.clone(),
        };
        let depth_write_enabled = kind == PipelineKind::Opaque;

        let mut bind_group_layouts = vec![Some(&self.globals), Some(data_layout)];
        if has_texture {
            bind_group_layouts.push(Some(&self.texture));
        }
        // Only the clipped set reads the rounded clip's group 3; a plain
        // pipeline's layout stops at its own groups.
        if set == PipelineSet::Clipped {
            bind_group_layouts.resize(3, None);
            bind_group_layouts.push(Some(&self.clip));
        }
        let label = match set {
            PipelineSet::Plain => kind.name().to_owned(),
            PipelineSet::Clipped => format!("clipped_{}", kind.name()),
        };
        let pipeline_layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: crate::debug_labels::hal_label(self.backend, &format!("{label}_layout")),
                bind_group_layouts: &bind_group_layouts,
                immediate_size: 0,
            });
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: crate::debug_labels::hal_label(self.backend, &label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some(vs_entry),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fs_entry),
                    targets: &[Some(color_target)],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(depth_write_enabled),
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
    }
}

/// What the log keeps of the pipelines made.
#[derive(Default)]
struct Made {
    eager: (u32, Duration),
    on_demand: (u32, Duration),
    idle: (u32, Duration),
}

/// A slot for each pipeline, and what fills them.
pub(crate) struct PipelineSlots {
    factory: PipelineFactory,
    slots: [[OnceLock<wgpu::RenderPipeline>; KINDS]; 2],
    /// Pipelines the factory can make, and how many are made.
    total: usize,
    made_count: AtomicU32,
    /// Which pipelines a frame has used (`bit`), to log each first use.
    used: AtomicU32,
    /// The renderer's start, for the log.
    started: Instant,
    made: Mutex<Made>,
    announced: AtomicBool,
}

impl PipelineSlots {
    pub(crate) fn new(factory: PipelineFactory) -> Self {
        let total = PipelineKind::ALL
            .iter()
            .flat_map(|kind| PipelineSet::BOTH.iter().map(move |set| (*set, *kind)))
            .filter(|(set, kind)| factory.available(*set, *kind))
            .count();
        Self {
            factory,
            slots: Default::default(),
            total,
            made_count: AtomicU32::new(0),
            used: AtomicU32::new(0),
            started: Instant::now(),
            made: Mutex::new(Made::default()),
            announced: AtomicBool::new(false),
        }
    }

    fn slot(&self, set: PipelineSet, kind: PipelineKind) -> &OnceLock<wgpu::RenderPipeline> {
        &self.slots[set_index(set)][kind as usize]
    }

    /// The pipeline, made now if nothing has made it yet.
    pub(crate) fn get(&self, set: PipelineSet, kind: PipelineKind) -> &wgpu::RenderPipeline {
        let pipeline = self.get_as(set, kind, Origin::OnDemand);
        self.note_use(set, kind);
        pipeline
    }

    fn get_as(
        &self,
        set: PipelineSet,
        kind: PipelineKind,
        origin: Origin,
    ) -> &wgpu::RenderPipeline {
        let slot = self.slot(set, kind);
        if let Some(pipeline) = slot.get() {
            return pipeline;
        }
        slot.get_or_init(|| {
            let started = Instant::now();
            let pipeline = self.factory.create(set, kind);
            self.note_made(set, kind, origin, started.elapsed());
            pipeline
        })
    }

    fn note_use(&self, set: PipelineSet, kind: PipelineKind) {
        let wanted = bit(set, kind);
        if self.used.load(Ordering::Relaxed) & wanted != 0 {
            return;
        }
        if self.used.fetch_or(wanted, Ordering::Relaxed) & wanted == 0 {
            log::info!(
                "wgpu: pipeline {}/{} first used (+{} ms since the renderer was made, \
                 {} of {} made)",
                set.name(),
                kind.name(),
                self.started.elapsed().as_millis(),
                self.made_count.load(Ordering::Relaxed),
                self.total,
            );
        }
    }

    fn note_made(&self, set: PipelineSet, kind: PipelineKind, origin: Origin, took: Duration) {
        let count = self.made_count.fetch_add(1, Ordering::Relaxed) + 1;
        let mut made = self
            .made
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tally = match origin {
            Origin::Eager => &mut made.eager,
            Origin::OnDemand => &mut made.on_demand,
            Origin::Idle => &mut made.idle,
        };
        tally.0 += 1;
        tally.1 += took;
        log::info!(
            "wgpu: pipeline {}/{} made in {} ms ({}; +{} ms since the renderer was made, \
             {count} of {})",
            set.name(),
            kind.name(),
            took.as_millis(),
            origin.name(),
            self.started.elapsed().as_millis(),
            self.total,
        );
        if count as usize == self.total && !self.announced.swap(true, Ordering::Relaxed) {
            log::info!(
                "wgpu: all {} render pipelines ready +{} ms after the renderer was made \
                 (eager {} in {} ms, on demand {} in {} ms, idle {} in {} ms)",
                self.total,
                self.started.elapsed().as_millis(),
                made.eager.0,
                made.eager.1.as_millis(),
                made.on_demand.0,
                made.on_demand.1.as_millis(),
                made.idle.0,
                made.idle.1.as_millis(),
            );
        }
    }

    /// How many pipelines this device has in all.
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    /// What a batch of subpixel sprites is drawn with: the subpixel pipeline
    /// where the device has dual-source blending, else the mono one.
    pub(crate) fn subpixel_kind(&self) -> PipelineKind {
        if self.factory.dual_source_blending {
            PipelineKind::SubpixelSprites
        } else {
            PipelineKind::MonoSprites
        }
    }

    /// How many pipelines no slot holds yet.
    pub(crate) fn pending(&self) -> usize {
        self.total - (self.made_count.load(Ordering::Relaxed) as usize).min(self.total)
    }

    /// How many pipelines are made.
    #[cfg(all(test, feature = "test-support"))]
    pub(crate) fn made(&self) -> usize {
        self.made_count.load(Ordering::Relaxed) as usize
    }

    /// Whether the pipeline is made.
    #[cfg(all(test, feature = "test-support"))]
    pub(crate) fn is_made(&self, set: PipelineSet, kind: PipelineKind) -> bool {
        self.slot(set, kind).get().is_some()
    }

    /// Makes every pipeline, in the order the old code did: the plain set,
    /// then the clipped one. Returns how long each set took.
    pub(crate) fn make_all(&self) -> (u128, u128) {
        let mut times = [0u128; 2];
        for set in PipelineSet::BOTH {
            let started = Instant::now();
            for kind in PipelineKind::ALL {
                if self.factory.available(set, kind) && self.slot(set, kind).get().is_none() {
                    self.get_as(set, kind, Origin::Eager);
                }
            }
            times[set_index(set)] = started.elapsed().as_millis();
        }
        (times[0], times[1])
    }

    /// Makes the first [`FIRST_FRAME`] pipelines of [`PRIORITY`] that nothing has
    /// made. Returns how long each set took, like [`Self::make_all`] (the
    /// shader modules included, as they are made with a set's first pipeline).
    pub(crate) fn make_first_frame(&self) -> (u128, u128) {
        let mut times = [0u128; 2];
        for (set, kind) in PRIORITY.into_iter().take(FIRST_FRAME) {
            if !self.factory.available(set, kind) || self.slot(set, kind).get().is_some() {
                continue;
            }
            let started = Instant::now();
            self.get_as(set, kind, Origin::Eager);
            times[set_index(set)] += started.elapsed().as_millis();
        }
        (times[0], times[1])
    }

    /// Makes the next pipeline in [`PRIORITY`] that nothing has made, and
    /// goes on with the next while `budget` has not run out: on a driver that
    /// has the programs in its cache a pipeline takes ~13 ms, on one that
    /// has not 150-300 ms, so a slice makes one slow one or a few quick ones.
    /// Returns whether any is still to make.
    pub(crate) fn make_next(&self, budget: Duration) -> bool {
        let started = Instant::now();
        for (set, kind) in PRIORITY {
            if !self.factory.available(set, kind) || self.slot(set, kind).get().is_some() {
                continue;
            }
            self.get_as(set, kind, Origin::Idle);
            if started.elapsed() >= budget {
                break;
            }
        }
        self.pending() > 0
    }

    /// Tests: whether the slots the factory can make are all made.
    #[cfg(all(test, feature = "test-support"))]
    pub(crate) fn all_made(&self) -> bool {
        self.pending() == 0
    }
}

impl gpui::IdleGpuWork for PipelineSlots {
    fn run(&self, budget: Duration) -> bool {
        self.make_next(budget)
    }
}
