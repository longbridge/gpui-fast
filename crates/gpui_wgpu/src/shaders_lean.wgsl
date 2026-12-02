// Lean fragment-shader alternatives, appended to `shaders.wgsl` and its instance
// transport by `fast::lean_shaders::rewrite` when the lean variants are chosen
// (`gpu_debug::lean_shaders`; measured on an Adreno 506 on GL). Nowhere else is
// this file part of a shader module.
//
// What limits that GPU is not fill rate (opaque rectangles are cheap) but the
// elementary-function unit: `pow`, `exp2`, `log2`, `sqrt`, division. A gradient
// pixel took three `pow`s, a blurred-shadow pixel three more and two divisions
// with square roots. The functions here are those fragment-stage functions
// with that math made cheap, and `prepare_background_lean`, the one vertex-stage
// function that has to change with them (it makes the gradient's stop colors);
// the rest of the vertex stage (which runs per vertex, not per pixel) keeps the
// exact functions.
//
// `fast::lean_shaders::rewrite` renames each exact function in `OVERRIDES` to
// `<name>_exact` and this file's `<name>_lean` to `<name>`, so the fragment
// shaders call these without being touched. A name here that no entry of
// `OVERRIDES` lists (`erf7_lean`) keeps its name and is only called from the
// `_lean` functions: the exact `erf7` is still what the vertex stage's
// `prepare_blurred_rounded_rect` calls.
//
// What each replacement costs in accuracy is measured by the tests in
// `fast::lean_shaders` (pixel A/B tests of this against the exact shader).

// The two stop colors of a gradient, as the vertex stage hands them to
// `linear_gradient_color`. The exact `prepare_background` converts an sRGB
// gradient's stops with `linear_to_srgba` (three `pow` per stop per vertex)
// because its fragment stage converts the mix back with `srgba_to_linear` (three
// `pow` per pixel). `hsla_to_rgba` does no sRGB conversion, though: the colors
// it returns are the display's own values (the surface is a non-sRGB format and
// is written as they are), so that round trip is a gamma-space mix: the exact
// gradient is `decode(mix(encode(c0), encode(c1), t))`, which is darker in the
// midtones than a CSS linear gradient, `mix(c0, c1, t)` on the
// values as they are. This function keeps the stops as `hsla_to_rgba` made
// them for an sRGB gradient, and `linear_gradient_color_lean` mixes them with no
// conversion at all. Oklab gradients keep their conversion (the stops go to
// Oklab here, back in `linear_gradient_color_lean`).
//
// Used by the quad pass and the path tiles alike, as the exact function is, and
// the exact and lean gradient functions always change together: a pipeline never
// has one without the other.
fn prepare_background_lean(background: Background) -> PreparedBackground {
    var result: PreparedBackground;
    result.tag = background.tag;
    result.color1 = vec4<f32>(0.0);

    if (background.tag == 1u) {
        result.color0 = hsla_to_rgba(background.color_stop0.color);
        result.color1 = hsla_to_rgba(background.color_stop1.color);
        if (background.color_space == 1u) {
            result.color0 = linear_srgb_to_oklab(result.color0);
            result.color1 = linear_srgb_to_oklab(result.color1);
        }
    } else {
        result.color0 = hsla_to_rgba(background.solid);
    }

    return result;
}

// `linear_gradient_color` of the stops `prepare_background_lean` made: an sRGB
// gradient is the plain mix, `t = saturate(dot + offset)` and `mix`, with no
// conversion (the exact one has a conversion with three `pow`s on the mixed
// color). An Oklab gradient's per-pixel conversion, `oklab_to_linear_srgb`, is
// three cubes and a 3x3 matrix already, with no `pow`: it stays. The dither
// stays too, its integer bit math made float (`dither_offset_lean`).
fn linear_gradient_color_lean(color0: vec4<f32>, color1: vec4<f32>, gradient: vec3<f32>,
    center: vec2<f32>, oklab: bool, position: vec2<f32>) -> vec4<f32> {
    let t = saturate(dot(position - center, gradient.xy) + gradient.z);
    var color = mix(color0, color1, t);
    if (oklab) {
        color = oklab_to_linear_srgb(color);
    }

    // Dither to reduce banding in gradients (especially dark/alpha).
    let dither = dither_offset(position);
    return vec4<f32>(color.rgb + dither * 1.0 / 255.0, color.a + dither * 1.5 / 255.0);
}

// `linear_gradient_srgb_color`, the sRGB-only gradient the flat and shaped quad
// programs draw, as `linear_gradient_color_lean` makes it: the plain mix of the
// stops `prepare_background_lean` left as they were, with the dither. Replaces
// the exact one in the same pipelines, so the two gradient functions of a
// program are always both exact or both lean.
fn linear_gradient_srgb_color_lean(color0: vec4<f32>, color1: vec4<f32>, gradient: vec3<f32>,
    center: vec2<f32>, position: vec2<f32>) -> vec4<f32> {
    let t = saturate(dot(position - center, gradient.xy) + gradient.z);
    let color = mix(color0, color1, t);

    // Dither to reduce banding in gradients (especially dark/alpha).
    let dither = dither_offset(position);
    return vec4<f32>(color.rgb + dither * 1.0 / 255.0, color.a + dither * 1.5 / 255.0);
}

// `dither_offset`, the 4x4 Bayer threshold, without integer math (a float to
// unsigned integer conversion, an exclusive or, shifts and masks for every
// pixel, on a GPU whose integer ALU is slow). The threshold of the pixel at
// (x, y), x and y taken modulo 4, is
//
//     8 (x0 ^ y0) + 4 y0 + 2 (x1 ^ y1) + y1
//
// with x0, x1 the low and high bit of x: each bit is a `fract`, the exclusive
// or of two bits is the absolute value of their difference, and everything is
// a small integer or a half of one, exact in a float, so the threshold is the
// integer one's to the bit, and so is the offset (`fast::lean_shaders` tests
// all sixteen cells, and the whole range of pixel positions).
fn dither_offset_lean(position: vec2<f32>) -> f32 {
    let cell = floor(position);
    // 0 or 0.5: the low bit of x and y, halved.
    let low = fract(cell * 0.5);
    // 0 or 1: the high bit of x and y.
    let high = step(vec2<f32>(0.5), fract(cell * 0.25));
    let threshold = 16.0 * abs(low.x - low.y) + 8.0 * low.y
        + 2.0 * abs(high.x - high.y) + high.y;
    return (threshold + 0.5) * (1.0 / 8.0) - 1.0;
}

// `erf7` with its division and square root made one inverse square root:
// y / sqrt(1 + y^2) is y * inverseSqrt(1 + y^2). Not exact to the last bit (a
// reciprocal square root is a rounding or two off), the same function.
fn erf7_lean(input: f32) -> f32 {
    let x = clamp(input, -10.0, 10.0) * (2.0 / sqrt(M_PI_F));
    let xx = x * x;
    let y = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
    return y * inverseSqrt(1.0 + y * y);
}

// `blurred_rounded_rect` without the superellipse. Raph Levien's corner is
// (|p.x|^e + |p.y|^e)^(1/e) with e = 2 * r1 / r0 between 2 (a radius at least
// half the shorter side: a pill, a circle) and about 3.5 (a radius small next
// to the blur), three `pow`s, which is six exp2 and log2 per pixel, wherever
// both of `p1`'s components are positive (the corners; the straight parts
// take the cheap branch). Here the corner is `length(p1)`, e = 2: the same for
// a pill or a circle (a floating bar, its round button), and a rounder corner than the
// exact one for a card with a small radius and a large blur, whose falloff
// round that corner is lighter, by up to 17% of the shadow's alpha at the
// worst, on the diagonal. Nothing else changes (`fast::lean_shaders` measures
// it).
//
// The straight parts keep their branch: `length` there would be a square root
// where the exact function has none. The three corner picks are one quadrant
// choice, and the exponent, which nothing reads now, is not picked.
fn blurred_rounded_rect_lean(center_to_point: vec2<f32>, prepared: PreparedBlurredRoundedRect) -> f32 {
    // `pick_corner_radius`'s quadrant, for the two values this needs: the
    // corners of a vec4 are top left, top right, bottom right, bottom left.
    let top = center_to_point.y < 0.0;
    let left = center_to_point.x < 0.0;
    let r1 = select(select(prepared.r1.z, prepared.r1.y, top),
                    select(prepared.r1.w, prepared.r1.x, top), left);
    let scale = select(select(prepared.scale.z, prepared.scale.y, top),
                       select(prepared.scale.w, prepared.scale.x, top), left);
    let s_inv = prepared.shape.z;
    let min_edge = prepared.shape.w;

    let p0 = abs(center_to_point) - (prepared.shape.xy - r1);
    let p1 = max(p0, vec2<f32>(0.0));
    var d_pos: f32;
    if (p1.x > 0.0 && p1.y > 0.0) {
        d_pos = length(p1);
    } else {
        d_pos = p1.x + p1.y;
    }

    let d_neg = min(max(p0.x, p0.y), 0.0);
    let d = d_pos + d_neg - r1;
    return scale * (erf7_lean(s_inv * (min_edge + d)) - erf7_lean(s_inv * d));
}
