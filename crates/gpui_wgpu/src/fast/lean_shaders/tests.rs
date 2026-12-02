//! The lean shader variant: that it is assembled where meant and nowhere
//! else, that it is valid WGSL in every combination the renderer builds, and
//! how far its approximations are from the exact functions. The GPU A/B pixel
//! tests (lean against exact on the host's adapter) are in
//! `fast::frame::shaped` and `fast::layers::tests`.

use std::collections::BTreeSet;

use super::PipelineSet::{self, Clipped, Plain};
use super::{LEAN_FUNCTIONS, OVERRIDES, module_text, rewrite};
use crate::fast::rounded_clip;
use crate::fast::test_util::{linear_to_srgb, srgb_to_linear};

/// The three bases `create_pipelines` builds a module from: the storage
/// transport, the texture transport (GLES, WebGL) and the subpixel module.
fn bases() -> [(&'static str, String); 3] {
    let shared = include_str!("../../shaders.wgsl");
    let storage = include_str!("../../shaders_storage.wgsl");
    let webgl = include_str!("../../shaders_webgl.wgsl");
    let subpixel = include_str!("../../shaders_subpixel.wgsl");
    [
        ("storage", format!("{shared}{storage}")),
        ("webgl", format!("{shared}{webgl}")),
        (
            "subpixel",
            format!("enable dual_source_blending;\n{shared}{storage}{subpixel}"),
        ),
    ]
}

fn validate(what: &str, source: &str) {
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|error| panic!("{what} parses: {}", error.emit_to_string(source)));
    let capabilities = if source.starts_with("enable dual_source_blending;") {
        naga::valid::Capabilities::DUAL_SOURCE_BLENDING
    } else {
        naga::valid::Capabilities::empty()
    };
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
        .validate(&module)
        .unwrap_or_else(|error| panic!("{what} validates: {error:?}"));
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

/// With the lean shaders off the source is what it was: the rounded-clip
/// rewrite of the base in the clipped set and the base itself in the plain
/// one, nothing of the lean file.
#[test]
fn with_the_lean_shaders_off_the_source_is_unchanged() {
    for (name, base) in bases() {
        assert_eq!(module_text(&base, false, Plain), base, "{name}");
        let text = module_text(&base, false, Clipped);
        assert_eq!(text, rounded_clip::shader(&base), "{name}");
        for marker in ["_lean(", "_exact(", "fast_clip_corner", "erf7_lean"] {
            assert!(
                !text.contains(marker),
                "{name}: `{marker}` in the exact source"
            );
        }
        assert!(text.contains("fn fast_clip_texel(index: u32)"), "{name}");
        // The exact gradient: sRGB stops converted by the vertex stage and
        // the mix converted back per pixel, the integer dither.
        assert!(
            body(&text, "prepare_background").contains("linear_to_srgba("),
            "{name}"
        );
        assert!(
            body(&text, "linear_gradient_color").contains("srgba_to_linear("),
            "{name}"
        );
        assert!(
            body(&text, "dither_offset").contains("vec2<u32>(position)"),
            "{name}"
        );
    }
}

/// The lean text is the exact text with the overridden functions renamed and
/// the lean functions appended: nothing else of the base is touched, the vertex
/// stage and the functions it shares with the fragment stage (`erf7`,
/// `srgb_to_linear`) least of all.
#[test]
fn lean_rewrite_touches_only_the_overridden_functions() {
    for (name, base) in bases() {
        assert!(!base.contains("_exact("), "{name}: base uses the suffix");
        let lean = rewrite(&base);
        let renamed = base.len() + OVERRIDES.len() * "_exact".len();
        let (head, tail) = lean.split_at(renamed);
        assert_eq!(
            head.replace("_exact(", "("),
            base,
            "{name}: the base changed"
        );
        // What follows is the lean file, with its overrides taking the exact
        // functions' names.
        for function in OVERRIDES {
            assert!(head.contains(&format!("fn {function}_exact(")), "{name}");
            assert!(tail.contains(&format!("fn {function}(")), "{name}");
            assert!(!tail.contains(&format!("fn {function}_lean(")), "{name}");
        }
        for kept in ["erf7_lean"] {
            assert!(tail.contains(&format!("fn {kept}(")), "{name}: {kept}");
        }
        // One definition of each, so the module has no duplicate.
        for function in OVERRIDES {
            assert_eq!(
                lean.matches(&format!("fn {function}(")).count(),
                1,
                "{name}"
            );
        }
        // The subpixel module's directive still comes first.
        assert_eq!(
            lean.starts_with("enable dual_source_blending;"),
            name == "subpixel"
        );
    }
}

/// What was meant to be lean is: no `pow`, division by a square root or
/// conversion in the gradient and the blurred shadow's fragment code and no
/// integer math in the dither, while the vertex stage keeps its exact math
/// everywhere but the gradient's stop colors.
#[test]
fn lean_functions_have_no_per_pixel_pow() {
    for (name, base) in bases() {
        let lean = module_text(&base, true, Clipped);
        let gradient = body(&lean, "linear_gradient_color");
        assert!(!gradient.contains("pow("), "{name}");
        assert!(!gradient.contains("srgba_to_linear("), "{name}");
        assert!(!gradient.contains("srgb_to_linear"), "{name}");
        assert!(gradient.contains("mix(color0, color1, t)"), "{name}");
        assert!(
            gradient.contains("dither_offset("),
            "{name}: the dither is kept"
        );
        assert!(gradient.contains("oklab_to_linear_srgb("), "{name}");

        // The sRGB-only gradient of the flat and shaped programs, the same
        // way: the plain mix and the float dither, no conversion.
        let srgb_gradient = body(&lean, "linear_gradient_srgb_color");
        assert!(!srgb_gradient.contains("pow("), "{name}");
        assert!(!srgb_gradient.contains("srgba_to_linear("), "{name}");
        assert!(!srgb_gradient.contains("oklab"), "{name}");
        assert!(srgb_gradient.contains("mix(color0, color1, t)"), "{name}");
        assert!(srgb_gradient.contains("dither_offset("), "{name}");
        assert!(
            body(&lean, "linear_gradient_srgb_color_exact").contains("srgba_to_linear("),
            "{name}"
        );

        // The dither: floats only, the same name as the exact function's.
        let dither = body(&lean, "dither_offset");
        for integer in ["u32", "<<", ">>", "^", " & ", "|"] {
            assert!(
                !dither.contains(integer),
                "{name}: `{integer}` in the dither"
            );
        }
        assert!(dither.contains("fract("), "{name}");
        let exact_dither = body(&lean, "dither_offset_exact");
        assert!(
            exact_dither.contains("u32") && exact_dither.contains("<<"),
            "{name}"
        );

        let shadow = body(&lean, "blurred_rounded_rect");
        assert!(!shadow.contains("pow("), "{name}");
        assert!(shadow.contains("length(p1)"), "{name}");
        assert!(!shadow.contains("erf7("), "{name}: the exact erf7");
        assert!(shadow.contains("erf7_lean("), "{name}");
        let erf = body(&lean, "erf7_lean");
        assert!(erf.contains("inverseSqrt("), "{name}");
        assert!(!erf.contains("y / sqrt("), "{name}");

        // Exact where the vertex stage needs it.
        assert!(body(&lean, "erf7").contains("y / sqrt("), "{name}");
        assert!(body(&lean, "prepare_blurred_rounded_rect").contains("erf7("));
        assert!(body(&lean, "srgb_to_linear").contains("pow("), "{name}");

        // The gradient's stop colors are the exception: a quad's and a path
        // tile's vertex stage call `prepare_background`, which is the lean one,
        // with no sRGB conversion of an sRGB gradient's stops (the exact one is
        // kept, unused, as `prepare_background_exact`) and the Oklab one's
        // conversion as it was.
        let stops = body(&lean, "prepare_background");
        assert!(!stops.contains("linear_to_srgba("), "{name}");
        assert!(stops.contains("linear_srgb_to_oklab("), "{name}");
        assert!(
            body(&lean, "prepare_background_exact").contains("linear_to_srgba("),
            "{name}"
        );
        assert!(
            body(&lean, "vs_quad").contains("prepare_background("),
            "{name}"
        );
        assert!(
            body(&lean, "vs_path_tile").contains("prepare_background("),
            "{name}"
        );

        // The rounded-clip helpers: the lean ones, one division per edge.
        assert!(lean.contains("fn fast_clip_corner("), "{name}");
        assert!(!lean.contains("fn fast_clip_texel(index: u32)"), "{name}");
        let shape = body(&lean, "fast_clip_shape");
        assert!(!shape.contains(" % "), "{name}");
        assert!(!shape.contains("for ("), "{name}: the corner loop");
    }
}

/// Every module the renderer builds is valid WGSL (naga, the revision wgpu
/// runs), exact and lean, in both pipeline sets: each transport (storage,
/// texture, and the subpixel module), with the rounded-clip rewrite (the
/// clipped set) and without it (the plain set).
#[test]
fn every_lean_variant_validates() {
    for (name, base) in bases() {
        validate(&format!("{name} base"), &base);
        validate(&format!("{name} lean rewrite"), &rewrite(&base));
        for set in PipelineSet::BOTH {
            validate(
                &format!("{name} {} lean module", set.name()),
                &module_text(&base, true, set),
            );
            validate(
                &format!("{name} {} exact module", set.name()),
                &module_text(&base, false, set),
            );
        }
    }
}

// --- The two pipeline sets ---

/// The fragment entry points the rounded-clip rewrite wraps.
const COLOR_ENTRY_POINTS: [&str; 6] = [
    "fs_quad",
    "fs_quad_flat",
    "fs_quad_shaped",
    "fs_shadow",
    "fs_poly_sprite",
    "fs_poly_sprite_simple",
];

/// The plain set's modules have no rounded-clip code at all (no group 3, no
/// clip function, no `globals.pad` test, no wrapped return), exact and lean;
/// the clipped set's wrap every return of every fragment entry point.
#[test]
fn the_plain_set_has_no_clip_code_and_the_clipped_set_wraps_every_return() {
    for (name, base) in bases() {
        for lean in [false, true] {
            let plain = module_text(&base, lean, Plain);
            let clipped = module_text(&base, lean, Clipped);
            for marker in [
                "@group(3)",
                "fast_clip",
                "globals.pad == 0u",
                "fast_clip_color",
                "fast_clip_coverage",
            ] {
                assert!(
                    !plain.contains(marker),
                    "{name} (lean {lean}): `{marker}` in the plain set"
                );
            }
            assert!(clipped.contains("@group(3)"), "{name} (lean {lean})");
            // The plain quad pass leaves an opaque rectangle to the opaque
            // pass always: it never draws a scene that has none.
            assert!(
                body(&plain, "left_to_opaque_pass").contains("is_opaque_rectangle(quad)")
                    && !body(&plain, "left_to_opaque_pass").contains("pad"),
                "{name} (lean {lean})"
            );
            for entry in COLOR_ENTRY_POINTS {
                let plain_body = body(&plain, entry);
                assert!(plain_body.contains("return "), "{name}: {entry}");
                assert_eq!(
                    plain_body.matches("fast_clip").count(),
                    0,
                    "{name} (lean {lean}): {entry} in the plain set"
                );
                let clipped_body = body(&clipped, entry);
                assert_eq!(
                    clipped_body.matches("return ").count(),
                    clipped_body.matches("return fast_clip_color(").count(),
                    "{name} (lean {lean}): a return of {entry} is not wrapped"
                );
            }
            // The clipped module is the plain one with the clip rewrite's
            // additions: longer, and every function of the plain one is in it.
            assert!(
                clipped.len() > plain.len(),
                "{name} (lean {lean}): the clipped module is the larger"
            );
        }
    }
}

/// Every function a function calls, directly or not, by name.
fn reachable_functions(module: &naga::Module, entry_point: &str) -> BTreeSet<String> {
    fn calls(block: &naga::Block, out: &mut Vec<naga::Handle<naga::Function>>) {
        for statement in block {
            match statement {
                naga::Statement::Call { function, .. } => out.push(*function),
                naga::Statement::Block(inner) => calls(inner, out),
                naga::Statement::If { accept, reject, .. } => {
                    calls(accept, out);
                    calls(reject, out);
                }
                naga::Statement::Switch { cases, .. } => {
                    for case in cases {
                        calls(&case.body, out);
                    }
                }
                naga::Statement::Loop {
                    body, continuing, ..
                } => {
                    calls(body, out);
                    calls(continuing, out);
                }
                _ => {}
            }
        }
    }
    let entry = module
        .entry_points
        .iter()
        .find(|point| point.name == entry_point)
        .unwrap_or_else(|| panic!("entry point {entry_point} not found"));
    let mut pending = Vec::new();
    calls(&entry.function.body, &mut pending);
    let mut seen = BTreeSet::new();
    while let Some(handle) = pending.pop() {
        let function = &module.functions[handle];
        let name = function.name.clone().unwrap_or_default();
        if seen.insert(name) {
            calls(&function.body, &mut pending);
        }
    }
    seen
}

/// What the three quad fragment programs reach: `fs_quad` the whole of it
/// (dashes, the elliptical inner edge, patterns, Oklab), and the flat and the
/// shaped programs only what their class needs, so that the code the GPU
/// compiles for them is small however it treats branches.
#[test]
fn the_flat_and_shaped_programs_reach_only_the_code_their_class_needs() {
    // Never in the flat or the shaped program.
    const COMPLETE_ONLY: [&str; 9] = [
        "shaped_quad_color",
        "quad_background_color",
        "linear_gradient_color",
        "slash_pattern_color",
        "checkerboard_color",
        "oklab_to_linear_srgb",
        "corner_dash_velocity",
        "dash_alpha",
        "quarter_ellipse_sdf",
    ];
    for (name, base) in bases() {
        for lean in [false, true] {
            for set in PipelineSet::BOTH {
                let what = format!("{name}, lean {lean}, {}", set.name());
                let text = module_text(&base, lean, set);
                let module = naga::front::wgsl::parse_str(&text).expect("module parses");

                let complete = reachable_functions(&module, "fs_quad");
                for function in ["shaped_quad_color", "quad_background_color", "dash_alpha"] {
                    assert!(
                        complete.contains(function),
                        "{what}: fs_quad reaches {function}"
                    );
                }

                let flat = reachable_functions(&module, "fs_quad_flat");
                let shaped = reachable_functions(&module, "fs_quad_shaped");
                for (program, reached) in [("fs_quad_flat", &flat), ("fs_quad_shaped", &shaped)] {
                    for function in COMPLETE_ONLY {
                        assert!(
                            !reached.contains(function),
                            "{what}: {program} reaches {function}"
                        );
                    }
                    assert!(
                        reached.contains("linear_gradient_srgb_color"),
                        "{what}: {program}"
                    );
                    assert!(reached.contains("blend_color"), "{what}: {program}");
                    // The exact gradient converts its mix back from sRGB
                    // with three `pow`s per pixel; the lean one does not.
                    assert_eq!(
                        reached.contains("srgba_to_linear"),
                        !lean,
                        "{what}: {program}"
                    );
                    // The clip is in the clipped set's programs and only there.
                    assert_eq!(
                        reached.contains("fast_clip_color"),
                        set == Clipped,
                        "{what}: {program}"
                    );
                    assert_eq!(
                        reached.contains("fast_clip_coverage"),
                        set == Clipped,
                        "{what}: {program}"
                    );
                }
                // The flat program is a background colour and nothing else.
                for function in [
                    "equal_border_quad_color",
                    "quad_sdf_impl",
                    "over",
                    "pick_corner",
                ] {
                    assert!(
                        !flat.contains(function),
                        "{what}: fs_quad_flat reaches {function}"
                    );
                    assert!(
                        shaped.contains(function),
                        "{what}: fs_quad_shaped reaches {function}"
                    );
                }

                // The simple image program is a sample and the blend.
                let simple = reachable_functions(&module, "fs_poly_sprite_simple");
                assert!(!simple.contains("quad_sdf_flat"), "{what}");
                assert!(simple.contains("blend_color"), "{what}");
                assert!(
                    reachable_functions(&module, "fs_poly_sprite").contains("quad_sdf_flat"),
                    "{what}"
                );
            }
        }
    }
}

// --- The gradient's color space ---

/// The channel of an sRGB gradient at `t`, from the stop values `from` and
/// `to` as `hsla_to_rgba` returns them (the display's own values, in [0, 1]),
/// as the exact shaders compute it: the stops converted with
/// `linear_to_srgb` by the vertex stage, mixed per pixel, converted back with
/// `srgb_to_linear`.
fn exact_gradient(from: f64, to: f64, t: f64) -> f64 {
    let (from, to) = (linear_to_srgb(from), linear_to_srgb(to));
    srgb_to_linear(from + (to - from) * t)
}

/// The same channel as the lean shaders compute it, and as a CSS or React
/// Native linear gradient does: the plain mix of the values as they are.
fn lean_gradient(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}

fn channels(rgb: u32) -> [f64; 3] {
    [16, 8, 0].map(|shift| ((rgb >> shift) & 0xff) as f64 / 255.0)
}

/// The largest difference, in levels of 255, between the exact and the lean
/// gradient of `from` to `to` in any channel over the whole gradient, and the
/// channel and `t` it is at.
fn worst_gradient_difference(from: u32, to: u32) -> (f64, usize, f64) {
    let (from, to) = (channels(from), channels(to));
    let steps = 1 << 14;
    let mut worst = (0.0f64, 0, 0.0f64);
    for channel in 0..3 {
        for step in 0..=steps {
            let t = step as f64 / steps as f64;
            let difference = (exact_gradient(from[channel], to[channel], t)
                - lean_gradient(from[channel], to[channel], t))
            .abs()
                * 255.0;
            if difference > worst.0 {
                worst = (difference, channel, t);
            }
        }
    }
    worst
}

/// The lean sRGB gradient is the plain mix, which has the exact one's end
/// colors and, for stops that are near each other, its midtones to within a
/// level; for stops far apart the exact gradient is darker in the middle (a
/// mix in gamma-encoded space that is decoded as if the stops were linear
/// light), and that is the one change the lean gradients have: the
/// bounds below are the measurement (the table is printed).
#[test]
fn lean_gradient_midtones_are_bounded_against_the_exact_ones() {
    let mut table = Vec::new();
    for (from, to, bound) in [
        // Two near colors, a dark card's tone.
        (0x2a2a2a, 0x1f1f1f, 0.5),
        // A strong pair: a red to a dark red-brown.
        (0xe6123d, 0x3c1420, 17.0),
        // The extremes: the worst case of any pair.
        (0x000000, 0xffffff, 75.0),
        (0xff8000, 0x0080ff, 75.0),
    ] {
        let (worst, channel, at) = worst_gradient_difference(from, to);
        table.push(format!(
            "#{from:06x} -> #{to:06x}: up to {worst:.2} / 255 in {} at t = {at:.3}",
            ["red", "green", "blue"][channel]
        ));
        assert!(
            worst <= bound,
            "#{from:06x} -> #{to:06x}: {worst} > {bound}"
        );
        // The end colors are the same.
        for (stop, t) in [(channels(from), 0.0), (channels(to), 1.0)] {
            for value in stop {
                assert!(
                    (exact_gradient(value, value, t) - lean_gradient(value, value, t)).abs() < 1e-9
                );
            }
        }
        let (from, to) = (channels(from), channels(to));
        for channel in 0..3 {
            assert!((exact_gradient(from[channel], to[channel], 0.0) - from[channel]).abs() < 1e-9);
            assert!((exact_gradient(from[channel], to[channel], 1.0) - to[channel]).abs() < 1e-9);
            assert!((lean_gradient(from[channel], to[channel], 1.0) - to[channel]).abs() < 1e-12);
        }
    }
    for line in table {
        eprintln!("lean against exact gradient, {line}");
    }
}

// --- The dither ---

/// `dither_offset`, the exact one: the Bayer threshold with integer math.
fn integer_dither(x: u32, y: u32) -> f32 {
    let (x, y) = (x & 3, y & 3);
    let z = x ^ y;
    let threshold = ((z & 1) << 3) | ((y & 1) << 2) | (z & 2) | ((y & 2) >> 1);
    (threshold as f32 + 0.5) * (1.0 / 8.0) - 1.0
}

/// `dither_offset_lean`, operation by operation, in `f32`.
fn float_dither(position: [f32; 2]) -> f32 {
    let fract = |value: f32| value - value.floor();
    let step = |edge: f32, value: f32| if value < edge { 0.0f32 } else { 1.0 };
    let cell = position.map(f32::floor);
    let low = cell.map(|value| fract(value * 0.5));
    let high = cell.map(|value| step(0.5, fract(value * 0.25)));
    let threshold =
        16.0 * (low[0] - low[1]).abs() + 8.0 * low[1] + 2.0 * (high[0] - high[1]).abs() + high[1];
    (threshold + 0.5) * (1.0 / 8.0) - 1.0
}

/// The float dither is the integer one: the same threshold matrix, all sixteen
/// cells of it (the classic Bayer matrix, listed), at the pixel centers a
/// fragment shader sees, over every pixel of the largest textures a phone has.
#[test]
fn lean_dither_is_the_integer_dither() {
    // The shader is what this emulates, token for token.
    let function = body(LEAN_FUNCTIONS, "dither_offset_lean");
    for token in [
        "let cell = floor(position);",
        "let low = fract(cell * 0.5);",
        "let high = step(vec2<f32>(0.5), fract(cell * 0.25));",
        "16.0 * abs(low.x - low.y) + 8.0 * low.y",
        "2.0 * abs(high.x - high.y) + high.y",
        "return (threshold + 0.5) * (1.0 / 8.0) - 1.0;",
    ] {
        assert!(
            function.contains(token),
            "dither_offset_lean has no `{token}`"
        );
    }

    const BAYER: [[u32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    for (y, row) in BAYER.iter().enumerate() {
        for (x, &threshold) in row.iter().enumerate() {
            let expected = (threshold as f32 + 0.5) * (1.0 / 8.0) - 1.0;
            assert_eq!(
                integer_dither(x as u32, y as u32),
                expected,
                "integer ({x}, {y})"
            );
            let at = [x as f32 + 0.5, y as f32 + 0.5];
            assert_eq!(float_dither(at), expected, "float ({x}, {y})");
        }
    }

    for y in 0..4096u32 {
        for x in 0..4096u32 {
            let float = float_dither([x as f32 + 0.5, y as f32 + 0.5]);
            assert_eq!(float, integer_dither(x, y), "pixel ({x}, {y})");
        }
    }
}

// --- The blurred shadow's corner ---

fn erf7(input: f64) -> f64 {
    let x = input.clamp(-10.0, 10.0) * (2.0 / std::f64::consts::PI.sqrt());
    let xx = x * x;
    let y = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
    y / (1.0 + y * y).sqrt()
}

struct Blur {
    half: [f64; 2],
    s_inv: f64,
    min_edge: f64,
    r1: [f64; 4],
    exponent: [f64; 4],
    scale: [f64; 4],
}

/// `prepare_blurred_rounded_rect`.
fn prepare(size: [f64; 2], radii: [f64; 4], sigma: f64) -> Blur {
    let s = (sigma * 2f64.sqrt()).max(1e-6);
    let s_inv = 1.0 / s;
    let min_edge = size[0].min(size[1]);
    let r_max = 0.5 * min_edge;
    let r0 = radii.map(|r| (r * r + 1.15 * 1.15 * s * s).sqrt().min(r_max));
    let r1 = radii.map(|r| (r * r + 4.0 * s * s).sqrt().min(r_max));
    let half_extent = [0.5 * s_inv * size[0], 0.5 * s_inv * size[1]];
    let delta = 1.25
        * s
        * ((-half_extent[0] * half_extent[0]).exp() - (-half_extent[1] * half_extent[1]).exp());
    let adjusted = [size[0] + delta.min(0.0), size[1] - delta.max(0.0)];
    let peak = radii.map(|r| s_inv * 0.5 * (adjusted[0].max(adjusted[1]) - 0.5 * r));
    Blur {
        half: [0.5 * adjusted[0], 0.5 * adjusted[1]],
        s_inv,
        min_edge,
        r1,
        exponent: [0, 1, 2, 3].map(|i| 2.0 * r1[i] / r0[i]),
        scale: peak.map(|p| 0.5 * erf7(p)),
    }
}

/// `pick_corner`: top left, top right, bottom right, bottom left.
fn pick(point: [f64; 2], values: [f64; 4]) -> f64 {
    match (point[0] < 0.0, point[1] < 0.0) {
        (true, true) => values[0],
        (true, false) => values[3],
        (false, true) => values[1],
        (false, false) => values[2],
    }
}

/// `blurred_rounded_rect` (exact) or `blurred_rounded_rect_lean`.
fn blurred(point: [f64; 2], blur: &Blur, lean: bool) -> f64 {
    let r1 = pick(point, blur.r1);
    let exponent = pick(point, blur.exponent);
    let scale = pick(point, blur.scale);
    let p0 = [
        point[0].abs() - (blur.half[0] - r1),
        point[1].abs() - (blur.half[1] - r1),
    ];
    let p1 = [p0[0].max(0.0), p0[1].max(0.0)];
    let d_pos = if lean {
        p1[0].hypot(p1[1])
    } else if p1[0] > 0.0 && p1[1] > 0.0 {
        (p1[0].powf(exponent) + p1[1].powf(exponent)).powf(1.0 / exponent)
    } else {
        p1[0] + p1[1]
    };
    let d_neg = p0[0].max(p0[1]).min(0.0);
    let d = d_pos + d_neg - r1;
    scale * (erf7(blur.s_inv * (blur.min_edge + d)) - erf7(blur.s_inv * d))
}

/// The largest difference in alpha between the lean and the exact shadow
/// over the shadow's whole extent (every half pixel to 3 sigma past it).
fn worst_alpha_difference(size: [f64; 2], radius: f64, sigma: f64) -> f64 {
    let blur = prepare(size, [radius; 4], sigma);
    let reach = 3.0 * sigma + 4.0;
    let mut worst = 0.0f64;
    let mut y = -(size[1] / 2.0 + reach);
    while y <= size[1] / 2.0 + reach {
        let mut x = -(size[0] / 2.0 + reach);
        while x <= size[0] / 2.0 + reach {
            let difference = (blurred([x, y], &blur, true) - blurred([x, y], &blur, false)).abs();
            worst = worst.max(difference);
            x += 0.5;
        }
        y += 0.5;
    }
    worst
}

/// A circular corner is the exact one when the corner radius reaches half
/// the shorter side (`r0` and `r1` are both clamped to it, so the exponent
/// is 2): a floating bar, a pill, and its round button, a circle, are drawn the same.
/// For a card with a small radius under a large blur the exact corner is a
/// superellipse of exponent up to 3.5, boxier, and the circle's falloff is
/// lighter on the diagonal: the bound below is the measurement over radii
/// 8-24 px and blurs 4-24 px (the table is printed).
#[test]
fn the_circular_corner_of_a_blurred_shadow_is_bounded() {
    let mut worst = (0.0f64, String::new());
    for size in [[120.0, 80.0], [200.0, 200.0], [328.0, 64.0]] {
        for radius in [8.0, 12.0, 16.0, 24.0] {
            for sigma in [4.0, 8.0, 12.0, 16.0, 24.0] {
                let difference = worst_alpha_difference(size, radius, sigma);
                eprintln!(
                    "{}x{} radius {radius} blur {sigma}: alpha differs by {difference:.4} \
                     ({:.1}/255 at full alpha, {:.1}/255 at 0.12)",
                    size[0],
                    size[1],
                    difference * 255.0,
                    difference * 255.0 * 0.12
                );
                if difference > worst.0 {
                    worst = (difference, format!("{size:?} radius {radius} blur {sigma}"));
                }
            }
        }
    }
    eprintln!(
        "worst: {:.4} ({:.1}/255 of full alpha) at {}",
        worst.0,
        worst.0 * 255.0,
        worst.1
    );
    assert!(worst.0 <= 0.18, "measured 0.172");

    // A pill and a circle: the same function.
    for (size, radius) in [
        ([328.0, 64.0], 32.0),
        ([56.0, 56.0], 28.0),
        ([120.0, 40.0], 20.0),
    ] {
        for sigma in [2.0, 4.0, 6.0, 12.0, 24.0] {
            let difference = worst_alpha_difference(size, radius, sigma);
            assert!(
                difference < 1e-9,
                "{size:?} radius {radius} blur {sigma}: {difference}"
            );
        }
    }
}

/// The lean rounded-clip helper finds a texel from the first one's division
/// and steps from it: that is the texel `index % width, index / width` for
/// every width a clip texture can have (a clip is 3 texels, so at least 3 when
/// there is one) and every offset.
#[test]
fn lean_clip_texel_addressing_is_the_division_it_replaces() {
    for width in 3u32..=40 {
        for index in 0u32..400 {
            let first = index * 3;
            for offset in 0..3u32 {
                let (row, column) = (first / width, first - first / width * width + offset);
                let wraps = column >= width;
                let lean = (
                    if wraps { column - width } else { column },
                    if wraps { row + 1 } else { row },
                );
                let texel = first + offset;
                assert_eq!(
                    lean,
                    (texel % width, texel / width),
                    "width {width} first {first} +{offset}"
                );
            }
        }
    }
}
