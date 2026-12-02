//! The Rust side of the quad classes (`class_of` is `shaders.wgsl`'s
//! `is_flat_quad` and `is_simple_shaped_quad`: the GPU tests in
//! `fast::frame::shaped` draw quads of every kind through each program to see
//! that the two agree) and of the plan of a batch.

use gpui::{
    AtlasTextureId, AtlasTextureKind, AtlasTile, Background, BorderStyle, Bounds, ColorSpace,
    ContentMask, Corners, DevicePixels, Edges, Hsla, PolychromeSprite, Quad, ScaledPixels, TileId,
    checkerboard, linear_color_stop, linear_gradient, pattern_slash, point, size,
};

use super::{
    Complexity, Fallback, QuadClass, QuadPlan, class_of, complexity, is_opaque_rectangle, plan,
    sprites_are_simple,
};

use crate::fast::test_util::{Rng, bounds};

const VIEWPORT: (u32, u32) = (200, 200);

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

fn solid(alpha: f32) -> Background {
    color(0x336699ff, alpha).into()
}

fn gradient(space: ColorSpace) -> Background {
    linear_gradient(
        45.,
        linear_color_stop(color(0xff0000ff, 1.), 0.),
        linear_color_stop(color(0x0000ffff, 1.), 1.),
    )
    .color_space(space)
}

fn radii(radius: f32) -> Corners<ScaledPixels> {
    Corners::all(ScaledPixels(radius))
}

fn widths(top: f32, right: f32, bottom: f32, left: f32) -> Edges<ScaledPixels> {
    Edges {
        top: ScaledPixels(top),
        right: ScaledPixels(right),
        bottom: ScaledPixels(bottom),
        left: ScaledPixels(left),
    }
}

/// A 40 by 40 quad at (10, 10).
fn quad(background: Background) -> Quad {
    Quad {
        bounds: bounds(10., 10., 40., 40.),
        content_mask: everywhere(),
        background,
        border_color: color(0x000000ff, 1.),
        ..Default::default()
    }
}

fn at(mut quad: Quad, x: f32, y: f32, width: f32, height: f32) -> Quad {
    quad.bounds = bounds(x, y, width, height);
    quad
}

fn rounded(mut quad: Quad, radius: f32) -> Quad {
    quad.corner_radii = radii(radius);
    quad
}

fn bordered(mut quad: Quad, edges: Edges<ScaledPixels>, style: BorderStyle) -> Quad {
    quad.border_widths = edges;
    quad.border_style = style;
    quad
}

fn masked(mut quad: Quad, x: f32, y: f32, width: f32, height: f32) -> Quad {
    quad.content_mask = ContentMask {
        bounds: bounds(x, y, width, height),
    };
    quad
}

fn flat(x: f32, y: f32, width: f32, height: f32) -> Quad {
    at(quad(solid(0.5)), x, y, width, height)
}

fn shaped(x: f32, y: f32, width: f32, height: f32) -> Quad {
    rounded(at(quad(solid(0.5)), x, y, width, height), 6.)
}

/// Quads of every kind the classes tell apart, with the class and what makes
/// a complex one so. The GPU tests draw each of them through each program.
pub(crate) fn class_cases() -> Vec<(&'static str, Quad, QuadClass, Option<Complexity>)> {
    use QuadClass::{Complex, Flat, Shaped};
    let equal = widths(2., 2., 2., 2.);
    vec![
        ("translucent rectangle", quad(solid(0.5)), Flat, None),
        ("opaque rectangle", quad(solid(1.)), Flat, None),
        (
            "sRGB gradient",
            quad(gradient(ColorSpace::Srgb)),
            Flat,
            None,
        ),
        (
            "Oklab gradient",
            quad(gradient(ColorSpace::Oklab)),
            Complex,
            Some(Complexity::Oklab),
        ),
        // A solid color has no space to interpolate in.
        (
            "solid with the Oklab flag",
            quad(solid(0.5).color_space(ColorSpace::Oklab)),
            Flat,
            None,
        ),
        (
            "slash pattern",
            quad(pattern_slash(color(0xff00ffff, 1.), 2., 2.)),
            Complex,
            Some(Complexity::Pattern),
        ),
        (
            "checkerboard",
            quad(checkerboard(color(0xff00ffff, 1.), 4.)),
            Complex,
            Some(Complexity::Pattern),
        ),
        // A dashed style with nothing to dash is no border at all.
        (
            "dashed style on a rectangle",
            bordered(quad(solid(0.5)), Edges::default(), BorderStyle::Dashed),
            Flat,
            None,
        ),
        ("rounded solid", rounded(quad(solid(0.5)), 8.), Shaped, None),
        (
            "rounded opaque solid",
            rounded(quad(solid(1.)), 8.),
            Shaped,
            None,
        ),
        (
            "rounded gradient",
            rounded(quad(gradient(ColorSpace::Srgb)), 8.),
            Shaped,
            None,
        ),
        (
            "one rounded corner",
            {
                let mut quad = quad(solid(0.5));
                quad.corner_radii.bottom_left = ScaledPixels(5.);
                quad
            },
            Shaped,
            None,
        ),
        (
            "equal solid border",
            bordered(quad(solid(0.5)), equal, BorderStyle::Solid),
            Shaped,
            None,
        ),
        (
            "equal solid border and radii",
            bordered(rounded(quad(solid(0.5)), 8.), equal, BorderStyle::Solid),
            Shaped,
            None,
        ),
        (
            "equal solid border on a gradient",
            bordered(quad(gradient(ColorSpace::Srgb)), equal, BorderStyle::Solid),
            Shaped,
            None,
        ),
        (
            "unequal widths",
            bordered(quad(solid(0.5)), widths(1., 2., 2., 2.), BorderStyle::Solid),
            Complex,
            Some(Complexity::UnequalWidths),
        ),
        (
            "one side only",
            bordered(quad(solid(0.5)), widths(0., 0., 1., 0.), BorderStyle::Solid),
            Complex,
            Some(Complexity::UnequalWidths),
        ),
        (
            "widths a hair apart",
            bordered(
                quad(solid(0.5)),
                widths(2., 2., 2., 2.001),
                BorderStyle::Solid,
            ),
            Complex,
            Some(Complexity::UnequalWidths),
        ),
        (
            "dashed border",
            bordered(quad(solid(0.5)), equal, BorderStyle::Dashed),
            Complex,
            Some(Complexity::Dashed),
        ),
        (
            "dashed border on a rounded quad",
            bordered(rounded(quad(solid(0.5)), 8.), equal, BorderStyle::Dashed),
            Complex,
            Some(Complexity::Dashed),
        ),
        // The style counts for a rounded quad whatever its widths.
        (
            "dashed style on a rounded quad",
            bordered(
                rounded(quad(solid(0.5)), 8.),
                Edges::default(),
                BorderStyle::Dashed,
            ),
            Complex,
            Some(Complexity::Dashed),
        ),
        (
            "rounded pattern",
            rounded(quad(checkerboard(color(0xff00ffff, 1.), 4.)), 8.),
            Complex,
            Some(Complexity::Pattern),
        ),
        (
            "rounded Oklab gradient",
            rounded(quad(gradient(ColorSpace::Oklab)), 8.),
            Complex,
            Some(Complexity::Oklab),
        ),
    ]
}

#[test]
fn quads_fall_into_the_classes_of_the_shader_rules() {
    for (what, quad, class, reason) in class_cases() {
        assert_eq!(class_of(&quad), class, "{what}");
        assert_eq!(complexity(&quad), reason, "{what}");
    }
}

#[test]
fn only_a_solid_opaque_rectangle_is_an_opaque_rectangle() {
    assert!(is_opaque_rectangle(&quad(solid(1.))));
    assert!(!is_opaque_rectangle(&quad(solid(0.999))));
    assert!(!is_opaque_rectangle(&rounded(quad(solid(1.)), 4.)));
    assert!(!is_opaque_rectangle(&bordered(
        quad(solid(1.)),
        widths(1., 1., 1., 1.),
        BorderStyle::Solid
    )));
    assert!(!is_opaque_rectangle(&quad(gradient(ColorSpace::Srgb))));
}

#[test]
fn a_batch_is_drawn_with_the_programs_its_classes_need() {
    let plan_of = |quads: &[Quad]| plan(quads, true, VIEWPORT);
    assert_eq!(plan_of(&[]), QuadPlan::Nothing);
    assert_eq!(plan_of(&[flat(0., 0., 20., 20.)]), QuadPlan::Flat);
    assert_eq!(plan_of(&[shaped(0., 0., 20., 20.)]), QuadPlan::Shaped);
    assert_eq!(
        plan_of(&[flat(0., 0., 20., 20.), shaped(100., 100., 20., 20.)]),
        QuadPlan::FlatThenShaped
    );
    // A complex quad anywhere makes it the complete program, whatever else
    // is in it.
    let dashed = bordered(
        at(quad(solid(0.5)), 150., 0., 20., 20.),
        widths(1., 1., 1., 1.),
        BorderStyle::Dashed,
    );
    assert_eq!(
        plan_of(&[flat(0., 0., 20., 20.), dashed]),
        QuadPlan::Complete(Fallback::Complex)
    );
    assert_eq!(
        plan_of(&[dashed, shaped(0., 0., 20., 20.), flat(100., 0., 20., 20.)]),
        QuadPlan::Complete(Fallback::Complex)
    );
}

#[test]
fn painting_order_decides_whether_flat_and_shaped_can_be_split() {
    let plan_of = |quads: &[Quad]| plan(quads, true, VIEWPORT);
    // A flat quad drawn before the shaped one it overlaps is below it in
    // either order: the flat program goes first.
    assert_eq!(
        plan_of(&[flat(0., 0., 60., 60.), shaped(30., 30., 60., 60.)]),
        QuadPlan::FlatThenShaped
    );
    // After it, it must be on top, which the flat program drawn first cannot
    // do.
    assert_eq!(
        plan_of(&[shaped(30., 30., 60., 60.), flat(0., 0., 60., 60.)]),
        QuadPlan::Complete(Fallback::Overlap)
    );
    // Not overlapping, any order is the same picture.
    assert_eq!(
        plan_of(&[shaped(0., 0., 30., 30.), flat(100., 100., 30., 30.)]),
        QuadPlan::FlatThenShaped
    );
    // Only the overlap with an *earlier* shaped quad counts, one of any of
    // them: here the third quad's, with the first.
    assert_eq!(
        plan_of(&[
            shaped(0., 0., 30., 30.),
            shaped(150., 150., 30., 30.),
            flat(20., 20., 30., 30.),
        ]),
        QuadPlan::Complete(Fallback::Overlap)
    );
    // Touching is not overlapping: the pixel centers on a shared edge belong
    // to one of the two quads.
    assert_eq!(
        plan_of(&[shaped(0., 0., 30., 30.), flat(30., 0., 30., 30.)]),
        QuadPlan::FlatThenShaped
    );
    assert_eq!(
        plan_of(&[shaped(0., 0., 30., 30.), flat(30., 30., 30., 30.)]),
        QuadPlan::FlatThenShaped
    );
    // Overlapping by a hair is overlapping.
    assert_eq!(
        plan_of(&[shaped(0., 0., 30., 30.), flat(29.99, 0., 30., 30.)]),
        QuadPlan::Complete(Fallback::Overlap)
    );
    // Two flat quads, or two shaped ones, keep their order whatever they do.
    assert_eq!(
        plan_of(&[
            flat(0., 0., 60., 60.),
            flat(10., 10., 60., 60.),
            shaped(150., 150., 30., 30.),
            shaped(160., 160., 30., 30.),
        ]),
        QuadPlan::FlatThenShaped
    );
}

/// The quads `Window::insert_quad` makes of a rounded card: its interior (the
/// card without radius, masked to the inner bounds) and four strips (the whole
/// card masked to a strip), in that order.
fn card(x: f32, y: f32, side: f32, radius: f32) -> Vec<Quad> {
    let outer = at(quad(solid(0.5)), x, y, side, side);
    let inner = (
        x + radius,
        y + radius,
        side - 2. * radius,
        side - 2. * radius,
    );
    let card = rounded(outer, radius);
    vec![
        masked(outer, inner.0, inner.1, inner.2, inner.3),
        masked(card, x, y, side, radius),
        masked(card, x, y + side - radius, side, radius),
        masked(card, x, y + radius, radius, side - 2. * radius),
        masked(
            card,
            x + side - radius,
            y + radius,
            radius,
            side - 2. * radius,
        ),
    ]
}

#[test]
fn a_split_card_does_not_overlap_itself() {
    // The interior of a card and its strips share edges and no area.
    let mut quads = card(10., 10., 80., 12.);
    assert_eq!(
        plan(&quads, true, VIEWPORT),
        QuadPlan::FlatThenShaped,
        "one card"
    );
    // Cards side by side and one under the other, drawn in turn.
    quads.extend(card(100., 10., 80., 12.));
    quads.extend(card(10., 100., 80., 12.));
    assert_eq!(plan(&quads, true, VIEWPORT), QuadPlan::FlatThenShaped);

    // A flat quad over a card's interior only is above flat quads only.
    let mut over_interior = quads.clone();
    over_interior.push(flat(30., 30., 40., 40.));
    assert_eq!(
        plan(&over_interior, true, VIEWPORT),
        QuadPlan::FlatThenShaped
    );
    // One that reaches a strip, drawn after it, is not.
    let mut over_strip = quads.clone();
    over_strip.push(flat(30., 15., 40., 40.));
    assert_eq!(
        plan(&over_strip, true, VIEWPORT),
        QuadPlan::Complete(Fallback::Overlap)
    );
    // Drawn before the card it is not a problem.
    let mut under = vec![flat(30., 15., 40., 40.)];
    under.extend(quads);
    assert_eq!(plan(&under, true, VIEWPORT), QuadPlan::FlatThenShaped);
}

#[test]
fn quads_the_quad_pass_draws_nothing_of_are_not_counted() {
    // An opaque rectangle belongs to the opaque pass, where a scene has one.
    let opaque = quad(solid(1.));
    assert_eq!(plan(&[opaque], true, VIEWPORT), QuadPlan::Nothing);
    // In the content of a rounded clip scope there is none: the quad pass
    // draws it, with the flat program.
    assert_eq!(plan(&[opaque], false, VIEWPORT), QuadPlan::Flat);
    // So an opaque rectangle after a shaped quad it covers is no overlap in a
    // scene that culls it, and is one in a clip scope.
    let covering = at(opaque, 0., 0., 100., 100.);
    assert_eq!(
        plan(&[shaped(10., 10., 20., 20.), covering], true, VIEWPORT),
        QuadPlan::Shaped
    );
    assert_eq!(
        plan(&[shaped(10., 10., 20., 20.), covering], false, VIEWPORT),
        QuadPlan::Complete(Fallback::Overlap)
    );

    // Nothing is left of a quad outside its content mask or the surface, even
    // a complex one: it does not force the complete program on a batch.
    let dashed = bordered(
        quad(solid(0.5)),
        widths(1., 1., 1., 1.),
        BorderStyle::Dashed,
    );
    let outside_mask = masked(dashed, 100., 100., 10., 10.);
    let off_surface = at(dashed, 300., 0., 20., 20.);
    let empty = at(dashed, 20., 20., 0., 20.);
    for invisible in [outside_mask, off_surface, empty] {
        assert_eq!(plan(&[invisible], true, VIEWPORT), QuadPlan::Nothing);
        assert_eq!(
            plan(&[invisible, flat(0., 0., 10., 10.)], true, VIEWPORT),
            QuadPlan::Flat
        );
    }
    // Overlaps are of what is visible: a flat quad over the part of a shaped
    // one that its content mask cuts off, or that is off the surface, does
    // not overlap it.
    let cut = masked(shaped(0., 0., 100., 100.), 0., 0., 40., 100.);
    assert_eq!(
        plan(&[cut, flat(50., 0., 20., 20.)], true, VIEWPORT),
        QuadPlan::FlatThenShaped
    );
    assert_eq!(
        plan(
            &[shaped(190., 0., 100., 20.), flat(250., 0., 20., 20.)],
            true,
            VIEWPORT
        ),
        QuadPlan::Shaped
    );
}

#[test]
fn the_grid_finds_the_overlaps_a_comparison_of_every_pair_does() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut found = [0usize; 2];
    for viewport in [
        (720u32, 1520u32),
        (200, 200),
        (512, 512),
        (9, 7),
        (8192, 4096),
    ] {
        let (width, height) = (viewport.0 as f32, viewport.1 as f32);
        for round in 0..200 {
            // A few quads, mostly small ones, some across the whole surface,
            // some past its edges.
            let count = 2 + (rng.next() * 14.) as usize;
            let quads: Vec<Quad> = (0..count)
                .map(|_| {
                    let (w, h) = if rng.next() < 0.15 {
                        (
                            rng.range(width * 0.5, width * 1.4),
                            rng.range(height * 0.5, height * 1.4),
                        )
                    } else {
                        (rng.range(1., 90.), rng.range(1., 90.))
                    };
                    let (x, y) = (
                        rng.range(-20., width + 10. - w * 0.5),
                        rng.range(-20., height + 10. - h * 0.5),
                    );
                    let quad = at(quad(solid(0.5)), x, y, w, h);
                    let quad = if rng.next() < 0.5 {
                        rounded(quad, 4.)
                    } else {
                        quad
                    };
                    if rng.next() < 0.2 {
                        masked(
                            quad,
                            x + rng.range(-5., 20.),
                            y + rng.range(-5., 20.),
                            30.,
                            30.,
                        )
                    } else {
                        quad
                    }
                })
                .collect();

            // Every pair, with the visible rectangles the plan compares.
            let surface = [0., 0., width, height];
            let rects: Vec<_> = quads
                .iter()
                .map(|quad| super::visible_rect(quad, surface).map(|rect| (class_of(quad), rect)))
                .collect();
            let mut expected_overlap = false;
            let (mut any_flat, mut any_shaped) = (false, false);
            for (index, later) in rects.iter().enumerate() {
                let Some((class, rect)) = later else { continue };
                any_flat |= *class == QuadClass::Flat;
                any_shaped |= *class == QuadClass::Shaped;
                if *class != QuadClass::Flat {
                    continue;
                }
                for earlier in &rects[..index] {
                    if let Some((QuadClass::Shaped, other)) = earlier {
                        expected_overlap |= super::overlap(*other, *rect);
                    }
                }
            }
            let expected = match (any_flat, any_shaped, expected_overlap) {
                (false, false, _) => QuadPlan::Nothing,
                (true, false, _) => QuadPlan::Flat,
                (false, true, _) => QuadPlan::Shaped,
                (true, true, false) => QuadPlan::FlatThenShaped,
                (true, true, true) => QuadPlan::Complete(Fallback::Overlap),
            };
            assert_eq!(
                plan(&quads, false, viewport),
                expected,
                "viewport {viewport:?}, round {round}"
            );
            if any_flat && any_shaped {
                found[usize::from(expected_overlap)] += 1;
            }
        }
    }
    // The comparison is a real one: both answers were given many times.
    assert!(found[0] > 50 && found[1] > 50, "{found:?}");
}

#[test]
fn a_batch_of_images_is_simple_when_every_image_is_plain() {
    let sprite = |grayscale: bool, radius: f32| PolychromeSprite {
        order: 0,
        pad: 0,
        tile: AtlasTile {
            texture_id: AtlasTextureId {
                index: 0,
                kind: AtlasTextureKind::Polychrome,
            },
            tile_id: TileId(0),
            padding: 0,
            bounds: Bounds {
                origin: point(DevicePixels(0), DevicePixels(0)),
                size: size(DevicePixels(1), DevicePixels(1)),
            },
        },
        grayscale: grayscale.into(),
        opacity: 0.5,
        bounds: bounds(0., 0., 10., 10.),
        content_mask: everywhere(),
        corner_radii: radii(radius),
    };
    assert!(sprites_are_simple(&[]));
    assert!(sprites_are_simple(&[sprite(false, 0.), sprite(false, 0.)]));
    assert!(!sprites_are_simple(&[sprite(false, 0.), sprite(true, 0.)]));
    assert!(!sprites_are_simple(&[sprite(false, 3.), sprite(false, 0.)]));
    let mut one_corner = sprite(false, 0.);
    one_corner.corner_radii.bottom_right = ScaledPixels(2.);
    assert!(!sprites_are_simple(&[one_corner]));
}
