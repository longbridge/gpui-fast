//! Rounded and bordered quads with a solid, opaque background: the opaque pass
//! draws the interior of each (`opaque_interior` in `shaders.wgsl`) and the
//! quad pass draws the whole quad over it at the same depth, which only the
//! border and corners get through. Drawn so, a scene must come out as it does
//! when the quads are not opaque (an alpha a thousandth short of 1), which
//! leaves the opaque pass nothing to draw and the quad pass the whole quad.
//!
//! A hole in the interior would show what is under the card, an interior that
//! overreaches would hide a border, a corner or an antialiased edge.
//!
//! The gradient and pattern tests at the end draw the same scenes with the
//! shader as it is and as it was before `fs_quad` stopped loading the quad's
//! record (`PER_PIXEL_QUAD_SHADER`), and compare the pixels.

use std::borrow::Cow;

use gpui::{
    AtlasKey, AtlasTile, Background, BorderStyle, Bounds, ColorSpace, ContentMask, Corners,
    DevicePixels, Edges, FontId, GlyphId, Hsla, ImageId, MonochromeSprite,
    PlatformHeadlessRenderer as _, PolychromeSprite, Quad, RenderGlyphParams, RenderImageParams,
    ScaledPixels, Scene, Shadow, SubpixelSprite, TransformationMatrix, checkerboard,
    linear_color_stop, linear_gradient, pattern_slash, point, px, size,
};

use crate::WgpuHeadlessRenderer;
use crate::fast::test_util::{Rng, bounds, linear_to_srgb, srgb_to_linear};

const WIDTH: i32 = 256;
const HEIGHT: i32 = 200;

fn color(rgba: u32) -> Hsla {
    gpui::rgba(rgba).into()
}

fn mask(x: f32, y: f32, width: f32, height: f32) -> ContentMask<ScaledPixels> {
    ContentMask {
        bounds: bounds(x, y, width, height),
    }
}

fn everywhere() -> ContentMask<ScaledPixels> {
    mask(0., 0., 4096., 4096.)
}

fn radii(
    top_left: f32,
    top_right: f32,
    bottom_right: f32,
    bottom_left: f32,
) -> Corners<ScaledPixels> {
    Corners {
        top_left: ScaledPixels(top_left),
        top_right: ScaledPixels(top_right),
        bottom_right: ScaledPixels(bottom_right),
        bottom_left: ScaledPixels(bottom_left),
    }
}

fn widths(top: f32, right: f32, bottom: f32, left: f32) -> Edges<ScaledPixels> {
    Edges {
        top: ScaledPixels(top),
        right: ScaledPixels(right),
        bottom: ScaledPixels(bottom),
        left: ScaledPixels(left),
    }
}

fn rectangle(x: f32, y: f32, width: f32, height: f32, rgba: u32) -> Quad {
    Quad {
        bounds: bounds(x, y, width, height),
        content_mask: everywhere(),
        background: color(rgba).into(),
        ..Default::default()
    }
}

struct Card {
    bounds: Bounds<ScaledPixels>,
    background: u32,
    radii: Corners<ScaledPixels>,
    widths: Edges<ScaledPixels>,
    border: u32,
    style: BorderStyle,
    mask: ContentMask<ScaledPixels>,
}

fn card(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    background: u32,
    r: Corners<ScaledPixels>,
) -> Card {
    Card {
        bounds: bounds(x, y, width, height),
        background,
        radii: r,
        widths: Edges::default(),
        border: 0x0000ffff,
        style: BorderStyle::Solid,
        mask: everywhere(),
    }
}

impl Card {
    fn border(mut self, widths: Edges<ScaledPixels>, rgba: u32, style: BorderStyle) -> Self {
        self.widths = widths;
        self.border = rgba;
        self.style = style;
        self
    }

    fn masked(mut self, mask: ContentMask<ScaledPixels>) -> Self {
        self.mask = mask;
        self
    }

    /// The card as a quad, its background `alpha` opaque or a thousandth short.
    fn quad(&self, alpha: f32) -> Quad {
        let mut background = color(self.background);
        background.a = alpha;
        Quad {
            bounds: self.bounds,
            content_mask: self.mask,
            background: background.into(),
            border_color: color(self.border),
            border_style: self.style,
            corner_radii: self.radii,
            border_widths: self.widths,
            ..Default::default()
        }
    }
}

/// A frame of cards over stripes and shadows, under translucent quads and a
/// sprite, as a frame of a screen of cards is. `alpha` is the cards' background alpha.
fn scene(renderer: &WgpuHeadlessRenderer, alpha: f32) -> Scene {
    let mut scene = Scene::default();

    // What the cards cover.
    scene.insert_primitive(rectangle(0., 0., WIDTH as f32, HEIGHT as f32, 0x303030ff));
    for (index, rgba) in [0xff0000ff, 0x00ff00ff, 0xffff00ff, 0x00ffffff, 0xff00ffff]
        .into_iter()
        .enumerate()
    {
        scene.insert_primitive(rectangle(index as f32 * 52. + 3., 4., 24., 192., rgba));
    }
    // Shadows under the cards: blurred, and sharp.
    for (x, y, width, height, sigma, r) in [
        (20., 24., 100., 60., 6., 16.),
        (134., 26., 90., 60., 0., 12.),
        (20., 108., 120., 30., 4., 15.),
    ] {
        scene.insert_primitive(Shadow {
            order: 0,
            blur_radius: ScaledPixels(sigma),
            bounds: bounds(x - 20., y - 20., width + 40., height + 40.),
            corner_radii: radii(r, r, r, r),
            content_mask: everywhere(),
            color: color(0x000000a0),
            shape_bounds: bounds(x, y, width, height),
            shape_corner_radii: radii(r, r, r, r),
            inset: false.into(),
            pad: 0,
        });
    }

    let cards = [
        // Rounded, on whole pixels and not.
        card(20., 20., 100., 60., 0xe0e0e0ff, radii(16., 16., 16., 16.)),
        card(
            134.3,
            20.4,
            90.5,
            60.2,
            0xfafafaff,
            radii(12., 12., 12., 12.),
        )
        .border(widths(2., 2., 2., 2.), 0x2040ffff, BorderStyle::Solid),
        // A pill, a circle and a circle with a border.
        card(20., 100., 120., 30., 0xffc000ff, radii(15., 15., 15., 15.)),
        card(160., 100., 40., 40., 0xc000ffff, radii(20., 20., 20., 20.)).border(
            widths(3., 3., 3., 3.),
            0x00a000ff,
            BorderStyle::Solid,
        ),
        // A dashed border on a rounded card at a fraction of a pixel.
        card(20.5, 146.5, 80., 40., 0xffffffff, radii(10., 10., 10., 10.)).border(
            widths(2., 2., 2., 2.),
            0xff0000ff,
            BorderStyle::Dashed,
        ),
        // Square corners with a border of a width a side, and some corners rounded.
        card(110., 146., 60., 40., 0xd0f0d0ff, radii(0., 14., 0., 8.)).border(
            widths(1., 3., 2., 4.),
            0x000000ff,
            BorderStyle::Solid,
        ),
        // A radius larger than half the card, which the shader does not clamp.
        card(180., 150., 60., 30., 0xf0d0d0ff, radii(50., 50., 50., 50.)),
        // A card without border or radius on one side only, and a tiny one.
        card(214., 8., 30., 10., 0x40c0c0ff, radii(0., 0., 5., 5.)),
        card(200., 60., 3., 3., 0x000000ff, radii(1.5, 1.5, 1.5, 1.5)),
        // Cut by a content mask that falls between pixels.
        card(130., 100., 22., 40., 0x808080ff, radii(8., 8., 8., 8.))
            .masked(mask(135.4, 104.3, 10.2, 30.1)),
    ];
    for card in &cards {
        scene.insert_primitive(card.quad(alpha));
    }

    // An inset shadow, a translucent rounded quad, and a gradient with a
    // border, over the cards.
    scene.insert_primitive(Shadow {
        order: 0,
        blur_radius: ScaledPixels(3.),
        bounds: bounds(20., 100., 120., 30.),
        corner_radii: radii(15., 15., 15., 15.),
        content_mask: everywhere(),
        color: color(0x00000080),
        shape_bounds: bounds(24., 104., 112., 22.),
        shape_corner_radii: radii(11., 11., 11., 11.),
        inset: true.into(),
        pad: 0,
    });
    scene.insert_primitive(Quad {
        bounds: bounds(90., 40., 70., 50.),
        content_mask: everywhere(),
        background: color(0x00ff0080).into(),
        corner_radii: radii(10., 10., 10., 10.),
        ..Default::default()
    });
    scene.insert_primitive(Quad {
        bounds: bounds(64., 120., 80., 50.),
        content_mask: everywhere(),
        background: linear_gradient(
            60.,
            linear_color_stop(color(0xff8000ff), 0.),
            linear_color_stop(color(0x0080ffff), 1.),
        ),
        border_color: color(0x000000ff),
        corner_radii: radii(14., 14., 14., 14.),
        border_widths: widths(2., 2., 2., 2.),
        ..Default::default()
    });

    // A rounded, grayscale image over a card, and a plain one.
    let atlas = renderer.sprite_atlas();
    let pixels: Vec<u8> = (0..24 * 24u32)
        .flat_map(|i| {
            [
                (i * 7 % 256) as u8,
                (i * 13 % 256) as u8,
                (i * 3 % 256) as u8,
                255,
            ]
        })
        .collect();
    let tile = atlas
        .get_or_insert_with(
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(7_777),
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
    for (x, grayscale, r) in [(26., true, 8.), (66., false, 12.)] {
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            tile,
            grayscale: grayscale.into(),
            opacity: 0.9,
            bounds: bounds(x, 104., 24., 24.),
            content_mask: everywhere(),
            corner_radii: radii(r, r, r, r),
        });
    }

    scene.finish();
    scene
}

/// A frame of `count` random primitives, as plain data from `seed`: cards of
/// every shape (radii up to and over half the size, borders of each width and
/// both styles, masks between pixels) among translucent and gradient quads,
/// shadows and sprites. `alpha` is the solid cards' background alpha.
fn random_scene(renderer: &WgpuHeadlessRenderer, seed: u64, count: usize, alpha: f32) -> Scene {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 512., 512., 0x404040ff));
    let tile = renderer
        .sprite_atlas()
        .get_or_insert_with(
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(7_778),
                frame_index: 0,
            }),
            &mut || {
                let pixels: Vec<u8> = (0..24 * 24u32)
                    .flat_map(|i| {
                        [
                            (i * 7 % 256) as u8,
                            (i * 13 % 256) as u8,
                            (i * 3 % 256) as u8,
                            255,
                        ]
                    })
                    .collect();
                Ok(Some((
                    size(DevicePixels(24), DevicePixels(24)),
                    Cow::Owned(pixels),
                )))
            },
        )
        .expect("image uploaded")
        .expect("image tile");

    for _ in 0..count {
        let (x, y) = (rng.coordinate(0., 480.), rng.coordinate(0., 480.));
        let (width, height) = (rng.coordinate(2., 120.), rng.coordinate(2., 120.));
        let largest_radius = rng.pick(&[0., 4., 12., 30., 80.]);
        let mut r = [0f32; 4];
        for radius in &mut r {
            *radius = if rng.next() < 0.7 {
                rng.range(0., largest_radius)
            } else {
                0.
            };
        }
        let corner_radii = radii(r[0], r[1], r[2], r[3]);
        let mut w = [0f32; 4];
        for width in &mut w {
            *width = rng.pick(&[0., 0., 1., 2., 3.5]);
        }
        let border_widths = if rng.next() < 0.5 {
            widths(w[0], w[1], w[2], w[3])
        } else {
            Edges::default()
        };
        let rgb = ((rng.range(40., 255.) as u32) << 24)
            | ((rng.range(40., 255.) as u32) << 16)
            | ((rng.range(40., 255.) as u32) << 8);
        let content_mask = if rng.next() < 0.2 {
            mask(
                x + rng.range(-5., 20.),
                y + rng.range(-5., 20.),
                rng.range(5., 90.),
                rng.range(5., 90.),
            )
        } else {
            everywhere()
        };
        let mut solid = color(rgb | 0xff);
        solid.a = alpha;
        let mut quad = Quad {
            bounds: bounds(x, y, width, height),
            content_mask,
            background: solid.into(),
            border_color: color(rng.pick(&[0x000000ff, 0xffffffff, 0xff0000c0, 0x00ff0040])),
            border_style: if rng.next() < 0.3 {
                BorderStyle::Dashed
            } else {
                BorderStyle::Solid
            },
            corner_radii,
            border_widths,
            ..Default::default()
        };
        match rng.next() {
            kind if kind < 0.15 => {
                let mut translucent = color(rgb | 0xff);
                translucent.a = rng.range(0.2, 0.95);
                quad.background = translucent.into();
            }
            kind if kind < 0.3 => {
                let space = if rng.next() < 0.5 {
                    ColorSpace::Oklab
                } else {
                    ColorSpace::Srgb
                };
                quad.background = linear_gradient(
                    rng.range(0., 360.),
                    linear_color_stop(color(rgb | 0xff), 0.),
                    linear_color_stop(color(0x2080ffff), rng.range(0.3, 1.)),
                )
                .color_space(space);
            }
            kind if kind < 0.35 => {
                quad.background = pattern_slash(color(rgb | 0xff), rng.range(1., 6.), 3.);
            }
            kind if kind < 0.4 => {
                quad.background = checkerboard(color(rgb | 0xff), rng.range(2., 12.));
            }
            _ => {}
        }
        if rng.next() < 0.2 {
            scene.insert_primitive(Shadow {
                order: 0,
                blur_radius: ScaledPixels(rng.pick(&[0., 3., 8.])),
                bounds: bounds(x - 30., y - 30., width + 60., height + 60.),
                corner_radii,
                content_mask: everywhere(),
                color: color(0x000000a0),
                shape_bounds: bounds(x, y, width, height),
                shape_corner_radii: corner_radii,
                inset: (rng.next() < 0.3).into(),
                pad: 0,
            });
        }
        scene.insert_primitive(quad);
        if rng.next() < 0.1 {
            let radius = rng.pick(&[0., 6., 20.]);
            scene.insert_primitive(PolychromeSprite {
                order: 0,
                pad: 0,
                tile,
                grayscale: (rng.next() < 0.5).into(),
                opacity: rng.pick(&[1., 0.7]),
                bounds: bounds(x + 3., y + 3., rng.range(8., 50.), rng.range(8., 50.)),
                content_mask: everywhere(),
                corner_radii: radii(radius, radius, radius, radius),
            });
        }
    }
    scene.finish();
    scene
}

/// The frame `build` makes, of `width` by `height` pixels.
fn render(
    renderer: &mut WgpuHeadlessRenderer,
    build: impl FnOnce(&WgpuHeadlessRenderer) -> Scene,
    width: i32,
    height: i32,
) -> image::RgbaImage {
    let scene = build(renderer);
    renderer
        .render_scene_to_image(&scene, size(DevicePixels(width), DevicePixels(height)))
        .expect("scene renders")
}

/// Asserts that `opaque`, drawn with the cards' interiors in the opaque pass,
/// is `translucent`, drawn by the quad pass alone, to what the thousandth of
/// transparency lets through.
fn assert_same_frame(opaque: &image::RgbaImage, translucent: &image::RgbaImage, what: &str) {
    assert_eq!(opaque.dimensions(), translucent.dimensions());
    let mut worst = 0;
    let mut wrong = Vec::new();
    for (x, y, pixel) in opaque.enumerate_pixels() {
        let other = translucent.get_pixel(x, y);
        let difference = pixel
            .0
            .iter()
            .zip(other.0)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        worst = worst.max(difference);
        if difference > 2 {
            wrong.push((x, y, pixel.0, other.0));
        }
    }
    assert!(
        wrong.is_empty(),
        "{what}: {} pixels differ by more than 2 levels (worst {worst}), the first: {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(8)]
    );
}

#[test]
fn opaque_interiors_draw_as_whole_quads_do() {
    let Ok(mut renderer) = WgpuHeadlessRenderer::new() else {
        eprintln!("skipped: no wgpu adapter");
        return;
    };
    let opaque = render(&mut renderer, |r| scene(r, 1.), WIDTH, HEIGHT);
    let translucent = render(&mut renderer, |r| scene(r, 0.999), WIDTH, HEIGHT);
    assert_same_frame(&opaque, &translucent, "the cards");
    // The frame has to show the cards, or the comparison proves nothing.
    assert_ne!(opaque.get_pixel(60, 50).0, opaque.get_pixel(5, 190).0);
}

#[test]
fn opaque_interiors_of_random_cards_draw_as_whole_quads_do() {
    let Ok(mut renderer) = WgpuHeadlessRenderer::new() else {
        eprintln!("skipped: no wgpu adapter");
        return;
    };
    for seed in 1..=4 {
        let opaque = render(&mut renderer, |r| random_scene(r, seed, 260, 1.), 512, 512);
        let translucent = render(
            &mut renderer,
            |r| random_scene(r, seed, 260, 0.999),
            512,
            512,
        );
        assert_same_frame(&opaque, &translucent, &format!("random frame {seed}"));
    }
}

/// The quad shader as it was before a gradient's constants and a pattern's
/// parameter moved to `vs_quad`: `fs_quad` loads the quad's record for every
/// pixel and works everything out from it, as `background_color` did. The
/// per-vertex values `vs_quad` now makes are simply not read.
const PER_PIXEL_QUAD_SHADER: &str = r#"
fn reference_background_color(prepared: PreparedBackground, background: Background, bounds: Bounds,
    position: vec2<f32>) -> vec4<f32> {
    var color = prepared.color0;
    if (prepared.tag == 0u) {
        return color;
    }

    switch (prepared.tag) {
        case 1u: {
            // -90 degrees to match the CSS gradient angle.
            let radians = (background.gradient_angle_or_pattern_height % 360.0 - 90.0)
                * M_PI_F / 180.0;
            var direction = vec2<f32>(cos(radians), sin(radians));

            // Expand the short side to be the same as the long side
            if (bounds.size.x > bounds.size.y) {
                direction.y *= bounds.size.y / bounds.size.x;
            } else {
                direction.x *= bounds.size.x / bounds.size.y;
            }

            let extent = select(bounds.size.y, bounds.size.x, abs(direction.x) > abs(direction.y));
            let direction_length = length(direction);
            let span = background.color_stop1.percentage - background.color_stop0.percentage;
            let offset = 0.5 - background.color_stop0.percentage;

            // t = dot(position - center, gradient.xy) + gradient.z
            var gradient = vec3<f32>(0.0);
            if (direction_length != 0.0 && extent != 0.0) {
                if (span == 0.0) {
                    const STEP: f32 = 1e30;
                    gradient = vec3<f32>(direction / (direction_length * extent) * STEP, offset * STEP);
                } else {
                    gradient = vec3<f32>(direction / (direction_length * extent * span), offset / span);
                }
            }
            let center = bounds.origin + bounds.size * 0.5;
            let t = saturate(dot(position - center, gradient.xy) + gradient.z);
            color = mix(prepared.color0, prepared.color1, t);
            if (background.color_space == 1u) {
                color = oklab_to_linear_srgb(color);
            } else {
                color = srgba_to_linear(color);
            }

            // Dither to reduce banding in gradients (especially dark/alpha).
            let dither = dither_offset(position);
            color = vec4<f32>(color.rgb + dither * 1.0 / 255.0, color.a + dither * 1.5 / 255.0);
        }
        case 2u: {
            // pattern slash
            let pattern_height_encoded = background.gradient_angle_or_pattern_height;
            let pattern_width = (pattern_height_encoded / 65535.0) / 255.0;
            let pattern_interval = (pattern_height_encoded % 65535.0) / 255.0;
            let pattern_height = pattern_width + pattern_interval;
            let stripe_angle = M_PI_F / 4.0;
            let stripe_direction = vec2<f32>(cos(stripe_angle), sin(stripe_angle));
            let pattern_period = pattern_height * sin(stripe_angle);
            let threshold = pattern_period * (pattern_width / pattern_height) / 2.0;
            let pattern = dot(position - bounds.origin, stripe_direction) % pattern_period;
            let distance = min(pattern, pattern_period - pattern) - threshold;
            color.a *= saturate(0.5 - distance);
        }
        case 3u: {
            // checkerboard
            let cell_size = background.gradient_angle_or_pattern_height;
            let relative_position = position - bounds.origin;
            let x_index = floor(relative_position.x / cell_size);
            let y_index = floor(relative_position.y / cell_size);
            color.a *= saturate((x_index + y_index) % 2.0);
        }
        default: {}
    }

    return color;
}

@fragment
fn fs_quad(input: QuadVarying) -> @location(0) vec4<f32> {
    if ((input.quad_id & SIMPLE_PRIMITIVE_FLAG) != 0u) {
        return blend_color(input.background_color0, 1.0);
    }

    let bounds = Bounds(input.shape_bounds.xy, input.shape_bounds.zw);
    var background = input.background_color0;
    if (input.background_tag != 0u) {
        let quad = load_quad(input.quad_id & PRIMITIVE_INDEX_MASK);
        let prepared = PreparedBackground(input.background_color0, input.background_color1,
            input.background_tag);
        background = reference_background_color(prepared, quad.background, bounds, input.position.xy);
    }
    return shaped_quad_color(
        input.position.xy,
        bounds,
        Corners(input.shape_radii.x, input.shape_radii.y, input.shape_radii.z, input.shape_radii.w),
        Edges(input.shape_widths.x, input.shape_widths.y, input.shape_widths.z, input.shape_widths.w),
        (input.quad_id & DASHED_BORDER_FLAG) != 0u,
        input.border_color,
        background);
}
"#;

/// `source` with `fs_quad` replaced by `PER_PIXEL_QUAD_SHADER`'s.
fn per_pixel_quad_shader(source: &str) -> String {
    assert!(source.contains("fn fs_quad("), "fs_quad not found");
    // The shader's own `fs_quad` stays as an entry point nothing draws with.
    let source = source.replacen("fn fs_quad(", "fn fs_quad_from_vertex(", 1);
    format!("{source}\n{PER_PIXEL_QUAD_SHADER}")
}

/// The frame `build` makes, drawn by renderers made with `rewrite` of the
/// shader source and without, as `(rewritten, as it is)`.
fn render_both(
    rewrite: fn(&str) -> String,
    build: impl Fn(&WgpuHeadlessRenderer) -> Scene,
    width: i32,
    height: i32,
) -> Option<(image::RgbaImage, image::RgbaImage)> {
    let made = |rewrite: Option<fn(&str) -> String>| {
        crate::wgpu_renderer::SHADER_REWRITE.with(|cell| cell.set(rewrite));
        let renderer = WgpuHeadlessRenderer::new();
        crate::wgpu_renderer::SHADER_REWRITE.with(|cell| cell.set(None));
        renderer
    };
    let (Ok(mut before), Ok(mut after)) = (made(Some(rewrite)), made(None)) else {
        eprintln!("skipped: no wgpu adapter");
        return None;
    };
    // The reference draws every quad with `fs_quad`, the program these
    // rewrites replace; the shader as it is draws the batches that can take
    // them with the flat and shaped programs (`quad_plan`), so the pixels
    // compared are those of the small programs against the reference.
    let before = {
        let _complete = ForceComplete::new();
        render(&mut before, &build, width, height)
    };
    Some((before, render(&mut after, &build, width, height)))
}

/// Every batch drawn with the complete programs while it lives.
struct ForceComplete;

impl ForceComplete {
    fn new() -> Self {
        super::quad_plan::FORCE.with(|cell| cell.set(super::quad_plan::Force::Complete));
        ForceComplete
    }
}

impl Drop for ForceComplete {
    fn drop(&mut self) {
        super::quad_plan::FORCE.with(|cell| cell.set(super::quad_plan::Force::Off));
    }
}

/// The most the two frames differ in any channel of a pixel, and the number of
/// pixels that differ at all.
fn compare(before: &image::RgbaImage, after: &image::RgbaImage) -> (u8, usize) {
    assert_eq!(before.dimensions(), after.dimensions());
    let mut worst = 0;
    let mut different = 0;
    for (x, y, pixel) in before.enumerate_pixels() {
        let difference = pixel
            .0
            .iter()
            .zip(after.get_pixel(x, y).0)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        worst = worst.max(difference);
        different += usize::from(difference > 0);
    }
    (worst, different)
}

/// How much the two shaders may differ by: one level in a channel, at a few
/// pixels. `fs_quad` runs the arithmetic it ran per pixel, in the same order;
/// only the gradient's constants come from the vertex shader, and the quad's
/// center is still made from its bounds in the fragment shader. Before the
/// flat and shaped programs (`fast::frame::quad_plan`) the two were
/// bit-identical on the host's GPU; now the shader as it is draws a batch of
/// plain quads with a program of another shape than the reference's `fs_quad`,
/// and the host's compiler (Metal, fast math) fuses and orders the same
/// arithmetic differently in the two, which flips the byte of a pixel on a
/// rounding boundary (3 pixels of the 262144 of a random frame, one level
/// each; the gradient frames below are still bit-identical).
/// `fast::frame::split` measures the same against the complete program, on
/// more frames. A systematic difference (a changed dither, center or
/// constant) moves far more pixels than the fraction allows.
///
/// Folding the center into `gradient.z` in the vertex shader, as
/// `dot(position, xy) + (z - dot(center, xy))`, does not meet it: it differs
/// by up to 1 level at a few pixels of the random frames and by a whole color
/// at the pixels exactly on a hard stop's center, whose `1e30` slope turns
/// the rounding of the two dots into a different side of the step.
const GRADIENT_TOLERANCE: u8 = 1;
/// The most pixels of a frame that may differ at all, as a fraction of it.
const GRADIENT_MAX_FRACTION: f64 = 0.002;

fn assert_same_gradients(before: &image::RgbaImage, after: &image::RgbaImage, what: &str) {
    let (worst, different) = compare(before, after);
    eprintln!("{what}: {different} pixels differ, by up to {worst} levels");
    let pixels = before.width() as f64 * before.height() as f64;
    assert!(
        worst <= GRADIENT_TOLERANCE && different as f64 <= pixels * GRADIENT_MAX_FRACTION,
        "{what}: {different} pixels differ, by up to {worst} levels (tolerance \
         {GRADIENT_TOLERANCE} level, {GRADIENT_MAX_FRACTION} of the pixels)"
    );
}

/// Linear gradients of every angle, size, stop placement and color in
/// `space`, plain and with radii, borders (solid and dashed) and masks, and
/// the two patterns, plain and shaped, on a grid of `PITCH` cells.
fn gradient_scene(space: ColorSpace) -> (Scene, i32, i32) {
    const PITCH: f32 = 72.;
    const COLUMNS: usize = 12;
    let mut scene = Scene::default();
    let mut cases: Vec<Background> = Vec::new();
    let angles = [0., 20., 45., 90., 135., 180., 225., 270., 315., 390., -30.];
    // Stops: full, inner, a hard stop in the middle, reversed, one at an end.
    let stops = [(0., 1.), (0.2, 0.8), (0.5, 0.5), (0.8, 0.2), (0.3, 0.3)];
    let colors = [
        (0xff8000ff, 0x0080ffff),
        (0xff0000ff, 0x00ff00ff),
        (0x102030ff, 0xf0e0d0ff),
        (0xff000080, 0x0000ffc0),
        (0x000000ff, 0xffffffff),
    ];
    for (index, &angle) in angles.iter().enumerate() {
        for (stop, &(from, to)) in stops.iter().enumerate() {
            let (first, second) = colors[(index + stop) % colors.len()];
            cases.push(
                linear_gradient(
                    angle,
                    linear_color_stop(color(first), from),
                    linear_color_stop(color(second), to),
                )
                .color_space(space),
            );
        }
    }
    for (index, width) in [1., 2.5, 4.].into_iter().enumerate() {
        cases.push(pattern_slash(color(0xff00ffff), width, 3.));
        cases.push(checkerboard(color(0x00ffffff), 3. + index as f32 * 2.));
    }

    let sizes = [(60., 30.), (24., 56.), (40., 40.), (61.5, 29.5)];
    for (index, background) in cases.iter().enumerate() {
        let (width, height) = sizes[index % sizes.len()];
        let x = (index % COLUMNS) as f32 * PITCH + 4. + (index % 3) as f32 * 0.4;
        let y = (index / COLUMNS) as f32 * PITCH + 4. + (index % 2) as f32 * 0.3;
        let mut quad = Quad {
            bounds: bounds(x, y, width, height),
            content_mask: everywhere(),
            background: *background,
            ..Default::default()
        };
        match index % 5 {
            // Plain.
            0 | 1 => {}
            // Rounded, with a solid border.
            2 => {
                quad.corner_radii = radii(10., 10., 10., 10.);
                quad.border_widths = widths(2., 2., 2., 2.);
                quad.border_color = color(0x000000ff);
            }
            // Rounded unevenly, with a dashed border of widths a side.
            3 => {
                quad.corner_radii = radii(0., 14., 6., 20.);
                quad.border_widths = widths(1., 3., 2., 2.);
                quad.border_color = color(0xffffffc0);
                quad.border_style = BorderStyle::Dashed;
            }
            // Cut by a mask that falls between pixels.
            _ => {
                quad.corner_radii = radii(8., 8., 8., 8.);
                quad.content_mask = mask(x + 3.4, y + 2.3, width - 9.1, height - 5.2);
            }
        }
        scene.insert_primitive(quad);
    }
    scene.finish();
    let rows = cases.len().div_ceil(COLUMNS);
    (
        scene,
        COLUMNS as i32 * PITCH as i32,
        rows as i32 * PITCH as i32,
    )
}

fn gradients_draw_as_before(space: ColorSpace, what: &str) {
    let (_, width, height) = gradient_scene(space);
    let Some((before, after)) = render_both(
        per_pixel_quad_shader,
        |_| {
            let (scene, ..) = gradient_scene(space);
            scene
        },
        width,
        height,
    ) else {
        return;
    };
    assert_same_gradients(&before, &after, what);
    // The frame has to show gradients, or the comparison proves nothing.
    let distinct: std::collections::HashSet<[u8; 4]> =
        after.pixels().map(|pixel| pixel.0).collect();
    assert!(distinct.len() > 200, "only {} colors drawn", distinct.len());
}

#[test]
fn srgb_gradients_and_patterns_draw_as_they_did_per_pixel() {
    gradients_draw_as_before(ColorSpace::Srgb, "sRGB gradients");
}

#[test]
fn oklab_gradients_and_patterns_draw_as_they_did_per_pixel() {
    gradients_draw_as_before(ColorSpace::Oklab, "Oklab gradients");
}

#[test]
fn random_gradients_and_patterns_draw_as_they_did_per_pixel() {
    for seed in 1..=4 {
        let Some((before, after)) = render_both(
            per_pixel_quad_shader,
            |r| random_scene(r, seed, 260, 0.999),
            512,
            512,
        ) else {
            return;
        };
        assert_same_gradients(&before, &after, &format!("random frame {seed}"));
    }
}

// --- The lean shaders (`fast::lean_shaders`) ---
//
// The same frames drawn by a renderer with the lean shaders on and one with
// them off, on the host's adapter.

/// The frame `build` makes, drawn by a renderer with the lean shaders and by
/// one with the exact ones, as `(lean, exact)`: the assembly is the real
/// one (`gpu_debug::lean_shaders`, forced for the thread while each is made).
fn render_lean_and_exact(
    build: impl Fn(&WgpuHeadlessRenderer) -> Scene,
    width: i32,
    height: i32,
) -> Option<(image::RgbaImage, image::RgbaImage)> {
    let made = |lean: bool| {
        crate::gpu_debug::FORCE_LEAN.with(|cell| cell.set(Some(lean)));
        let renderer = WgpuHeadlessRenderer::new();
        crate::gpu_debug::FORCE_LEAN.with(|cell| cell.set(None));
        renderer
    };
    let (Ok(mut lean), Ok(mut exact)) = (made(true), made(false)) else {
        eprintln!("skipped: no wgpu adapter");
        return None;
    };
    Some((
        render(&mut lean, &build, width, height),
        render(&mut exact, &build, width, height),
    ))
}

/// The most the two frames differ by in any channel, and where.
fn worst_difference(lean: &image::RgbaImage, exact: &image::RgbaImage) -> (u8, (u32, u32), usize) {
    let mut worst = (0, (0, 0), 0);
    for (x, y, pixel) in lean.enumerate_pixels() {
        let difference = pixel
            .0
            .iter()
            .zip(exact.get_pixel(x, y).0)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        if difference > worst.0 {
            worst.0 = difference;
            worst.1 = (x, y);
        }
        worst.2 += usize::from(difference > 0);
    }
    worst
}

/// Rows of horizontal gradients, one per pair of stop colors, 256 pixels wide
/// and 6 high, over a mid-gray: at the center of pixel column `x` a gradient's
/// `t` is `(x + 0.5) / 256`.
fn horizontal_gradient_rows(pairs: &[(u32, u32)], space: ColorSpace) -> (Scene, i32, i32) {
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(0., 0., 256., 6. * pairs.len() as f32, 0x808080ff));
    for (row, &(from, to)) in pairs.iter().enumerate() {
        scene.insert_primitive(Quad {
            bounds: bounds(0., row as f32 * 6., 256., 6.),
            content_mask: everywhere(),
            background: linear_gradient(
                90.,
                linear_color_stop(color(from), 0.),
                linear_color_stop(color(to), 1.),
            )
            .color_space(space),
            ..Default::default()
        });
    }
    scene.finish();
    (scene, 256, 6 * pairs.len() as i32)
}

const GRADIENT_PAIRS: [(u32, u32); 4] = [
    // Two near colors.
    (0x2a2a2aff, 0x1f1f1fff),
    // A strong pair.
    (0xe6123dff, 0x3c1420ff),
    // The extremes.
    (0x000000ff, 0xffffffff),
    (0xff8000ff, 0x0080ffff),
];

fn gradient_channels(rgba: u32) -> [f64; 3] {
    [24, 16, 8].map(|shift| ((rgba >> shift) & 0xff) as f64 / 255.0)
}

/// The most the rows of `image` are off the gradients `expected(from, to, t)`
/// makes (in levels of 255, in any color channel), and where.
fn worst_gradient_error(
    image: &image::RgbaImage,
    pairs: &[(u32, u32)],
    expected: impl Fn(f64, f64, f64) -> f64,
) -> Vec<(f64, u32)> {
    pairs
        .iter()
        .enumerate()
        .map(|(row, &(from, to))| {
            let (from, to) = (gradient_channels(from), gradient_channels(to));
            let mut worst = (0.0f64, 0);
            for x in 0..256u32 {
                // The row's middle pixels are well inside its rows, away from
                // the edges of the quad.
                let pixel = image.get_pixel(x, row as u32 * 6 + 3).0;
                let t = (x as f64 + 0.5) / 256.0;
                for channel in 0..3 {
                    let value = expected(from[channel], to[channel], t) * 255.0;
                    let error = (pixel[channel] as f64 - value).abs();
                    if error > worst.0 {
                        worst = (error, x);
                    }
                }
            }
            worst
        })
        .collect()
}

/// The lean sRGB gradient is the plain mix of the stops as they are (what a
/// CSS linear gradient is), by the lean vertex and fragment
/// stages together: every row of the frame is within the dither and the
/// alpha's rounding (3 levels) of `mix(c0, c1, t)`. The exact renderer, drawn
/// beside it, is within the same of `decode(mix(encode(c0), encode(c1), t))`,
/// which is the fact the lean gradient is a change from, and the two differ
/// by what the stops' distance makes of that (the near pair by a level at
/// most, the strong ones by up to 70).
#[test]
fn lean_srgb_gradients_are_the_plain_mix_and_exact_ones_are_not() {
    let (_, width, height) = horizontal_gradient_rows(&GRADIENT_PAIRS, ColorSpace::Srgb);
    let Some((lean, exact)) = render_lean_and_exact(
        |_| horizontal_gradient_rows(&GRADIENT_PAIRS, ColorSpace::Srgb).0,
        width,
        height,
    ) else {
        return;
    };
    let mix = |from: f64, to: f64, t: f64| from + (to - from) * t;
    let decoded_mix = |from: f64, to: f64, t: f64| {
        let (from, to) = (linear_to_srgb(from), linear_to_srgb(to));
        srgb_to_linear(from + (to - from) * t)
    };
    let lean_error = worst_gradient_error(&lean, &GRADIENT_PAIRS, mix);
    let exact_error = worst_gradient_error(&exact, &GRADIENT_PAIRS, decoded_mix);
    let against_each_other: Vec<(f64, u32)> =
        worst_gradient_error(&lean, &GRADIENT_PAIRS, |from, to, t| {
            decoded_mix(from, to, t)
        });
    for (index, &(from, to)) in GRADIENT_PAIRS.iter().enumerate() {
        eprintln!(
            "#{:06x} -> #{:06x}: lean frame {:.2} off mix(c0, c1, t); exact frame {:.2} off \
             decode(mix(encode(c0), encode(c1), t)); lean frame {:.1} off the exact formula",
            from >> 8,
            to >> 8,
            lean_error[index].0,
            exact_error[index].0,
            against_each_other[index].0
        );
        assert!(
            lean_error[index].0 <= 3.0,
            "lean row {index}: {:?}",
            lean_error[index]
        );
        assert!(
            exact_error[index].0 <= 3.0,
            "exact row {index}: {:?}",
            exact_error[index]
        );
    }
    let (worst, _, _) = worst_difference(&lean, &exact);
    eprintln!("lean against exact sRGB gradients: up to {worst} levels");
    // The near pair is the same gradient to a level or two, the strong ones
    // are not: the change is real, and bounded by the extremes'.
    assert!(
        against_each_other[0].0 <= 3.0,
        "near colors: {:?}",
        against_each_other[0]
    );
    assert!(
        against_each_other[1].0 >= 10.0,
        "strong pair: {:?}",
        against_each_other[1]
    );
    assert!(worst <= 80, "up to {worst} levels");
}

/// Patterns and solid colors do not go through the gradient's color space:
/// a frame of them is the same with the lean shaders, to the bit. (The
/// gradient scene's patterns are the same code and come out identical, its
/// gradients are what `lean_srgb_gradients_are_the_plain_mix_...` is about.)
#[test]
fn lean_patterns_are_the_exact_ones() {
    fn patterns() -> (Scene, i32, i32) {
        let mut scene = Scene::default();
        scene.insert_primitive(rectangle(0., 0., 200., 60., 0x303030ff));
        for index in 0..4 {
            let x = index as f32 * 48. + 4.;
            scene.insert_primitive(Quad {
                bounds: bounds(x, 4., 40., 24.),
                content_mask: everywhere(),
                background: pattern_slash(color(0xff00ffff), 1. + index as f32, 3.),
                ..Default::default()
            });
            scene.insert_primitive(Quad {
                bounds: bounds(x, 32., 40., 24.),
                content_mask: everywhere(),
                background: checkerboard(color(0x00ffffff), 3. + index as f32),
                corner_radii: radii(6., 6., 6., 6.),
                ..Default::default()
            });
        }
        scene.finish();
        (scene, 200, 60)
    }
    let (_, width, height) = patterns();
    let Some((lean, exact)) = render_lean_and_exact(|_| patterns().0, width, height) else {
        return;
    };
    let (worst, at, different) = worst_difference(&lean, &exact);
    eprintln!("lean patterns: {different} pixels differ, up to {worst} levels, at {at:?}");
    assert_eq!(different, 0);
    let distinct: std::collections::HashSet<[u8; 4]> =
        exact.pixels().map(|pixel| pixel.0).collect();
    assert!(distinct.len() > 4, "only {} colors drawn", distinct.len());
}

/// The float dither (`dither_offset_lean`) is the integer one on the GPU, bit
/// for bit: a uniform "gradient" (equal stops) of a color a given fraction of
/// a level above a whole level rounds up or down by the dither's threshold,
/// so its pixels are the Bayer matrix cut at that fraction; the lean frame and
/// the exact one, drawn with the two dithers, have the same bytes for sixteen
/// fractions, the whole matrix.
#[test]
fn lean_dither_draws_the_exact_dither() {
    fn uniform_gradients() -> (Scene, i32, i32) {
        let mut scene = Scene::default();
        scene.insert_primitive(rectangle(0., 0., 16. * 16., 16., 0x000000ff));
        for index in 0..16 {
            // 100 and a fraction of a level in every channel, the fractions
            // odd multiples of 1/32, so that no rounding is a tie.
            let level = (100.0 + (index as f32 * 2. + 1.) / 32.) / 255.;
            let stop = Hsla::from(gpui::Rgba {
                r: level,
                g: level,
                b: level,
                a: 1.,
            });
            scene.insert_primitive(Quad {
                bounds: bounds(index as f32 * 16., 0., 16., 16.),
                content_mask: everywhere(),
                background: linear_gradient(
                    90.,
                    linear_color_stop(stop, 0.),
                    linear_color_stop(stop, 1.),
                ),
                ..Default::default()
            });
        }
        scene.finish();
        (scene, 16 * 16, 16)
    }
    let (_, width, height) = uniform_gradients();
    let Some((lean, exact)) = render_lean_and_exact(|_| uniform_gradients().0, width, height)
    else {
        return;
    };
    let (worst, at, different) = worst_difference(&lean, &exact);
    eprintln!("lean dither: {different} pixels differ, up to {worst} levels, at {at:?}");
    assert_eq!(different, 0, "up to {worst} levels at {at:?}");
    // The dither has to show: a cell is made of more than one level (the
    // alpha's dither lets a little of the black under it through, so a third
    // level is there too).
    let levels: std::collections::HashSet<u8> = (0..16)
        .flat_map(|x| (0..16).map(move |y| (x, y)))
        .map(|(x, y)| exact.get_pixel(5 * 16 + x, y).0[0])
        .collect();
    assert!(levels.len() >= 2, "{levels:?}");
}

/// Oklab gradients keep their per-pixel conversion (three cubes, no `pow`):
/// the lean frame is the exact one.
#[test]
fn lean_oklab_gradients_are_the_exact_ones() {
    let (_, width, height) = gradient_scene(ColorSpace::Oklab);
    let Some((lean, exact)) =
        render_lean_and_exact(|_| gradient_scene(ColorSpace::Oklab).0, width, height)
    else {
        return;
    };
    let (worst, at, different) = worst_difference(&lean, &exact);
    eprintln!("lean Oklab gradients: {different} pixels differ, up to {worst} levels, at {at:?}");
    assert!(worst <= 1, "up to {worst} levels at {at:?}");
}

const SHADOW_CELL: (f32, f32) = (244., 212.);

/// Blurred shadows of `shapes` (width, height, radius) at every blur of
/// `sigmas`, as a grid under nothing: the shadow's color on white.
fn shadow_grid(shapes: &[(f32, f32, f32)], sigmas: &[f32], rgba: u32) -> (Scene, i32, i32) {
    let mut scene = Scene::default();
    scene.insert_primitive(rectangle(
        0.,
        0.,
        SHADOW_CELL.0 * sigmas.len() as f32,
        SHADOW_CELL.1 * shapes.len() as f32,
        0xffffffff,
    ));
    for (row, &(width, height, r)) in shapes.iter().enumerate() {
        for (column, &sigma) in sigmas.iter().enumerate() {
            let x = column as f32 * SHADOW_CELL.0 + (SHADOW_CELL.0 - width) / 2.;
            let y = row as f32 * SHADOW_CELL.1 + (SHADOW_CELL.1 - height) / 2.;
            // The shadow's own extent, 3 sigma beyond the shape, as gpui paints it.
            let reach = 3. * sigma + 2.;
            scene.insert_primitive(Shadow {
                order: 0,
                blur_radius: ScaledPixels(sigma),
                bounds: bounds(
                    x - reach,
                    y - reach,
                    width + 2. * reach,
                    height + 2. * reach,
                ),
                corner_radii: radii(r, r, r, r),
                content_mask: everywhere(),
                color: color(rgba),
                shape_bounds: bounds(x, y, width, height),
                shape_corner_radii: radii(r, r, r, r),
                inset: false.into(),
                pad: 0,
            });
        }
    }
    scene.finish();
    (
        scene,
        (SHADOW_CELL.0 * sigmas.len() as f32) as i32,
        (SHADOW_CELL.1 * shapes.len() as f32) as i32,
    )
}

const SHADOW_BLURS: [f32; 5] = [4., 8., 12., 16., 24.];

/// Cards with radii 8-24 px under blurs of 4-24 px: the lean shadow has the
/// circular corner, the exact one a superellipse of exponent up to 3.5. The
/// bound is the one of the pure-Rust port (`the_circular_corner_of_a_blurred_
/// shadow_is_bounded`, 0.172 of the alpha at the worst) on the GPU, on a
/// black shadow of full alpha, which shows the whole difference, and of the
/// an alpha of 0.12, which is what a card's shadow typically uses.
#[test]
fn lean_blurred_shadows_stay_within_the_circular_corner_bound() {
    let cards: Vec<(f32, f32, f32)> = [8., 12., 16., 24.]
        .into_iter()
        .map(|radius| (120., 80., radius))
        .chain([(200., 120., 8.), (200., 120., 24.)])
        .collect();
    for (rgba, bound, what) in [
        (0x000000ff, 46, "full alpha"),
        (0x0000001f, 6, "alpha 0.12"),
    ] {
        let (_, width, height) = shadow_grid(&cards, &SHADOW_BLURS, rgba);
        let Some((lean, exact)) = render_lean_and_exact(
            |_| shadow_grid(&cards, &SHADOW_BLURS, rgba).0,
            width,
            height,
        ) else {
            return;
        };
        let (worst, at, different) = worst_difference(&lean, &exact);
        eprintln!(
            "lean blurred shadows, {what}: {different} pixels differ, up to {worst} levels, at {at:?}"
        );
        assert!(worst <= bound, "{what}: up to {worst} levels at {at:?}");
        // The frame has to show shadows.
        assert!(exact.pixels().any(|pixel| pixel.0[0] < 235), "{what}");
    }
}

/// Pills and circles (a corner radius of half the shorter side or more, what
/// a floating bar and its round button are): the exponent is 2, so the
/// lean shadow is the exact one but for the inverse square root's rounding.
#[test]
fn lean_blurred_shadows_of_pills_and_circles_are_the_exact_ones() {
    let pills = [
        (328., 64., 32.),
        (56., 56., 28.),
        (120., 40., 20.),
        (96., 96., 60.),
    ];
    for rgba in [0x000000ff, 0x0000001f] {
        let (_, width, height) = shadow_grid(&pills, &SHADOW_BLURS, rgba);
        let Some((lean, exact)) = render_lean_and_exact(
            |_| shadow_grid(&pills, &SHADOW_BLURS, rgba).0,
            width,
            height,
        ) else {
            return;
        };
        let (worst, at, different) = worst_difference(&lean, &exact);
        eprintln!(
            "lean pill and circle shadows, color {rgba:#x}: {different} pixels differ, up to {worst} levels, at {at:?}"
        );
        assert!(worst <= 1, "up to {worst} levels at {at:?}");
    }
}

/// The most the two frames differ by in any channel over the pixels `include`
/// accepts.
fn worst_difference_where(
    lean: &image::RgbaImage,
    exact: &image::RgbaImage,
    include: impl Fn(u32, u32) -> bool,
) -> (u8, (u32, u32)) {
    let mut worst = (0, (0, 0));
    for (x, y, pixel) in lean.enumerate_pixels() {
        if !include(x, y) {
            continue;
        }
        let difference = pixel
            .0
            .iter()
            .zip(exact.get_pixel(x, y).0)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        if difference > worst.0 {
            worst = (difference, (x, y));
        }
    }
    worst
}

/// The whole frame of a screen of cards in `scene` (cards, sharp, blurred and inset
/// shadows, a gradient, rounded and grayscale sprites): the shadows account
/// for the difference outside the gradient's quad, so it is no more than the
/// shadow's alpha (0.63) of the circular corner's bound; everything else is
/// equal to a level or two. Inside the gradient's quad (the 80 by 50 pixels at
/// (64, 120): an orange to blue sRGB gradient, the strongest pair there is) the
/// lean gradient is the plain mix and differs by its midtones.
#[test]
fn lean_frame_of_cards_differs_only_by_the_shadow_corners_and_the_gradient() {
    let Some((lean, exact)) = render_lean_and_exact(|r| scene(r, 1.), WIDTH, HEIGHT) else {
        return;
    };
    let in_gradient = |x: u32, y: u32| (64..144).contains(&x) && (120..170).contains(&y);
    let (outside, at) = worst_difference_where(&lean, &exact, |x, y| !in_gradient(x, y));
    let (inside, gradient_at) = worst_difference_where(&lean, &exact, in_gradient);
    eprintln!(
        "lean frame of cards: up to {outside} levels at {at:?} outside the gradient, \
         up to {inside} levels at {gradient_at:?} inside it"
    );
    assert!(outside <= 28, "up to {outside} levels at {at:?}");
    assert!(inside <= 80, "up to {inside} levels at {gradient_at:?}");
}

// --- Unshaped quads leave before `shaped_quad_color` ---

/// `fs_quad`'s exit for a quad with no rounded corner and no border, as it is
/// in `shaders.wgsl`.
const UNSHAPED_EXIT: &str = "    if ((input.quad_id & UNSHAPED_QUAD_FLAG) != 0u) {\n        \
     return blend_color(background, 1.0);\n    }\n";

/// `source` as it was before that exit: every unshaped gradient or pattern
/// pixel goes through `shaped_quad_color` (the quad's own flag is still set,
/// and nothing reads it).
fn every_quad_pixel_shaped(source: &str) -> String {
    assert!(
        source.contains(UNSHAPED_EXIT),
        "fs_quad's unshaped exit changed"
    );
    source.replacen(UNSHAPED_EXIT, "", 1)
}

/// The gradients and patterns of the frames above (plain quads among them, and
/// the unshaped interiors of the random frame's cards) are the same pixels
/// whether the unshaped quad leaves early or goes through `shaped_quad_color`:
/// interiors are byte-identical, tolerance 0.
fn unshaped_exit_draws_as_before(space: ColorSpace, what: &str) {
    let (_, width, height) = gradient_scene(space);
    let Some((before, after)) = render_both(
        every_quad_pixel_shaped,
        |_| gradient_scene(space).0,
        width,
        height,
    ) else {
        return;
    };
    assert_same_gradients(&before, &after, what);
}

#[test]
fn unshaped_srgb_gradients_and_patterns_draw_as_through_shaped_quad_color() {
    unshaped_exit_draws_as_before(ColorSpace::Srgb, "sRGB gradients, unshaped exit");
}

#[test]
fn unshaped_oklab_gradients_and_patterns_draw_as_through_shaped_quad_color() {
    unshaped_exit_draws_as_before(ColorSpace::Oklab, "Oklab gradients, unshaped exit");
}

#[test]
fn unshaped_quads_of_random_frames_draw_as_through_shaped_quad_color() {
    for seed in 1..=4 {
        let Some((before, after)) = render_both(
            every_quad_pixel_shaped,
            |r| random_scene(r, seed, 260, 0.999),
            512,
            512,
        ) else {
            return;
        };
        assert_same_gradients(
            &before,
            &after,
            &format!("random frame {seed}, unshaped exit"),
        );
    }
}

/// Offsets of a quad's origin from a whole pixel, the first four in both axes
/// and the rest the edge cases: an edge through the pixel centers (0.5), a
/// hair either side of them.
const EDGE_OFFSETS: [(f32, f32); 8] = [
    (0., 0.),
    (0.25, 0.25),
    (0.75, 0.75),
    (0.4999, 0.4999),
    (0.5, 0.25),
    (0.25, 0.5),
    (0.5, 0.5),
    (0.5001, 0.5001),
];
const EDGE_CELL: f32 = 40.;

/// Unshaped gradients and patterns at `EDGE_OFFSETS` (a column each), one
/// background kind a row, over a dark gray.
fn edge_scene() -> (Scene, i32, i32) {
    let mut scene = Scene::default();
    let backgrounds = [
        linear_gradient(
            45.,
            linear_color_stop(color(0xff8000ff), 0.),
            linear_color_stop(color(0x0080ffff), 1.),
        ),
        linear_gradient(
            135.,
            linear_color_stop(color(0xffff00ff), 0.),
            linear_color_stop(color(0xff0080ff), 1.),
        )
        .color_space(ColorSpace::Oklab),
        pattern_slash(color(0xffff00ff), 2., 3.),
        checkerboard(color(0x00ffffff), 4.),
    ];
    let width = EDGE_CELL * EDGE_OFFSETS.len() as f32;
    let height = EDGE_CELL * backgrounds.len() as f32;
    scene.insert_primitive(rectangle(0., 0., width, height, 0x303030ff));
    for (row, background) in backgrounds.iter().enumerate() {
        for (column, &(x, y)) in EDGE_OFFSETS.iter().enumerate() {
            scene.insert_primitive(Quad {
                bounds: bounds(
                    column as f32 * EDGE_CELL + 4. + x,
                    row as f32 * EDGE_CELL + 4. + y,
                    24.,
                    20.,
                ),
                content_mask: everywhere(),
                background: *background,
                ..Default::default()
            });
        }
    }
    scene.finish();
    (scene, width as i32, height as i32)
}

/// What an unshaped gradient or pattern quad loses by leaving before
/// `shaped_quad_color`, measured: nothing at any pixel whose center is inside
/// the quad by any margin, which is every pixel the rasterizer gives it but
/// those whose center is on its left or top edge. An edge between pixel
/// centers (0, 0.25, 0.75, or 0.4999 of a pixel in) has no partial coverage
/// before either: the pixel centers just inside it are the fast path's full
/// coverage, and the pixels whose centers are outside it are not drawn. The
/// pixels on an edge through their centers (0.5, or 0.5001, which the
/// rasterizer's sub-pixel snapping reads as the same edge) got half the
/// coverage before and have full coverage now, as a solid quad's always had:
/// they are the quad's first column and first row, and only those.
#[test]
fn unshaped_quads_differ_only_on_pixels_with_their_center_on_the_edge() {
    let (_, width, height) = edge_scene();
    let Some((before, after)) =
        render_both(every_quad_pixel_shaped, |_| edge_scene().0, width, height)
    else {
        return;
    };
    let on_edge = |offset: f32| offset == 0.5 || offset == 0.5001;
    let mut per_offset = [0usize; EDGE_OFFSETS.len()];
    let mut allowed = 0;
    let mut stray = Vec::new();
    let mut worst = 0;
    let mut different = 0;
    for (x, y, pixel) in before.enumerate_pixels() {
        let difference = pixel
            .0
            .iter()
            .zip(after.get_pixel(x, y).0)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        if difference == 0 {
            continue;
        }
        different += 1;
        worst = worst.max(difference);
        // The quad this pixel is in, and its first column and row.
        let (column, row) = (x as f32 / EDGE_CELL, y as f32 / EDGE_CELL);
        let (column, row) = (column as usize, row as usize);
        let (x_offset, y_offset) = EDGE_OFFSETS[column];
        let first_column = (column as f32 * EDGE_CELL + 4.) as u32;
        let first_row = (row as f32 * EDGE_CELL + 4.) as u32;
        let first = (on_edge(x_offset) && x == first_column && y >= first_row)
            || (on_edge(y_offset) && y == first_row && x >= first_column);
        if first {
            allowed += 1;
            per_offset[column] += 1;
        } else {
            stray.push((x, y, pixel.0, after.get_pixel(x, y).0));
        }
    }
    eprintln!(
        "unshaped exit: {different} pixels differ by up to {worst} levels, {allowed} on a left or \
         top edge through their centers, {} elsewhere",
        stray.len()
    );
    for (offset, count) in EDGE_OFFSETS.iter().zip(per_offset) {
        eprintln!("unshaped exit: quads at offset {offset:?}: {count} pixels differ");
    }
    assert!(
        stray.is_empty(),
        "{} stray pixels, the first: {:?}",
        stray.len(),
        &stray[..stray.len().min(8)]
    );
    // The frame has to have the edge case in it, or the test proves little.
    assert!(allowed > 0, "no pixel with its center on an edge differs");
    let distinct: std::collections::HashSet<[u8; 4]> =
        after.pixels().map(|pixel| pixel.0).collect();
    assert!(distinct.len() > 40, "only {} colors drawn", distinct.len());
}

// --- Glyph sprites: the correction's per-sprite terms in the vertex shader ---

/// The monochrome contrast and gamma correction as it was before its terms that
/// depend only on the sprite's color moved to the vertex shader
/// (`gamma_correction_terms`): the fragment shader computes all of it for every
/// pixel from the flat color. The vertex shader still makes the terms; nothing
/// reads them. Subpixel text keeps upstream's per-pixel correction, so it needs
/// no reference.
const PER_PIXEL_GAMMA_SHADER: &str = r#"
fn reference_enhance_contrast(alpha: f32, k: f32) -> f32 {
    return alpha * (k + 1.0) / (alpha * k + 1.0);
}

fn reference_apply_alpha_correction(a: f32, b: f32, g: vec4<f32>) -> f32 {
    let brightness_adjustment = g.x * b + g.y;
    let correction = brightness_adjustment * a + (g.z * b + g.w);
    return a + a * (1.0 - a) * correction;
}

fn reference_apply_contrast_and_gamma_correction(sample: f32, color: vec3<f32>, enhanced_contrast_factor: f32, gamma_ratios: vec4<f32>) -> f32 {
    let enhanced_contrast = light_on_dark_contrast(enhanced_contrast_factor, color);
    let brightness = color_brightness(color);

    let contrasted = reference_enhance_contrast(sample, enhanced_contrast);
    return reference_apply_alpha_correction(contrasted, brightness, gamma_ratios);
}

@fragment
fn fs_mono_sprite(input: MonoSpriteVarying) -> @location(0) vec4<f32> {
    let sample = textureSample(t_sprite, s_sprite, input.tile_position).r;
    let alpha_corrected = reference_apply_contrast_and_gamma_correction(sample, input.color.rgb, gamma_params.grayscale_enhanced_contrast, gamma_params.gamma_ratios);

    // Alpha clip after using the derivatives.
    if (any(input.clip_distances < vec4<f32>(0.0))) {
        return vec4<f32>(0.0);
    }

    return blend_color(input.color, alpha_corrected);
}
"#;

/// `source` with the fragment shader of monochrome glyph sprites as it was (the
/// storage and WebGL module's `fs_mono_sprite`; the subpixel module has it too).
fn per_pixel_gamma_shader(source: &str) -> String {
    assert!(
        source.contains("fn fs_mono_sprite("),
        "fs_mono_sprite not found"
    );
    let mut source = source.replacen("fn fs_mono_sprite(", "fn fs_mono_sprite_from_vertex(", 1);
    source.push_str(PER_PIXEL_GAMMA_SHADER);
    source
}

/// A 16 by 16 glyph of a made-up font, uploaded to the renderer's atlas: a
/// monochrome one or a subpixel one, the bytes covering every coverage.
fn glyph_tile(renderer: &WgpuHeadlessRenderer, glyph: u32, subpixel: bool) -> AtlasTile {
    let key = AtlasKey::Glyph(RenderGlyphParams {
        font_id: FontId(9_998),
        glyph_id: GlyphId(glyph),
        font_size: px(12.),
        subpixel_variant: point(0, 0),
        scale_factor: 1.,
        is_emoji: false,
        subpixel_rendering: subpixel,
        dilation: 0,
    });
    let bytes_per_pixel = if subpixel { 4 } else { 1 };
    let bytes: Vec<u8> = (0..16 * 16 * bytes_per_pixel as u32)
        .map(|i| ((i * 37 + glyph * 91) % 256) as u8)
        .collect();
    renderer
        .sprite_atlas()
        .get_or_insert_with(key, &mut || {
            Ok(Some((
                size(DevicePixels(16), DevicePixels(16)),
                Cow::Owned(bytes.clone()),
            )))
        })
        .expect("glyph uploaded")
        .expect("glyph tile")
}

const GLYPH_COLORS: [u32; 14] = [
    0x000000ff, 0xffffffff, 0x808080ff, 0x1a237eff, 0xffeb3bff, 0xe91e63ff, 0x00ff00ff, 0xff0000ff,
    0xffffff80, 0x00000080, 0x7f7f7fff, 0xc0c0c0ff, 0x330066ff, 0xf5f5dcff,
];
const GLYPH_BACKGROUNDS: [u32; 3] = [0x101010ff, 0xf0f0f0ff, 0x3050a0ff];

/// Glyph sprites of `GLYPH_COLORS` over three backgrounds (a row each, 20 by
/// 20 pixels a sprite), monochrome and, where the renderer has dual-source
/// blending, subpixel ones below, with different glyph bytes a column.
fn glyph_scene(renderer: &WgpuHeadlessRenderer) -> Scene {
    let mut scene = Scene::default();
    let subpixel_rows = renderer.core.dual_source_blending;
    let rows = GLYPH_BACKGROUNDS.len() * if subpixel_rows { 2 } else { 1 };
    for row in 0..rows {
        scene.insert_primitive(rectangle(
            0.,
            row as f32 * 20.,
            GLYPH_COLORS.len() as f32 * 20.,
            20.,
            GLYPH_BACKGROUNDS[row % GLYPH_BACKGROUNDS.len()],
        ));
    }
    for row in 0..rows {
        let subpixel = row >= GLYPH_BACKGROUNDS.len();
        for (column, &rgba) in GLYPH_COLORS.iter().enumerate() {
            let tile = glyph_tile(renderer, 1 + (column % 3) as u32, subpixel);
            let bounds = bounds(column as f32 * 20. + 2., row as f32 * 20. + 2., 16., 16.);
            if subpixel {
                scene.insert_primitive(SubpixelSprite {
                    order: 0,
                    pad: 0,
                    tile,
                    bounds,
                    content_mask: everywhere(),
                    color: color(rgba),
                    transformation: TransformationMatrix::unit(),
                });
            } else {
                scene.insert_primitive(MonochromeSprite {
                    order: 0,
                    animation: Default::default(),
                    tile,
                    bounds,
                    content_mask: everywhere(),
                    color: color(rgba),
                    transformation: TransformationMatrix::unit(),
                });
            }
        }
    }
    scene.finish();
    scene
}

/// How many levels glyph pixels may differ by between the shader that makes
/// the sprite's gamma terms once per vertex and the one that makes them per
/// pixel. The arithmetic is the same in the same order; what moves is where
/// `g.x * b + g.y` and the like are evaluated, and a compiler may contract
/// them differently in the two stages (a fused multiply-add or two separate
/// operations). Measured on the host's GPU (Metal), monochrome and subpixel
/// sprites: bit-identical, 0 of 33600 pixels. Another GPU's compiler may
/// contract the two stages differently: the bound is then to be relaxed to
/// the 1 level the final rounding can move a pixel by.
const GLYPH_TOLERANCE: u8 = 0;

#[test]
fn glyph_sprites_draw_as_they_did_with_the_correction_per_pixel() {
    let Some(probe) = WgpuHeadlessRenderer::new().ok() else {
        eprintln!("skipped: no wgpu adapter");
        return;
    };
    let subpixel = probe.core.dual_source_blending;
    drop(probe);
    let rows = GLYPH_BACKGROUNDS.len() * if subpixel { 2 } else { 1 };
    let (width, height) = (GLYPH_COLORS.len() as i32 * 20, rows as i32 * 20);
    let Some((before, after)) = render_both(per_pixel_gamma_shader, glyph_scene, width, height)
    else {
        return;
    };
    let (worst, different) = compare(&before, &after);
    eprintln!(
        "glyph sprites ({} rows, subpixel {subpixel}): {different} of {} pixels differ, up to {worst} levels",
        rows,
        width * height
    );
    assert!(
        worst <= GLYPH_TOLERANCE,
        "{different} pixels differ by up to {worst} levels"
    );
    // The frame has to show glyphs of every kind.
    let distinct: std::collections::HashSet<[u8; 4]> =
        after.pixels().map(|pixel| pixel.0).collect();
    assert!(distinct.len() > 400, "only {} colors drawn", distinct.len());
}

/// The gamma parameters are written when they change, not every frame
/// (`WgpuRendererCore::written_gamma`): a frame drawn again with the same
/// parameters has the same pixels and writes nothing; a frame drawn after
/// the contrast parameter changed is drawn with the new one, as a renderer
/// that has always had it draws it.
#[test]
fn gamma_parameters_are_written_when_they_change() {
    let Ok(mut renderer) = WgpuHeadlessRenderer::new() else {
        eprintln!("skipped: no wgpu adapter");
        return;
    };
    let (width, height) = (GLYPH_COLORS.len() as i32 * 20, 60);
    let draw = |renderer: &mut WgpuHeadlessRenderer| render(renderer, glyph_scene, width, height);
    assert!(renderer.core.written_gamma.is_none());
    let first = draw(&mut renderer);
    let written = renderer
        .core
        .written_gamma
        .expect("written by the first frame");
    let second = draw(&mut renderer);
    assert_eq!(first, second, "the same parameters, a different frame");
    assert_eq!(
        bytemuck::bytes_of(&renderer.core.written_gamma.unwrap()),
        bytemuck::bytes_of(&written)
    );

    // A new parameter reaches the shaders: the frame changes, and is the
    // one a renderer with that parameter from the start draws.
    renderer.core.rendering_params.grayscale_enhanced_contrast = 3.0;
    let changed = draw(&mut renderer);
    assert_ne!(first, changed, "the contrast did not reach the shader");
    assert_eq!(
        renderer
            .core
            .written_gamma
            .unwrap()
            .grayscale_enhanced_contrast,
        3.0
    );
    let mut fresh = WgpuHeadlessRenderer::new().expect("a renderer");
    fresh.core.rendering_params.grayscale_enhanced_contrast = 3.0;
    assert_eq!(
        changed,
        draw(&mut fresh),
        "the kept buffer is not the new parameter"
    );
}
