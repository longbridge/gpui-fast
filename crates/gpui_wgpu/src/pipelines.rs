//! The renderer's render pipelines.
//!
//! A pipeline is a `(set, kind)` pair: the PLAIN or the CLIPPED set and one of
//! the kinds of [`PipelineKind`].
//!
//! The PLAIN set draws everything outside a rounded clip scope: its shader
//! module is `shaders.wgsl` as it is, and none of its pipeline layouts has the
//! rounded clip's bind group (group 3). The CLIPPED set draws the content of a
//! rounded clip scope: its shader module also has the rounded-clip helpers
//! (`fast::rounded_clip::shader`), every fragment program evaluates the stack of
//! clip edges, and every layout has group 3.

use crate::wgpu_renderer::{DEPTH_FORMAT, WgpuBindGroupLayouts};

/// Which of the two sets of pipelines a pipeline is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineSet {
    /// Everything outside a rounded clip scope: no clip code in any fragment
    /// program, no group 3 in any pipeline layout.
    Plain,
    /// The content of a rounded clip scope: every fragment program also
    /// evaluates the stack of clip edges (`fast::rounded_clip`).
    Clipped,
}

impl PipelineSet {
    const BOTH: [PipelineSet; 2] = [PipelineSet::Plain, PipelineSet::Clipped];

    pub(crate) fn index(self) -> usize {
        match self {
            PipelineSet::Plain => 0,
            PipelineSet::Clipped => 1,
        }
    }

    fn name(self) -> &'static str {
        match self {
            PipelineSet::Plain => "plain",
            PipelineSet::Clipped => "clipped",
        }
    }
}

/// What a pipeline draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// Only with dual-source blending.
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

    pub(crate) fn index(self) -> usize {
        self as usize
    }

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

pub(crate) const KINDS: usize = 11;

/// A pipeline for every `(set, kind)` pair the device has.
pub(crate) type PipelineTable = [[Option<wgpu::RenderPipeline>; KINDS]; 2];

/// Everything a pipeline is made from.
pub(crate) struct PipelineFactory<'a> {
    pub(crate) device: &'a wgpu::Device,
    pub(crate) layouts: &'a WgpuBindGroupLayouts,
    pub(crate) surface_format: wgpu::TextureFormat,
    pub(crate) premultiplied_alpha: bool,
    pub(crate) dual_source_blending: bool,
    /// The shader sources, as the renderer's modules are made from them: the
    /// main one and the subpixel one, which has the same shared code and
    /// `enable dual_source_blending;` first.
    pub(crate) shader_source: &'a str,
    pub(crate) subpixel_source: &'a str,
}

impl PipelineFactory<'_> {
    /// Makes every pipeline of both sets.
    pub(crate) fn make_all(&self) -> PipelineTable {
        let mut table = PipelineTable::default();
        for set in PipelineSet::BOTH {
            let main_module = self.module(set, false);
            let subpixel_module = self.dual_source_blending.then(|| self.module(set, true));
            for kind in PipelineKind::ALL {
                let module = match kind {
                    PipelineKind::SubpixelSprites => match &subpixel_module {
                        Some(module) => module,
                        None => continue,
                    },
                    // The opaque pass is the plain set's alone.
                    PipelineKind::Opaque if set == PipelineSet::Clipped => continue,
                    _ => &main_module,
                };
                table[set.index()][kind.index()] = Some(self.create(set, kind, module));
            }
        }
        table
    }

    fn module(&self, set: PipelineSet, subpixel: bool) -> wgpu::ShaderModule {
        let (label, source) = if subpixel {
            (
                format!("gpui_subpixel_shaders_{}", set.name()),
                self.subpixel_source,
            )
        } else {
            (format!("gpui_shaders_{}", set.name()), self.shader_source)
        };
        let source = match set {
            PipelineSet::Plain => source.to_owned(),
            PipelineSet::Clipped => crate::fast::rounded_clip::shader(source),
        };
        self.device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(&label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
    }

    fn create(
        &self,
        set: PipelineSet,
        kind: PipelineKind,
        module: &wgpu::ShaderModule,
    ) -> wgpu::RenderPipeline {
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
            &self.layouts.path_tiles
        } else {
            &self.layouts.instances
        };
        let has_texture = matches!(
            kind,
            PipelineKind::MonoSprites
                | PipelineKind::SubpixelSprites
                | PipelineKind::PolySprites
                | PipelineKind::PolySpritesSimple
        );
        let blend = if self.premultiplied_alpha {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        } else {
            wgpu::BlendState::ALPHA_BLENDING
        };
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
            _ => wgpu::ColorTargetState {
                format: self.surface_format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            },
        };
        let depth_write_enabled = kind == PipelineKind::Opaque;

        let mut bind_group_layouts = vec![Some(&self.layouts.globals), Some(data_layout)];
        if has_texture {
            bind_group_layouts.push(Some(&self.layouts.texture));
        }
        // Only the clipped set reads the rounded clip's group 3; a plain
        // pipeline's layout stops at its own groups.
        if set == PipelineSet::Clipped {
            bind_group_layouts.resize(3, None);
            bind_group_layouts.push(Some(&self.layouts.fast_rounded_clip.layout));
        }
        let label = match set {
            PipelineSet::Plain => kind.name().to_owned(),
            PipelineSet::Clipped => format!("clipped_{}", kind.name()),
        };
        let pipeline_layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("{label}_layout")),
                bind_group_layouts: &bind_group_layouts,
                immediate_size: 0,
            });
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(&label),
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
