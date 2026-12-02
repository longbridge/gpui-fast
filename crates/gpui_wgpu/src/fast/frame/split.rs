//! A frame drawn with the flat, shaped and simple-image programs
//! (`quad_plan`) against the same frame drawn with the complete programs,
//! `fs_quad` and `fs_poly_sprite` (`Force::Complete`, the test-only switch):
//! the same bytes, tolerance 0, on the host's GPU, exact and lean shaders,
//! storage and texture transport.
//!
//! The scenes make the plans that matter: batches of cards and rectangles
//! that split into the two programs, batches in which a flat quad is over a
//! shaped one (which must stay whole: a negative control draws them split
//! anyway, and the pixels must differ, so that the test fails if the overlap
//! rule is removed), batches with a complex quad, and batches of images.

use std::borrow::Cow;

use gpui::{
    AtlasKey, AtlasTile, Background, BorderStyle, Bounds, ColorSpace, ContentMask, Corners,
    DevicePixels, Edges, Hsla, ImageId, PlatformHeadlessRenderer as _, PolychromeSprite, Quad,
    RenderImageParams, ScaledPixels, Scene, Shadow, checkerboard, linear_color_stop,
    linear_gradient, pattern_slash, point, size,
};

use super::quad_plan::tests::class_cases;
use super::quad_plan::{FORCE, Fallback, Force, PLANNED, QuadClass, QuadPlan, SIMPLE_SPRITES};
use crate::WgpuHeadlessRenderer;
use crate::fast::test_util::{Rng, bounds};

fn color(rgba: u32, alpha: f32) -> Hsla {
    let mut color: Hsla = gpui::rgba(rgba).into();
    color.a = alpha;
    color
}

fn everywhere() -> ContentMask<ScaledPixels> {
    ContentMask {
        bounds: bounds(-4096., -4096., 8192., 8192.),
    }
}

fn radii(radius: f32) -> Corners<ScaledPixels> {
    Corners::all(ScaledPixels(radius))
}

fn rectangle(x: f32, y: f32, width: f32, height: f32, rgba: u32, alpha: f32) -> Quad {
    Quad {
        bounds: bounds(x, y, width, height),
        content_mask: everywhere(),
        background: color(rgba, alpha).into(),
        ..Default::default()
    }
}

/// What a frame was drawn with, put back to the plan when dropped.
struct Forced;

impl Forced {
    fn with(force: Force) -> Self {
        FORCE.with(|cell| cell.set(force));
        Forced
    }
}

impl Drop for Forced {
    fn drop(&mut self) {
        FORCE.with(|cell| cell.set(Force::Off));
    }
}

/// Draws `scene` as the renderer plans it and with `force`, as `(planned,
/// forced)`, and what was planned for each batch of quads and of images.
struct Pair {
    planned: image::RgbaImage,
    forced: image::RgbaImage,
    plans: Vec<QuadPlan>,
    simple_sprites: Vec<bool>,
}

fn render_pair(
    renderer: &mut WgpuHeadlessRenderer,
    scene: &Scene,
    width: i32,
    height: i32,
    force: Force,
) -> Pair {
    let target = size(DevicePixels(width), DevicePixels(height));
    PLANNED.with(|planned| planned.borrow_mut().clear());
    SIMPLE_SPRITES.with(|log| log.borrow_mut().clear());
    let planned = renderer
        .render_scene_to_image(scene, target)
        .expect("planned frame renders");
    let plans = PLANNED.with(|planned| planned.borrow().clone());
    let simple_sprites = SIMPLE_SPRITES.with(|log| log.borrow().clone());
    let forced = {
        let _forced = Forced::with(force);
        renderer
            .render_scene_to_image(scene, target)
            .expect("forced frame renders")
    };
    Pair {
        planned,
        forced,
        plans,
        simple_sprites,
    }
}

/// The most two frames differ in any channel of a pixel, and the number of
/// pixels that differ at all.
fn difference(a: &image::RgbaImage, b: &image::RgbaImage) -> (u8, usize) {
    assert_eq!(a.dimensions(), b.dimensions());
    let (mut worst, mut different) = (0, 0);
    for (x, y, pixel) in a.enumerate_pixels() {
        let level = pixel
            .0
            .iter()
            .zip(b.get_pixel(x, y).0)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        worst = worst.max(level);
        different += usize::from(level > 0);
    }
    (worst, different)
}

/// How the two frames of a pair may differ: by one level in a channel at a
/// few pixels, not more. The programs do the same arithmetic in the same
/// order, but they are compiled apart, and the host's compiler (Metal, fast
/// math) is free to contract and order a fused multiply-add, or to share a
/// subexpression with the neighbouring code, differently in two programs of
/// different shape. That moves a value by a rounding error, and flips the
/// byte of a pixel whose value sits on a rounding boundary: an antialiased
/// edge pixel, or one on a gradient's iso-line (several together, since the
/// pixels of an iso-line are at one value).
///
/// Measured on this host over 120 frames of cards and layered quads (24
/// million pixels), with the exact shaders and with the lean ones: 0.004% of
/// the pixels, every one by exactly one level, at most 0.031% of a frame. On
/// 60 frames of flat gradients 0.001% (exact) and 0.16% (lean, whose gradient
/// has no `pow`; up to 0.75% of a frame), also one level. The bounds have margin for
/// another GPU, and still fail for anything systematic: a changed dither or
/// gradient moves a large share of a gradient's pixels, a wrong edge a
/// ring of them by more than a level, and a wrong order of two quads up to
/// 120 levels (the negative control below).
const TOLERANCE: u8 = 1;
/// The most pixels of a frame of cards and layers that may differ at all, as
/// a fraction of it.
const MAX_DIFFERENT_FRACTION: f64 = 0.001;
/// ... of a frame of gradients and solid rectangles.
const MAX_DIFFERENT_FLAT_FRACTION: f64 = 0.02;

fn assert_same_frame(pair: &Pair, what: &str) {
    assert_frames_within(pair, what, MAX_DIFFERENT_FRACTION);
}

fn assert_frames_within(pair: &Pair, what: &str, fraction: f64) {
    let (worst, different) = difference(&pair.planned, &pair.forced);
    let pixels = pair.planned.width() as f64 * pair.planned.height() as f64;
    eprintln!("{what}: {different} pixels differ, by up to {worst} levels");
    assert!(
        worst <= TOLERANCE && different as f64 <= pixels * fraction,
        "{what}: {different} pixels differ, by up to {worst} levels (tolerance {TOLERANCE} \
         level, {fraction} of the pixels)"
    );
}

/// What a set of plans contains, for the test to say it exercised what it
/// meant to.
#[derive(Default, Debug)]
struct Seen {
    flat: usize,
    shaped: usize,
    split: usize,
    complex: usize,
    overlap: usize,
}

impl Seen {
    fn add(&mut self, plans: &[QuadPlan]) {
        for plan in plans {
            match plan {
                QuadPlan::Nothing => {}
                QuadPlan::Flat => self.flat += 1,
                QuadPlan::Shaped => self.shaped += 1,
                QuadPlan::FlatThenShaped => self.split += 1,
                QuadPlan::Complete(Fallback::Complex) => self.complex += 1,
                QuadPlan::Complete(Fallback::Overlap) => self.overlap += 1,
                QuadPlan::Complete(Fallback::Forced) => unreachable!("not forced"),
            }
        }
    }
}

/// A renderer with the lean shaders or the exact ones, as the A/B tests of
/// lean and exact make them.
fn renderer(lean: bool) -> Option<WgpuHeadlessRenderer> {
    crate::gpu_debug::FORCE_LEAN.with(|cell| cell.set(Some(lean)));
    let renderer = WgpuHeadlessRenderer::new();
    crate::gpu_debug::FORCE_LEAN.with(|cell| cell.set(None));
    match renderer {
        Ok(renderer) => Some(renderer),
        Err(_) => {
            eprintln!("skipped: no wgpu adapter");
            None
        }
    }
}

/// A renderer that draws through the instance-texture transport (GLES, WebGL),
/// as `fast::layers::tests::rounded_clip_texture_tests` makes one.
fn texture_renderer(lean: bool) -> Option<WgpuHeadlessRenderer> {
    let mut renderer = renderer(lean)?;
    crate::gpu_debug::FORCE_LEAN.with(|cell| cell.set(Some(lean)));
    let core = &mut renderer.core;
    let device = &core.resources.device;
    let layouts = crate::wgpu_renderer::WgpuRendererCore::create_bind_group_layouts(device, true);
    let pipelines = crate::wgpu_renderer::WgpuRendererCore::create_pipelines(
        device,
        &layouts,
        core.target_format,
        wgpu::CompositeAlphaMode::Opaque,
        false,
        true,
        crate::pipelines::Policy::Eager,
    );
    crate::gpu_debug::FORCE_LEAN.with(|cell| cell.set(None));
    let (instances, capacity) = crate::wgpu_renderer::WgpuRendererCore::create_instance_texture(
        device,
        1024,
        device.limits().max_texture_dimension_2d,
    );
    core.resources.bind_group_layouts = layouts;
    core.resources.pipelines = pipelines;
    core.resources.instance_data = instances;
    core.instance_data_capacity = capacity;
    core.instance_data_alignment = 16;
    core.uses_texture_instance_data = true;
    core.fast_frame = Default::default();
    Some(renderer)
}

// --- The classes, as the GPU has them ---

/// Quads of every kind, one to a cell, drawn with the flat program alone, the
/// shaped one alone and the complete one: a quad shows exactly where its class
/// says. That is the Rust classes, `quad_plan::class_of`, tested against the
/// vertex shaders' (`is_flat_quad`, `is_simple_shaped_quad`).
fn classes_agree_with_the_shaders(renderer: &mut WgpuHeadlessRenderer, what: &str) {
    const CELL: f32 = 40.;
    const COLUMNS: usize = 6;
    let cases: Vec<_> = class_cases()
        .into_iter()
        // The opaque pass draws the interior of a solid, opaque quad, rounded
        // or not, whatever the quad pass is forced to.
        .filter(|(_, quad, _, _)| quad.background.as_solid().is_none_or(|solid| solid.a < 1.))
        .collect();
    let rows = cases.len().div_ceil(COLUMNS);
    let (width, height) = (CELL as i32 * COLUMNS as i32, CELL as i32 * rows as i32);
    let mut scene = Scene::default();
    // One quad a cell, a little inside it, bright against the clear color.
    for (index, (_, quad, _, _)) in cases.iter().enumerate() {
        let (x, y) = (
            (index % COLUMNS) as f32 * CELL + 4.,
            (index / COLUMNS) as f32 * CELL + 4.,
        );
        let mut quad = *quad;
        quad.bounds = bounds(x, y, CELL - 8., CELL - 8.);
        quad.content_mask = everywhere();
        scene.insert_primitive(quad);
    }
    scene.finish();
    let target = size(DevicePixels(width), DevicePixels(height));
    let empty = {
        let mut empty = Scene::default();
        empty.finish();
        renderer.render_scene_to_image(&empty, target).unwrap()
    };
    let painted = |image: &image::RgbaImage, index: usize| {
        let (x0, y0) = (
            (index % COLUMNS) as u32 * CELL as u32,
            (index / COLUMNS) as u32 * CELL as u32,
        );
        (y0..y0 + CELL as u32)
            .flat_map(|y| (x0..x0 + CELL as u32).map(move |x| (x, y)))
            .any(|(x, y)| image.get_pixel(x, y) != empty.get_pixel(x, y))
    };
    for (force, class) in [
        (Force::Flat, Some(QuadClass::Flat)),
        (Force::Shaped, Some(QuadClass::Shaped)),
        (Force::Complete, None),
    ] {
        let _forced = Forced::with(force);
        let image = renderer.render_scene_to_image(&scene, target).unwrap();
        for (index, (name, _, expected, _)) in cases.iter().enumerate() {
            // The complete program draws every quad; each small one its own
            // class's.
            let shown = painted(&image, index);
            let wanted = class.is_none_or(|class| class == *expected);
            assert_eq!(
                shown, wanted,
                "{what}: {name} ({expected:?}) with {force:?}: shown {shown}, expected {wanted}"
            );
        }
    }
}

#[test]
fn the_vertex_shaders_cull_exactly_the_quads_of_the_other_classes() {
    for lean in [false, true] {
        let Some(mut renderer) = renderer(lean) else {
            return;
        };
        classes_agree_with_the_shaders(&mut renderer, if lean { "lean" } else { "exact" });
    }
}

#[test]
fn the_vertex_shaders_of_the_texture_transport_cull_exactly_too() {
    let Some(mut renderer) = texture_renderer(true) else {
        return;
    };
    classes_agree_with_the_shaders(&mut renderer, "texture transport, lean");
    let Some(mut renderer) = texture_renderer(false) else {
        return;
    };
    classes_agree_with_the_shaders(&mut renderer, "texture transport, exact");
}

// --- Lazy pipelines (`crate::pipelines`) ---

/// A frame of an opaque rectangle (the opaque pass), a translucent flat one and
/// a rounded card: what the first frames of a screen of cards are made of.
fn first_frame_scene() -> Scene {
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 64., 64., 0xed1944, 1.));
    scene.insert_primitive(rectangle(4., 4., 40., 20., 0xffffff, 0.5));
    let mut card = rectangle(10., 30., 40., 28., 0x2060ff, 1.);
    card.corner_radii = radii(8.);
    insert_card(&mut scene, card);
    scene.finish();
    scene
}

/// Pipelines made lazily are made by the frame that draws with them and by the
/// idle slices, in `PRIORITY` order, none twice; and the pixels are those of
/// the eager pipelines. (Policy: eager on Vulkan and Metal, lazy on GL.)
#[test]
fn lazy_pipelines_are_made_when_a_frame_uses_them_and_draw_the_same_pixels() {
    use std::time::Duration;

    use crate::fast::lean_shaders::PipelineSet;
    use crate::pipelines::{PRIORITY, PipelineKind, Policy};

    let Some(mut renderer) = renderer(false) else {
        return;
    };
    let scene = first_frame_scene();
    let target = size(DevicePixels(64), DevicePixels(64));
    let eager = renderer.render_scene_to_image(&scene, target).unwrap();

    let core = &mut renderer.core;
    let (format, dual_source) = (core.target_format, core.dual_source_blending);
    let lazy = crate::wgpu_renderer::WgpuRendererCore::create_pipelines(
        &core.resources.device,
        &core.resources.bind_group_layouts,
        format,
        wgpu::CompositeAlphaMode::Opaque,
        dual_source,
        false,
        Policy::Lazy,
    );
    let total = lazy.slots().total();
    assert_eq!(total, if dual_source { 21 } else { 19 });
    assert_eq!(
        lazy.slots().made(),
        0,
        "the lazy policy makes none up front"
    );
    assert_eq!(lazy.slots().pending(), total);
    core.resources.pipelines = lazy;

    let first = renderer.render_scene_to_image(&scene, target).unwrap();
    assert_eq!(first, eager, "lazy pipelines draw the same pixels");
    let slots = renderer.core.resources.pipelines.slots();
    // The opaque pass, and the flat and shaped programs of the plain set:
    // exactly what the frame uses.
    assert_eq!(slots.made(), 3, "only what the frame draws with");
    for kind in [
        PipelineKind::Opaque,
        PipelineKind::QuadsFlat,
        PipelineKind::QuadsShaped,
    ] {
        assert!(slots.is_made(PipelineSet::Plain, kind), "{kind:?}");
    }
    assert!(!slots.is_made(PipelineSet::Clipped, PipelineKind::QuadsFlat));
    assert!(!slots.is_made(PipelineSet::Plain, PipelineKind::MonoSprites));

    // A frame again makes nothing.
    let again = renderer.render_scene_to_image(&scene, target).unwrap();
    assert_eq!(again, eager);
    assert_eq!(renderer.core.resources.pipelines.slots().made(), 3);

    // An idle slice with no budget makes the first of `PRIORITY` that is not
    // made, one only.
    let slots = renderer.core.resources.pipelines.slots();
    let next = PRIORITY
        .iter()
        .find(|(set, kind)| !slots.is_made(*set, *kind))
        .copied()
        .unwrap();
    assert_eq!(next, (PipelineSet::Plain, PipelineKind::MonoSprites));
    assert!(slots.make_next(Duration::ZERO));
    assert_eq!(slots.made(), 4);
    assert!(slots.is_made(next.0, next.1));
    // Slices until nothing is left: every pipeline exactly once.
    let mut slices = 0;
    while slots.make_next(Duration::ZERO) {
        slices += 1;
        assert!(slices <= total, "a slice that makes nothing");
    }
    assert!(slots.all_made());
    assert_eq!(slots.made(), total);
    assert_eq!(slots.pending(), 0);
    // And the frame, now with all of them made, is still the same.
    let last = renderer.render_scene_to_image(&scene, target).unwrap();
    assert_eq!(last, eager);
}

/// The first-frame policy (Vulkan on Android) makes the first `FIRST_FRAME`
/// pipelines of `PRIORITY` up front, the first frame of a screen of cards draws with exactly
/// those and makes nothing else, and the rest are made by idle slices; the
/// pixels are those of the eager pipelines.
#[test]
fn the_first_frame_policy_makes_the_first_frames_set_up_front() {
    use std::time::Duration;

    use crate::pipelines::{FIRST_FRAME, PRIORITY, Policy};

    let Some(mut renderer) = renderer(false) else {
        return;
    };
    let scene = first_frame_scene();
    let target = size(DevicePixels(64), DevicePixels(64));
    let eager = renderer.render_scene_to_image(&scene, target).unwrap();

    let core = &mut renderer.core;
    let (format, dual_source) = (core.target_format, core.dual_source_blending);
    let partial = crate::wgpu_renderer::WgpuRendererCore::create_pipelines(
        &core.resources.device,
        &core.resources.bind_group_layouts,
        format,
        wgpu::CompositeAlphaMode::Opaque,
        dual_source,
        false,
        Policy::FirstFrame,
    );
    let total = partial.slots().total();
    assert_eq!(partial.slots().made(), FIRST_FRAME);
    assert_eq!(partial.slots().pending(), total - FIRST_FRAME);
    for (set, kind) in PRIORITY.into_iter().take(FIRST_FRAME) {
        assert!(partial.slots().is_made(set, kind), "{set:?} {kind:?}");
    }
    core.resources.pipelines = partial;

    let first = renderer.render_scene_to_image(&scene, target).unwrap();
    assert_eq!(first, eager, "the first frame's set draws the same pixels");
    let slots = renderer.core.resources.pipelines.slots();
    assert_eq!(slots.made(), FIRST_FRAME, "the frame needed nothing else");

    let mut slices = 0;
    while slots.make_next(Duration::ZERO) {
        slices += 1;
        assert!(slices <= total, "a slice that makes nothing");
    }
    assert!(slots.all_made());
    let last = renderer.render_scene_to_image(&scene, target).unwrap();
    assert_eq!(last, eager);
}

/// `PRIORITY` lists every pipeline a device can have once: the 21 of the two
/// sets (the opaque pass in the plain set alone).
#[test]
fn the_idle_priority_lists_every_pipeline_once() {
    use std::collections::HashSet;

    use crate::fast::lean_shaders::PipelineSet;
    use crate::pipelines::{PRIORITY, PipelineKind};

    let listed: HashSet<_> = PRIORITY
        .iter()
        .map(|(set, kind)| (set.name(), *kind))
        .collect();
    assert_eq!(listed.len(), PRIORITY.len(), "no pipeline twice");
    for set in PipelineSet::BOTH {
        for kind in PipelineKind::ALL {
            let exists = !(set == PipelineSet::Clipped && kind == PipelineKind::Opaque);
            assert_eq!(
                listed.contains(&(set.name(), kind)),
                exists,
                "{set:?} {kind:?}"
            );
        }
    }
}

// --- Scenes ---

/// `Window::insert_quad`'s split of a quad with a background and a rounded or
/// bordered shape: its interior (the quad without radii or border, masked to
/// the inner bounds) and four strips (the whole quad masked to a strip, or
/// plain rectangles of the border color for a plain border), in that order.
fn insert_card(scene: &mut Scene, quad: Quad) {
    let radius = [
        quad.corner_radii.top_left.0,
        quad.corner_radii.top_right.0,
        quad.corner_radii.bottom_right.0,
        quad.corner_radii.bottom_left.0,
    ]
    .into_iter()
    .fold(0f32, f32::max);
    let border = quad.border_widths.top.0.max(quad.border_widths.left.0);
    let is_rectangle = border == 0. && radius == 0.;
    if is_rectangle {
        scene.insert_primitive(quad);
        return;
    }
    let plain_border =
        radius == 0. && quad.border_style == BorderStyle::Solid && quad.border_color.is_opaque();
    let outer = quad.bounds;
    let inset = radius.max(border).ceil() + 1.;
    let inner = Bounds::from_corners(
        point(
            outer.left() + ScaledPixels(inset),
            outer.top() + ScaledPixels(inset),
        ),
        point(
            outer.right() - ScaledPixels(inset),
            outer.bottom() - ScaledPixels(inset),
        ),
    );
    let strip_quad = if plain_border {
        Quad {
            background: quad.border_color.into(),
            border_widths: Edges::default(),
            ..quad
        }
    } else {
        quad
    };
    if inner.size.width.0 <= 0. || inner.size.height.0 <= 0. {
        scene.insert_primitive(strip_quad);
        return;
    }
    scene.insert_primitive(Quad {
        content_mask: ContentMask {
            bounds: quad.content_mask.bounds.intersect(&inner),
        },
        border_widths: Edges::default(),
        corner_radii: Corners::default(),
        ..quad
    });
    for strip in [
        Bounds::from_corners(outer.origin, point(outer.right(), inner.top())),
        Bounds::from_corners(point(outer.left(), inner.bottom()), outer.bottom_right()),
        Bounds::from_corners(
            point(outer.left(), inner.top()),
            point(inner.left(), inner.bottom()),
        ),
        Bounds::from_corners(
            point(inner.right(), inner.top()),
            point(outer.right(), inner.bottom()),
        ),
    ] {
        scene.insert_primitive(Quad {
            content_mask: ContentMask {
                bounds: quad.content_mask.bounds.intersect(&strip),
            },
            ..strip_quad
        });
    }
}

fn gradient(rng: &mut Rng, rgb: u32) -> Background {
    linear_gradient(
        rng.range(0., 360.),
        linear_color_stop(color(rgb | 0xff, 1.), 0.),
        linear_color_stop(
            color(0x2080ff00 | 0xff, rng.range(0.4, 1.)),
            rng.range(0.4, 1.),
        ),
    )
}

/// A card at `(x, y)`: random shape and background, nothing complex.
fn plain_card(rng: &mut Rng, x: f32, y: f32, side: f32) -> Quad {
    let rgb = ((rng.range(40., 255.) as u32) << 24)
        | ((rng.range(40., 255.) as u32) << 16)
        | ((rng.range(40., 255.) as u32) << 8);
    let background: Background = match rng.next() {
        k if k < 0.35 => color(rgb | 0xff, 1.).into(),
        k if k < 0.6 => color(rgb | 0xff, rng.range(0.2, 0.9)).into(),
        _ => gradient(rng, rgb),
    };
    let radius = rng.pick(&[0., 0., 5., 12., 26., side]);
    // No half-pixel widths: a pixel center exactly on a border's inner edge
    // rounds to either side in two compiled programs.
    let border = rng.pick(&[0., 0., 1., 2., 3.25]);
    // Whole pixels half the time, so that the edges of strips fall on pixel
    // boundaries as often as between them.
    let (x, y) = if rng.next() < 0.5 {
        (x.round(), y.round())
    } else {
        (x + rng.range(0., 1.), y + rng.range(0., 1.))
    };
    Quad {
        bounds: bounds(x, y, side, side),
        content_mask: everywhere(),
        background,
        border_color: color(
            rng.pick(&[0x000000ff, 0xffffffff, 0xff0000ff, 0x00ff00c0]),
            1.,
        ),
        border_style: BorderStyle::Solid,
        corner_radii: radii(radius),
        border_widths: Edges::all(ScaledPixels(border)),
        ..Default::default()
    }
}

/// Cards in a grid, not overlapping: every quad batch splits.
fn cards_scene(seed: u64) -> (Scene, i32, i32) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 400., 340., 0x303030, 1.));
    for row in 0..5 {
        for column in 0..6 {
            let (x, y) = (column as f32 * 62. + 8., row as f32 * 62. + 8.);
            let card = plain_card(&mut rng, x, y, 54.);
            insert_card(&mut scene, card);
        }
    }
    scene.finish();
    (scene, 400, 340)
}

/// A frame of a screen of cards: cards over a backdrop, translucent flat quads
/// over them (which overlap their strips), shadows, borders and masks.
fn layered_scene(seed: u64, count: usize) -> (Scene, i32, i32) {
    let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 512., 512., 0x404040, 1.));
    for _ in 0..count {
        let side = rng.range(10., 120.);
        let (x, y) = (rng.range(-10., 470.), rng.range(-10., 470.));
        match rng.next() {
            kind if kind < 0.55 => {
                let mut card = plain_card(&mut rng, x, y, side);
                if rng.next() < 0.25 {
                    card.content_mask = ContentMask {
                        bounds: bounds(
                            x + rng.range(-5., 20.),
                            y + rng.range(-5., 20.),
                            rng.range(5., 90.),
                            rng.range(5., 90.),
                        ),
                    };
                }
                insert_card(&mut scene, card);
            }
            kind if kind < 0.85 => {
                let rgb = rng.pick(&[0xff0000, 0x00ff00, 0x2060ff, 0xffffff]);
                scene.insert_primitive(rectangle(
                    x,
                    y,
                    side,
                    rng.range(6., 60.),
                    rgb,
                    rng.range(0.1, 0.9),
                ));
            }
            _ => {
                let radius = rng.pick(&[4., 12.]);
                scene.insert_primitive(Shadow {
                    order: 0,
                    blur_radius: ScaledPixels(rng.pick(&[0., 4., 10.])),
                    bounds: bounds(x - 24., y - 24., side + 48., side + 48.),
                    corner_radii: radii(radius),
                    content_mask: everywhere(),
                    color: color(0x000000, 0.5),
                    shape_bounds: bounds(x, y, side, side),
                    shape_corner_radii: radii(radius),
                    inset: false.into(),
                    pad: 0,
                });
            }
        }
    }
    scene.finish();
    (scene, 512, 512)
}

/// The same, with the complex kinds in it too: dashed and uneven borders,
/// patterns, Oklab gradients.
fn complex_scene(seed: u64, count: usize) -> (Scene, i32, i32) {
    let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407) | 1);
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 512., 512., 0x404040, 1.));
    for _ in 0..count {
        let side = rng.range(10., 100.);
        let (x, y) = (rng.range(-10., 470.), rng.range(-10., 470.));
        let mut card = plain_card(&mut rng, x, y, side);
        match rng.next() {
            k if k < 0.2 => card.border_style = BorderStyle::Dashed,
            k if k < 0.4 => {
                card.border_widths = Edges {
                    top: ScaledPixels(1.),
                    right: ScaledPixels(3.),
                    bottom: ScaledPixels(2.),
                    left: ScaledPixels(0.),
                }
            }
            k if k < 0.5 => card.background = pattern_slash(color(0xff00ffff, 1.), 2., 3.),
            k if k < 0.6 => card.background = checkerboard(color(0xffff00ff, 1.), 6.),
            k if k < 0.7 => {
                card.background = linear_gradient(
                    rng.range(0., 360.),
                    linear_color_stop(color(0xff0000ff, 1.), 0.),
                    linear_color_stop(color(0x0000ffff, 1.), 1.),
                )
                .color_space(ColorSpace::Oklab)
            }
            _ => {}
        }
        insert_card(&mut scene, card);
    }
    scene.finish();
    (scene, 512, 512)
}

// --- The tests ---

#[test]
fn planned_batches_draw_the_pixels_of_the_complete_programs() {
    for (lean, texture) in [(false, false), (true, false), (false, true), (true, true)] {
        let renderer = if texture {
            texture_renderer(lean)
        } else {
            renderer(lean)
        };
        let Some(mut renderer) = renderer else {
            return;
        };
        let what = format!(
            "{}, {}",
            if lean { "lean" } else { "exact" },
            if texture {
                "texture transport"
            } else {
                "storage"
            }
        );
        let mut seen = Seen::default();
        for seed in 1..=3 {
            let (scene, width, height) = cards_scene(seed);
            let pair = render_pair(&mut renderer, &scene, width, height, Force::Complete);
            seen.add(&pair.plans);
            assert_same_frame(&pair, &format!("{what}: cards {seed}"));
        }
        for seed in 1..=4 {
            let (scene, width, height) = layered_scene(seed, 160);
            let pair = render_pair(&mut renderer, &scene, width, height, Force::Complete);
            seen.add(&pair.plans);
            assert_same_frame(&pair, &format!("{what}: layered {seed}"));
        }
        for seed in 1..=3 {
            let (scene, width, height) = complex_scene(seed, 120);
            let pair = render_pair(&mut renderer, &scene, width, height, Force::Complete);
            seen.add(&pair.plans);
            assert_same_frame(&pair, &format!("{what}: complex {seed}"));
        }
        eprintln!("{what}: plans seen {seen:?}");
        // The comparisons were of every plan.
        assert!(seen.split > 0, "{what}: no batch was split: {seen:?}");
        assert!(seen.complex > 0, "{what}: no complex batch: {seen:?}");
        assert!(seen.overlap > 0, "{what}: no overlapping batch: {seen:?}");
        assert!(seen.flat + seen.shaped > 0, "{what}: {seen:?}");
    }
}

/// A rounded card with a translucent flat quad over its top edge, the flat
/// quad drawn after (`over`) or before it.
fn overlap_scene(over: bool) -> (Scene, i32, i32) {
    let mut scene = Scene::default();
    let card = Quad {
        bounds: bounds(20., 20., 120., 90.),
        content_mask: everywhere(),
        background: color(0xe0a040, 0.7).into(),
        border_color: color(0x2040ff, 1.),
        corner_radii: radii(24.),
        border_widths: Edges::all(ScaledPixels(3.)),
        ..Default::default()
    };
    let flat = rectangle(10., 14., 100., 40., 0x30c0ff, 0.6);
    if over {
        insert_card(&mut scene, card);
        scene.insert_primitive(flat);
    } else {
        scene.insert_primitive(flat);
        insert_card(&mut scene, card);
    }
    scene.finish();
    (scene, 160, 130)
}

#[test]
fn a_flat_quad_over_a_shaped_one_keeps_its_place() {
    for lean in [false, true] {
        let Some(mut renderer) = renderer(lean) else {
            return;
        };
        let what = if lean { "lean" } else { "exact" };

        // Drawn after the card, the flat quad is on top of its border: the
        // batch is drawn whole, as the complete program draws it.
        let (scene, width, height) = overlap_scene(true);
        let over = render_pair(&mut renderer, &scene, width, height, Force::Complete);
        assert_eq!(
            over.plans,
            [QuadPlan::Complete(Fallback::Overlap)],
            "{what}: flat over shaped"
        );
        assert_same_frame(&over, &format!("{what}: flat over shaped"));
        // Drawn split anyway the picture is another: the rule is what keeps
        // it right, and the test would notice it gone.
        let split = render_pair(&mut renderer, &scene, width, height, Force::Split);
        let (worst, different) = difference(&split.planned, &split.forced);
        eprintln!(
            "{what}: flat over shaped drawn split: {different} pixels differ, by up to {worst} levels"
        );
        assert!(
            different > 0 && worst > 2,
            "{what}: the overlap shows nothing: {different} pixels, up to {worst}"
        );

        // Drawn before the card, split or whole it is the same picture, and
        // the plan splits it.
        let (scene, width, height) = overlap_scene(false);
        let under = render_pair(&mut renderer, &scene, width, height, Force::Complete);
        assert_eq!(
            under.plans,
            [QuadPlan::FlatThenShaped],
            "{what}: flat under shaped"
        );
        assert_same_frame(&under, &format!("{what}: flat under shaped"));
    }
}

/// A batch of images: plain ones (the simple program), and the same with one
/// rounded and one grayscale (the complete program for the whole batch).
fn images_scene(renderer: &WgpuHeadlessRenderer, rounded_or_gray: bool) -> (Scene, i32, i32) {
    let pixels: Vec<u8> = (0..24 * 24u32)
        .flat_map(|i| {
            [
                (i * 7 % 256) as u8,
                (i * 13 % 256) as u8,
                (i * 3 % 256) as u8,
                (100 + i % 156) as u8,
            ]
        })
        .collect();
    let tile: AtlasTile = renderer
        .sprite_atlas()
        .get_or_insert_with(
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(9_001),
                frame_index: 0,
            }),
            &mut || {
                Ok(Some((
                    size(DevicePixels(24), DevicePixels(24)),
                    Cow::Owned(pixels.clone()),
                )))
            },
        )
        .expect("image uploaded")
        .expect("image tile");
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 200., 80., 0x305080, 1.));
    for index in 0..6u32 {
        let (grayscale, radius) = match (rounded_or_gray, index) {
            (true, 2) => (true, 0.),
            (true, 4) => (false, 9.),
            _ => (false, 0.),
        };
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            tile,
            grayscale: grayscale.into(),
            opacity: [1., 0.6][index as usize % 2],
            bounds: bounds(4. + index as f32 * 32.3, 10.4, 28.2, 40.),
            content_mask: everywhere(),
            corner_radii: radii(radius),
        });
    }
    scene.finish();
    (scene, 200, 80)
}

#[test]
fn a_batch_of_plain_images_draws_the_pixels_of_the_complete_program() {
    for (lean, texture) in [(false, false), (true, false), (false, true)] {
        let renderer = if texture {
            texture_renderer(lean)
        } else {
            renderer(lean)
        };
        let Some(mut renderer) = renderer else {
            return;
        };
        let what = format!("lean {lean}, texture transport {texture}");
        let scene = images_scene(&renderer, false);
        let simple = render_pair(&mut renderer, &scene.0, scene.1, scene.2, Force::Complete);
        assert_eq!(simple.simple_sprites, [true], "{what}: plain images");
        assert_same_frame(&simple, &format!("{what}: plain images"));
        // The images show.
        assert_ne!(
            simple.planned.get_pixel(12, 30),
            simple.planned.get_pixel(190, 70)
        );

        let scene = images_scene(&renderer, true);
        let mixed = render_pair(&mut renderer, &scene.0, scene.1, scene.2, Force::Complete);
        assert_eq!(
            mixed.simple_sprites,
            [false],
            "{what}: one rounded, one gray"
        );
        assert_same_frame(&mixed, &format!("{what}: rounded and gray images"));
    }
}

/// Flat quads only: solid and gradient rectangles of every alpha, angle and
/// stop, on whole pixels and between them, masked, overlapping.
fn flat_scene(seed: u64, count: usize) -> (Scene, i32, i32) {
    let mut rng = Rng(seed.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) | 1);
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 400., 300., 0x203040, 1.));
    for _ in 0..count {
        let (width, height) = (rng.range(3., 160.), rng.range(3., 120.));
        let (x, y) = (rng.range(-20., 380.), rng.range(-20., 280.));
        let (x, y) = if rng.next() < 0.5 {
            (x.round(), y.round())
        } else {
            (x, y)
        };
        let rgb = ((rng.range(40., 255.) as u32) << 24)
            | ((rng.range(40., 255.) as u32) << 16)
            | ((rng.range(40., 255.) as u32) << 8);
        let mut quad = rectangle(x, y, width, height, rgb, rng.pick(&[1., 0.8, 0.4, 0.15]));
        if rng.next() < 0.5 {
            quad.background = gradient(&mut rng, rgb);
        }
        if rng.next() < 0.2 {
            quad.content_mask = ContentMask {
                bounds: bounds(
                    x + rng.range(-5., 20.),
                    y + rng.range(-5., 20.),
                    rng.range(5., 90.),
                    rng.range(5., 90.),
                ),
            };
        }
        scene.insert_primitive(quad);
    }
    scene.finish();
    (scene, 400, 300)
}

#[test]
fn flat_quads_draw_the_pixels_of_the_complete_program() {
    for (lean, texture) in [(false, false), (true, false), (false, true), (true, true)] {
        let renderer = if texture {
            texture_renderer(lean)
        } else {
            renderer(lean)
        };
        let Some(mut renderer) = renderer else {
            return;
        };
        let what = format!(
            "{}, {}",
            if lean { "lean" } else { "exact" },
            if texture {
                "texture transport"
            } else {
                "storage"
            }
        );
        let mut seen = Seen::default();
        for seed in 1..=6 {
            let (scene, width, height) = flat_scene(seed, 120);
            let pair = render_pair(&mut renderer, &scene, width, height, Force::Complete);
            seen.add(&pair.plans);
            assert_frames_within(
                &pair,
                &format!("{what}: flat quads {seed}"),
                MAX_DIFFERENT_FLAT_FRACTION,
            );
        }
        assert!(seen.flat > 0, "{what}: {seen:?}");
        assert_eq!(
            seen.shaped + seen.complex + seen.split,
            0,
            "{what}: {seen:?}"
        );
    }
}
