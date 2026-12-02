//! The private rounded-clip layer protocol is shared with the Metal renderer:
//! reserved sprite ids identify drawable groups, each carrying padding-edge geometry.
//! Every colour pipeline evaluates its stack of padding edges. A disabled
//! binding keeps ordinary frames on the same pipelines without mask passes.

use gpui::{AtlasTextureId, LayerFrame, Scene};
/// Three RGBA32Float texels per padding edge: bounds, horizontal radii and
/// vertical radii. Texture transport also works on WebGL without storage buffers.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Clip {
    bounds: [f32; 4],
    horizontal: [f32; 4],
    vertical: [f32; 4],
}

impl Clip {
    pub(crate) fn new(sprite: &gpui::PolychromeSprite, child: &Scene) -> Self {
        let b = sprite.bounds;
        let r = sprite.corner_radii;
        let v = child
            .layers
            .frames
            .iter()
            .find(|frame| frame.key.0 == u32::MAX)
            .expect("rounded clip geometry")
            .background;
        Self {
            bounds: [b.origin.x.0, b.origin.y.0, b.right().0, b.bottom().0],
            horizontal: [
                r.top_left.0,
                r.top_right.0,
                r.bottom_right.0,
                r.bottom_left.0,
            ],
            vertical: [v.r, v.g, v.b, v.a],
        }
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
pub(crate) fn headless_instance() -> wgpu::Instance {
    if cfg!(target_os = "macos") {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        })
    } else {
        crate::WgpuContext::instance(None)
    }
}

pub(crate) struct Bindings {
    pub(crate) layout: wgpu::BindGroupLayout,
    pub(crate) unmasked: wgpu::BindGroup,
}

impl Bindings {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rounded_clip_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });
        let dummy = texture(device, wgpu::TextureFormat::Rgba8Unorm, 1, 1);
        let unmasked = bind(
            device,
            &layout,
            &dummy.create_view(&Default::default()),
            &[0; 4],
        );
        Self { layout, unmasked }
    }
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
    values: &[u32],
) -> wgpu::BindGroup {
    let flags = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rounded_clip_flags"),
        size: std::mem::size_of_val(values) as u64,
        usage: wgpu::BufferUsages::UNIFORM,
        mapped_at_creation: true,
    });
    flags
        .slice(..)
        .get_mapped_range_mut()
        .expect("mapped at creation")
        .copy_from_slice(bytemuck::cast_slice(values));
    flags.unmap();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("rounded_clip_bind_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &flags,
                    offset: 0,
                    size: wgpu::BufferSize::new(16),
                }),
            },
        ],
    })
}

/// The data texture, flags buffer and bind group of the rounded clips a frame's
/// scenes draw with, kept from frame to frame.
///
/// A frame with rounded clips used to make all three for every scene it drew,
/// and upload the texture, every frame: on a GL driver a texture upload
/// (`glTexSubImage2D`) into new storage allocates GPU memory each time (the CPU
/// profile of the Huawei Y7: 1.8 ms a frame in `ioctl_kgsl_sharedmem_alloc`).
/// Now each scene a frame draws (the frame's own, and the scenes of the layer
/// tiles it rasterizes, in the order `draw_scene` is called) has a slot, which
/// keeps its resources until the clips need more room, and writes only what
/// changed since the frame that last drew with the slot: the texture's rows
/// when their bytes differ from the last upload's, the flags the same.
///
/// Scenes of one frame must not share a slot: queue writes happen before the
/// frame's command buffer runs, so a second write to a texture a first pass
/// reads would show the first pass the second's clips. Across frames a slot's
/// writes are ordered after the previous frame's draws by the queue.
///
/// Texels and flags past what a frame uses are never read (a clip set's
/// `start` and `count` bound what a shader reads), so what an earlier, larger
/// frame left there is not seen.
#[derive(Default)]
pub(crate) struct ClipCache {
    slots: std::cell::RefCell<ClipSlots>,
}

/// Frames a slot's resources are kept for after the last frame that bound
/// them.
const KEEP_FRAMES: u64 = 8;
/// The smallest data texture, in texels: 21 clips.
const MIN_TEXELS: u32 = 64;
/// The smallest flags buffer, in rows (the unmasked row, and a row per clip
/// set).
const MIN_ROWS: u64 = 4;

#[derive(Default)]
struct ClipSlots {
    frame: u64,
    next: usize,
    slots: Vec<ClipSlot>,
    stats: ClipStats,
}

/// What the cache created and wrote since it was made (tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClipStats {
    pub(crate) textures_created: u32,
    pub(crate) buffers_created: u32,
    pub(crate) bind_groups_created: u32,
    pub(crate) texture_uploads: u32,
    pub(crate) flag_uploads: u32,
}

#[derive(Default)]
struct ClipSlot {
    /// The frame that last bound the slot.
    used: u64,
    texture: Option<DataTexture>,
    flags: Option<FlagsBuffer>,
    bind_group: Option<wgpu::BindGroup>,
    /// The bytes last written to the texture's first rows, and to the buffer.
    uploaded_texels: Vec<u8>,
    uploaded_flags: Vec<u8>,
}

struct DataTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    /// How many texels the texture holds.
    capacity: u32,
}

struct FlagsBuffer {
    buffer: wgpu::Buffer,
    /// How many rows of `alignment` bytes the buffer holds.
    rows: u64,
    alignment: u32,
}

impl ClipCache {
    /// Starts a frame: its first scene with clips gets the first slot. Frees
    /// the slots no frame has bound lately.
    pub(crate) fn begin_frame(&mut self) {
        let slots = self.slots.get_mut();
        slots.frame += 1;
        slots.next = 0;
        let frame = slots.frame;
        while slots
            .slots
            .last()
            .is_some_and(|slot| slot.used + KEEP_FRAMES < frame)
        {
            slots.slots.pop();
        }
    }

    #[cfg(all(test, feature = "test-support"))]
    pub(crate) fn stats(&self) -> ClipStats {
        self.slots.borrow().stats
    }

    /// The bind group of the clips of `sets` for the next scene of the frame
    /// to draw with, and the alignment of its dynamic offsets: the flags of set
    /// `i` are at offset `(i + 1) * alignment`, offset 0 being the unmasked
    /// row.
    pub(crate) fn bind(
        &self,
        bindings: &Bindings,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        sets: &[Vec<Clip>],
    ) -> (wgpu::BindGroup, u32) {
        let alignment = device.limits().min_uniform_buffer_offset_alignment.max(16);
        let mut all = Vec::new();
        let mut flags = vec![0u32; (alignment / 4) as usize];
        for clips in sets {
            let start = all.len() as u32;
            all.extend_from_slice(clips);
            let mut row = vec![0u32; (alignment / 4) as usize];
            row[0] = clips.len() as u32;
            row[1] = start;
            flags.extend(row);
        }
        let texels = (all.len() as u32 * 3).max(1);
        let flag_rows = flags.len() as u64 / u64::from(alignment / 4);

        let mut slots = self.slots.borrow_mut();
        let slots = &mut *slots;
        let index = slots.next;
        slots.next += 1;
        if slots.slots.len() <= index {
            slots.slots.resize_with(index + 1, ClipSlot::default);
        }
        let slot = &mut slots.slots[index];
        slot.used = slots.frame;
        let stats = &mut slots.stats;

        // The data texture: kept while it holds the clips, grown (by powers
        // of two, never shrunk) when it does not.
        let mut recreated = false;
        if slot
            .texture
            .as_ref()
            .is_none_or(|data| data.capacity < texels)
        {
            let capacity = texels
                .next_power_of_two()
                .max(MIN_TEXELS)
                .max(slot.texture.as_ref().map_or(0, |data| data.capacity));
            let max = device.limits().max_texture_dimension_2d;
            let width = capacity.min(max).max(1);
            let height = capacity.div_ceil(width).max(1);
            let texture = texture(device, wgpu::TextureFormat::Rgba32Float, width, height);
            slot.texture = Some(DataTexture {
                view: texture.create_view(&Default::default()),
                texture,
                width,
                capacity,
            });
            slot.uploaded_texels.clear();
            stats.textures_created += 1;
            recreated = true;
        }
        let data = slot.texture.as_ref().expect("data texture");
        let rows = texels.div_ceil(data.width).max(1);
        let mut bytes = bytemuck::cast_slice::<Clip, u8>(&all).to_vec();
        bytes.resize((data.width * rows * 16) as usize, 0);
        if bytes != slot.uploaded_texels {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &data.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(data.width * 16),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: data.width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
            slot.uploaded_texels = bytes;
            stats.texture_uploads += 1;
        }

        // The flags: one row of `alignment` bytes a set, after the unmasked row.
        if slot
            .flags
            .as_ref()
            .is_none_or(|buffer| buffer.rows < flag_rows || buffer.alignment != alignment)
        {
            let rows = flag_rows
                .next_power_of_two()
                .max(MIN_ROWS)
                .max(slot.flags.as_ref().map_or(0, |buffer| buffer.rows));
            slot.flags = Some(FlagsBuffer {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("rounded_clip_flags"),
                    size: rows * u64::from(alignment),
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                rows,
                alignment,
            });
            slot.uploaded_flags.clear();
            stats.buffers_created += 1;
            recreated = true;
        }
        let flags_buffer = slot.flags.as_ref().expect("flags buffer");
        let bytes = bytemuck::cast_slice::<u32, u8>(&flags);
        if bytes != slot.uploaded_flags.as_slice() {
            queue.write_buffer(&flags_buffer.buffer, 0, bytes);
            slot.uploaded_flags.clear();
            slot.uploaded_flags.extend_from_slice(bytes);
            stats.flag_uploads += 1;
        }

        if recreated || slot.bind_group.is_none() {
            slot.bind_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rounded_clip_bind_group"),
                layout: &bindings.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&data.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &flags_buffer.buffer,
                            offset: 0,
                            size: wgpu::BufferSize::new(16),
                        }),
                    },
                ],
            }));
            stats.bind_groups_created += 1;
        }
        (
            slot.bind_group.clone().expect("rounded clip bind group"),
            alignment,
        )
    }
}

pub(crate) fn texture(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rounded_clip_mask"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

pub(crate) fn bind_unmasked(
    pass: &mut wgpu::RenderPass<'_>,
    resources: &crate::wgpu_renderer::WgpuResources,
) {
    pass.set_bind_group(
        3,
        &resources.bind_group_layouts.fast_rounded_clip.unmasked,
        &[0],
    );
}

/// The data texture and flags every colour pipeline's clip helpers read.
const CLIP_BINDINGS: &str = r#"
@group(3) @binding(0) var fast_clip_texture: texture_2d<f32>;
@group(3) @binding(1) var<uniform> fast_clip_flags: vec4<u32>;
"#;

/// A clip's coverage at a pixel: the stack of padding edges, from the data
/// texture, three texels each.
const CLIP_SHAPE: &str = r#"
fn fast_clip_texel(index: u32) -> vec4<f32> {
    let width = textureDimensions(fast_clip_texture).x;
    return textureLoad(fast_clip_texture, vec2<i32>(i32(index % width), i32(index / width)), 0);
}
fn fast_clip_shape(position: vec2<f32>, index: u32) -> f32 {
    let bounds = fast_clip_texel(index * 3u);
    let horizontal = fast_clip_texel(index * 3u + 1u);
    let vertical = fast_clip_texel(index * 3u + 2u);
    let extent = bounds.zw - bounds.xy;
    if (extent.x <= 0.0 || extent.y <= 0.0) { return 0.0; }
    let local = position - bounds.xy;
    var distance = max(max(-local.x, -local.y), max(local.x - extent.x, local.y - extent.y));
    for (var corner = 0u; corner < 4u; corner++) {
        let radius = vec2<f32>(horizontal[corner], vertical[corner]);
        if (radius.x <= 0.0 || radius.y <= 0.0) { continue; }
        let right = corner == 1u || corner == 2u;
        let bottom = corner >= 2u;
        let inward = vec2<f32>(select(local.x, extent.x - local.x, right), select(local.y, extent.y - local.y, bottom));
        if (inward.x < radius.x && inward.y < radius.y) {
            let q = (inward - radius) / radius;
            let length_q = length(q);
            let gradient = length(q / radius) / max(length_q, 0.000001);
            distance = max(distance, (length_q - 1.0) / max(gradient, 0.000001));
        }
    }
    return clamp(0.5 - distance, 0.0, 1.0);
}
fn fast_clip_coverage(position: vec2<f32>) -> f32 {
    var coverage = 1.0;
    for (var index = 0u; index < fast_clip_flags.x; index++) {
        coverage = min(coverage, fast_clip_shape(position, index + fast_clip_flags.y));
    }
    return coverage;
}
"#;

/// [`CLIP_SHAPE`] with the same results and less per-pixel work (the lean
/// shaders, `fast::lean_shaders`; the same arithmetic, so the tests compare
/// the pixels of the two for equality):
///
/// * The exact one finds each of an edge's three texels from its index with an
///   integer division and remainder by the texture's width, which is not a
///   constant: six of them per edge per pixel, each a reciprocal and a
///   correction on a GPU without integer division. The three texels are
///   consecutive, so one division finds the first and the others follow it,
///   onto the next row when the row ends. `Clip`'s texture has a width of at
///   least 3 whenever it has an edge (`clip_sets`: the width is the texel
///   count, up to the device's texture limit, and an edge is 3 texels), so a
///   texel is at most one row on.
/// * The texture's size is asked once per pixel, not once per texel.
/// * The corner loop, whose body indexes `horizontal` and `vertical` by the
///   loop variable, is four calls with constants, in the same order (the
///   maximum is taken corner after corner either way).
const CLIP_SHAPE_LEAN: &str = r#"
fn fast_clip_texel(first: u32, width: u32, offset: u32) -> vec4<f32> {
    let row = first / width;
    let column = first - row * width + offset;
    let wraps = column >= width;
    return textureLoad(fast_clip_texture,
        vec2<i32>(i32(select(column, column - width, wraps)), i32(select(row, row + 1u, wraps))), 0);
}
fn fast_clip_corner(distance: f32, local: vec2<f32>, extent: vec2<f32>, radius: vec2<f32>,
    right: bool, bottom: bool) -> f32 {
    if (radius.x <= 0.0 || radius.y <= 0.0) { return distance; }
    let inward = vec2<f32>(select(local.x, extent.x - local.x, right), select(local.y, extent.y - local.y, bottom));
    if (inward.x < radius.x && inward.y < radius.y) {
        let q = (inward - radius) / radius;
        let length_q = length(q);
        let gradient = length(q / radius) / max(length_q, 0.000001);
        return max(distance, (length_q - 1.0) / max(gradient, 0.000001));
    }
    return distance;
}
fn fast_clip_shape(position: vec2<f32>, index: u32, width: u32) -> f32 {
    let first = index * 3u;
    let bounds = fast_clip_texel(first, width, 0u);
    let horizontal = fast_clip_texel(first, width, 1u);
    let vertical = fast_clip_texel(first, width, 2u);
    let extent = bounds.zw - bounds.xy;
    if (extent.x <= 0.0 || extent.y <= 0.0) { return 0.0; }
    let local = position - bounds.xy;
    var distance = max(max(-local.x, -local.y), max(local.x - extent.x, local.y - extent.y));
    distance = fast_clip_corner(distance, local, extent, vec2<f32>(horizontal.x, vertical.x), false, false);
    distance = fast_clip_corner(distance, local, extent, vec2<f32>(horizontal.y, vertical.y), true, false);
    distance = fast_clip_corner(distance, local, extent, vec2<f32>(horizontal.z, vertical.z), true, true);
    distance = fast_clip_corner(distance, local, extent, vec2<f32>(horizontal.w, vertical.w), false, true);
    return clamp(0.5 - distance, 0.0, 1.0);
}
fn fast_clip_coverage(position: vec2<f32>) -> f32 {
    var coverage = 1.0;
    if (fast_clip_flags.x == 0u) { return coverage; }
    let width = textureDimensions(fast_clip_texture).x;
    for (var index = 0u; index < fast_clip_flags.x; index++) {
        coverage = min(coverage, fast_clip_shape(position, index + fast_clip_flags.y, width));
    }
    return coverage;
}
"#;

/// What every colour pipeline does with the coverage.
const CLIP_COLOR: &str = r#"
fn fast_clip_color(color: vec4<f32>, position: vec2<f32>, premultiplied: bool) -> vec4<f32> {
    let coverage = fast_clip_coverage(position);
    return vec4<f32>(color.rgb * select(1.0, coverage, premultiplied), color.a * coverage);
}
"#;

pub(crate) fn group(scene: &Scene, texture: AtlasTextureId) -> Option<&LayerFrame> {
    if texture.index < 0xF100_0000 {
        return None;
    }
    let key = texture.index - 0xF000_0000;
    scene
        .layers
        .frames
        .iter()
        .find(|frame| frame.key.0 == key && frame.tile_size == 0)
}

/// Extend the unchanged upstream WGSL entry points: the CLIPPED pipeline set's
/// source (the plain set's is the source as it is, with none of this: no
/// group 3, no clip code in any fragment program).
///
/// Opaque rectangles are drawn by upstream's opaque pass, without blending,
/// which can't fade them out at a clip's edge. A scene drawn under a rounded
/// clip has no opaque pass: its globals set `pad`, and its quad pass draws
/// its opaque rectangles too, masked like every other quad
/// (`left_to_opaque_pass`, which every quad vertex shader asks).
pub(crate) fn shader(source: &str) -> String {
    shader_variant(source, false)
}

/// [`shader`], with `CLIP_SHAPE_LEAN`'s coverage helpers when `lean` (the lean
/// shaders: same pixels, less per-pixel work).
pub(crate) fn shader_variant(source: &str, lean: bool) -> String {
    let mut source = source.to_owned();
    let opaque_cull =
        "fn left_to_opaque_pass(quad: Quad) -> bool { return is_opaque_rectangle(quad); }";
    assert!(source.contains(opaque_cull), "upstream quad shader changed");
    source = source.replacen(
        opaque_cull,
        "fn left_to_opaque_pass(quad: Quad) -> bool { return is_opaque_rectangle(quad) && globals.pad == 0u; }",
        1,
    );
    for name in [
        "fs_quad",
        "fs_quad_flat",
        "fs_quad_shaped",
        "fs_shadow",
        "fs_path_tile",
        "fs_underline",
        "fs_mono_sprite",
        "fs_poly_sprite",
        "fs_poly_sprite_simple",
        "fs_surface",
        "fs_subpixel_sprite",
    ] {
        let Some(start) = source.find(&format!("fn {name}(")) else {
            continue;
        };
        let body_start = start + source[start..].find('{').expect("fragment body");
        let mut depth = 1;
        let mut body_end = body_start + 1;
        for (offset, ch) in source[body_start + 1..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                body_end = body_start + 1 + offset;
                break;
            }
        }
        let helper = if name == "fs_subpixel_sprite" {
            "fast_clip_subpixel"
        } else {
            "fast_clip_color"
        };
        let premultiplied = "globals.premultiplied_alpha != 0u";
        let mut remaining = &source[body_start + 1..body_end];
        let mut body = String::new();
        while let Some(start) = remaining.find("return ") {
            let end = start + remaining[start..].find(';').expect("fragment return");
            body.push_str(&remaining[..start]);
            let expression = &remaining[start + 7..end];
            if name == "fs_subpixel_sprite" {
                body.push_str(&format!(
                    "return {helper}({expression}, input.position.xy);"
                ));
            } else {
                body.push_str(&format!(
                    "return {helper}({expression}, input.position.xy, {premultiplied});"
                ));
            }
            remaining = &remaining[end + 1..];
        }
        body.push_str(remaining);
        source.replace_range(body_start + 1..body_end, &body);
    }
    source.push_str(CLIP_BINDINGS);
    source.push_str(if lean { CLIP_SHAPE_LEAN } else { CLIP_SHAPE });
    source.push_str(CLIP_COLOR);
    if source.contains("fn fs_subpixel_sprite(") {
        source.push_str(r#"
fn fast_clip_subpixel(color: SubpixelSpriteFragmentOutput, position: vec2<f32>) -> SubpixelSpriteFragmentOutput {
    var out = color;
    out.alpha *= fast_clip_coverage(position);
    return out;
}
"#);
    }
    source
}

#[cfg(test)]
mod tests {
    use super::shader;

    fn validate(source: &str, capabilities: naga::valid::Capabilities) {
        let module = naga::front::wgsl::parse_str(source).expect("rounded clip shader parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
            .validate(&module)
            .expect("rounded clip shader validates");
    }

    #[test]
    fn rounded_clip_storage_and_texture_shaders_validate() {
        for transport in [
            include_str!("../shaders_storage.wgsl"),
            include_str!("../shaders_webgl.wgsl"),
        ] {
            let source = format!("{}\n{transport}", include_str!("../shaders.wgsl"));
            let extended = shader(&source);
            validate(&extended, naga::valid::Capabilities::empty());
            assert_eq!(
                source.contains("var<storage"),
                extended.contains("var<storage")
            );
        }
    }

    /// The text between the braces of the body of `fn name(`.
    fn body<'a>(source: &'a str, name: &str) -> &'a str {
        let start = source
            .find(&format!("fn {name}("))
            .unwrap_or_else(|| panic!("fn {name} not found"));
        let open = start + source[start..].find('{').expect("function body");
        let mut depth = 0;
        for (offset, ch) in source[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &source[open + 1..open + offset];
                    }
                }
                _ => {}
            }
        }
        panic!("fn {name} is not closed");
    }

    fn transports() -> [String; 2] {
        [
            include_str!("../shaders_storage.wgsl"),
            include_str!("../shaders_webgl.wgsl"),
        ]
        .map(|transport| format!("{}\n{transport}", include_str!("../shaders.wgsl")))
    }

    /// The fragment shaders read what they need of a primitive from flat
    /// varyings: loading a whole record for every pixel is what made them slow
    /// on Adreno and Mali.
    #[test]
    fn fragment_shaders_load_their_primitive_only_where_they_must() {
        for source in transports() {
            assert!(!body(&source, "fs_poly_sprite").contains("load_"));
            assert!(!body(&source, "shaped_quad_color").contains("load_"));

            // Only an inset shadow loads the element it is clipped to.
            let shadow = body(&source, "fs_shadow");
            assert_eq!(shadow.matches("load_").count(), 1);
            assert!(
                shadow.find("load_shadow(").unwrap() > shadow.find("INSET_SHADOW_FLAG").unwrap()
            );

            // A gradient's constants and a pattern's parameter come from
            // `vs_quad` too: no quad loads its record per pixel.
            assert!(!body(&source, "fs_quad").contains("load_"));
            assert!(!body(&source, "quad_background_color").contains("load_"));
            let vertex = body(&source, "vs_quad");
            assert!(vertex.contains("linear_gradient_setup("));
            assert!(!body(&source, "fs_quad").contains("linear_gradient_setup("));

            // The flat and shaped quad programs and the simple image program
            // load nothing either: what they read comes from their vertex
            // shaders, which make a gradient's constants once.
            for name in [
                "fs_quad_flat",
                "fs_quad_shaped",
                "equal_border_quad_color",
                "fs_poly_sprite_simple",
            ] {
                assert!(!body(&source, name).contains("load_"), "{name}");
            }
            for name in ["fs_quad_flat", "fs_quad_shaped"] {
                assert!(!body(&source, name).contains("gradient_setup("), "{name}");
            }
            assert!(body(&source, "quad_gradient_setup").contains("linear_gradient_setup("));
            for name in ["vs_quad_flat", "vs_quad_shaped"] {
                assert!(
                    body(&source, name).contains("quad_gradient_setup("),
                    "{name}"
                );
            }
        }
    }

    /// Every inter-stage location is a vec4 slot at most, and GLES 3.0
    /// guarantees 15 of them.
    #[test]
    fn varyings_fit_the_inter_stage_locations_gles_guarantees() {
        let source = include_str!("../shaders.wgsl");
        let mut counted = 0;
        for (start, _) in source.match_indices("struct ") {
            let rest = &source[start + "struct ".len()..];
            let name = &rest[..rest.find([' ', '{']).unwrap()];
            if !name.ends_with("Varying") {
                continue;
            }
            let locations = rest[..rest.find('}').unwrap()]
                .matches("@location(")
                .count();
            assert!(locations <= 15, "{name} has {locations} locations");
            counted += 1;
        }
        assert!(counted >= 8, "only {counted} varying structs found");
    }

    /// The flags that ride in a primitive's index are bits no record index
    /// uses (`MAX_INSTANCE_BUFFER_SIZE` is 256 MB of records of at least 16
    /// bytes: under 2^24 of them), and the flags of one kind of primitive do
    /// not share a bit. `UNSHAPED_QUAD_FLAG` took the fourth bit from the top,
    /// and `PRIMITIVE_INDEX_MASK` with it.
    #[test]
    fn primitive_flags_do_not_overlap_the_index_or_each_other() {
        let source = include_str!("../shaders.wgsl");
        let constant = |name: &str| -> u32 {
            let start = source
                .find(&format!("const {name}: u32 = 0x"))
                .unwrap_or_else(|| panic!("const {name} not found"));
            let digits = &source[start..][format!("const {name}: u32 = 0x").len()..];
            u32::from_str_radix(&digits[..digits.find('u').unwrap()], 16).unwrap()
        };
        let mask = constant("PRIMITIVE_INDEX_MASK");
        assert!(u64::from(mask) + 1 >= 256 * 1024 * 1024 / 16, "{mask:#x}");
        let kinds: [&[&str]; 3] = [
            &[
                "SIMPLE_PRIMITIVE_FLAG",
                "UNSHAPED_QUAD_FLAG",
                "DASHED_BORDER_FLAG",
                "OKLAB_GRADIENT_FLAG",
            ],
            &["INSET_SHADOW_FLAG", "SHARP_SHADOW_FLAG"],
            &["SIMPLE_PRIMITIVE_FLAG", "GRAYSCALE_SPRITE_FLAG"],
        ];
        for flags in kinds {
            let mut seen = 0u32;
            for name in flags {
                let flag = constant(name);
                assert_eq!(flag.count_ones(), 1, "{name}");
                assert_eq!(flag & mask, 0, "{name} is in the index");
                assert_eq!(flag & seen, 0, "{name} shares a bit");
                seen |= flag;
            }
        }
    }

    /// The fragment entry points of the quad, shadow, path, underline, glyph
    /// and image programs the rounded-clip rewrite wraps: every one of them,
    /// the new quad and image programs included.
    const WRAPPED_ENTRY_POINTS: [&str; 6] = [
        "fs_quad",
        "fs_quad_flat",
        "fs_quad_shaped",
        "fs_shadow",
        "fs_poly_sprite",
        "fs_poly_sprite_simple",
    ];

    /// The rewrite for rounded clips only touches the quad pass's cull and the
    /// returns of the fragment entry points, whatever they delegate to: the
    /// opaque pass, which never runs inside a clip, is left as it is.
    #[test]
    fn rounded_clip_rewrite_leaves_the_opaque_pass_and_wraps_every_return() {
        for source in transports() {
            let extended = shader(&source);
            assert_eq!(extended.matches("globals.pad == 0u").count(), 1);
            assert!(
                body(&extended, "left_to_opaque_pass")
                    .contains("is_opaque_rectangle(quad) && globals.pad == 0u")
            );
            // Every vertex shader of the quad pass asks it, so a scene under
            // a clip, which has no opaque pass, draws its opaque rectangles
            // with whichever program their class has.
            for vertex in ["vs_quad", "vs_quad_flat"] {
                assert!(
                    body(&extended, vertex).contains("left_to_opaque_pass(quad)"),
                    "{vertex}"
                );
            }
            assert!(!body(&extended, "vs_opaque_quad").contains("globals.pad"));
            for name in WRAPPED_ENTRY_POINTS {
                let entry = body(&extended, name);
                assert!(entry.contains("return "), "{name}");
                assert_eq!(
                    entry.matches("return ").count(),
                    entry.matches("return fast_clip_color(").count(),
                    "a return of {name} is not wrapped"
                );
            }
            // What is not a colour entry point is left alone.
            assert!(!body(&extended, "fs_opaque_quad").contains("fast_clip"));
        }
    }

    #[test]
    fn rounded_clip_dual_source_shader_validates() {
        let source = format!(
            "enable dual_source_blending;\n{}\n{}\n{}",
            include_str!("../shaders.wgsl"),
            include_str!("../shaders_storage.wgsl"),
            include_str!("../shaders_subpixel.wgsl")
        );
        validate(
            &shader(&source),
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
    }
}
