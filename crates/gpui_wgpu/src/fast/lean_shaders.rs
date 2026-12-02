//! The lean fragment shaders, for GPUs whose limit is elementary-function
//! math, not fill rate (measured on an Adreno 506 on GL). They are off by
//! default: the embedding application turns them on with
//! `gpui_wgpu::set_lean_shaders(true)` before its first window
//! (`gpu_debug`), and the visual difference is described below.
//!
//! Every shader module is assembled from `shaders.wgsl`, an instance transport
//! and, for the CLIPPED pipeline set only, the rounded-clip helpers
//! (`rounded_clip::shader`; the PLAIN set, which draws everything outside a
//! rounded clip, has no clip code at all). When the lean shaders are on one
//! more step goes first: [`rewrite`] swaps the functions in [`OVERRIDES`]
//! (fragment-stage ones, and the gradient's stop colors, made by the vertex
//! stage) for the alternatives in `shaders_lean.wgsl`, and the rounded-clip
//! helpers are the ones of `rounded_clip::CLIP_SHAPE_LEAN`. Otherwise the
//! source is `shaders.wgsl`'s with the transport and the rounded-clip rewrite
//! and nothing of the lean file ([`module_text`] with `lean` false and the
//! clipped set is `rounded_clip::shader`).

use crate::fast::rounded_clip;

/// The lean alternatives, real WGSL functions named `<name>_lean`.
const LEAN_FUNCTIONS: &str = include_str!("../shaders_lean.wgsl");

/// The functions `shaders_lean.wgsl` replaces, by name. All but one are called
/// from fragment code only (a function the vertex stage also calls, like
/// `erf7`, is not on this list: the vertex stage stays exact). The exception is
/// `prepare_background`, which the vertex stages of quads and path tiles call
/// to make a gradient's stop colors: the lean gradient mixes the colors it
/// makes with no conversion, so the two are replaced together.
const OVERRIDES: [&str; 5] = [
    "prepare_background",
    "linear_gradient_color",
    "linear_gradient_srgb_color",
    "dither_offset",
    "blurred_rounded_rect",
];

/// `source` (`shaders.wgsl` and a transport, with or without the subpixel
/// part) with the lean functions in place of the exact ones: each function in
/// [`OVERRIDES`] is renamed `<name>_exact`, which nothing calls, and the lean
/// file's `<name>_lean` takes its name. Appended after everything, so the
/// subpixel module's `enable` directive is still first.
pub(crate) fn rewrite(source: &str) -> String {
    let mut lean = source.to_owned();
    let mut alternatives = LEAN_FUNCTIONS.to_owned();
    for name in OVERRIDES {
        let definition = format!("fn {name}(");
        assert_eq!(
            lean.matches(&definition).count(),
            1,
            "shaders.wgsl changed: `{definition}` is not defined once"
        );
        lean = lean.replacen(&definition, &format!("fn {name}_exact("), 1);
        let alternative = format!("fn {name}_lean(");
        assert_eq!(
            alternatives.matches(&alternative).count(),
            1,
            "shaders_lean.wgsl: `{alternative}` is not defined once"
        );
        alternatives = alternatives.replacen(&alternative, &definition, 1);
    }
    lean.push('\n');
    lean.push_str(&alternatives);
    lean
}

/// Which of the two sets of pipelines a shader module is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineSet {
    /// Everything outside a rounded clip scope: no clip code in any fragment
    /// program, no group 3 in any pipeline layout.
    Plain,
    /// The content of a rounded clip scope: every fragment program also
    /// evaluates the stack of clip edges (`rounded_clip`).
    Clipped,
}

impl PipelineSet {
    pub(crate) const BOTH: [PipelineSet; 2] = [PipelineSet::Plain, PipelineSet::Clipped];

    /// The set's name in logs and shader labels.
    pub(crate) fn name(self) -> &'static str {
        match self {
            PipelineSet::Plain => "plain",
            PipelineSet::Clipped => "clipped",
        }
    }
}

/// The WGSL of a shader module made from `base` for `set`: lean when `lean`,
/// with the rounded-clip helpers in the clipped set and not in the plain one.
/// What the pipeline factory hands to wgpu.
pub(crate) fn module_text(base: &str, lean: bool, set: PipelineSet) -> String {
    match (lean, set) {
        (true, PipelineSet::Clipped) => rounded_clip::shader_variant(&rewrite(base), true),
        (true, PipelineSet::Plain) => rewrite(base),
        (false, PipelineSet::Clipped) => rounded_clip::shader(base),
        (false, PipelineSet::Plain) => base.to_owned(),
    }
}

/// [`module_text`] as the source of a shader module. `lean` is the
/// caller's choice (`gpu_debug::lean_shaders`): the pipeline factory asks
/// once, when the renderer is made, and makes its modules whenever the first
/// pipeline of a set is.
pub(crate) fn module_source_for(
    base: &str,
    set: PipelineSet,
    lean: bool,
) -> wgpu::ShaderSource<'static> {
    wgpu::ShaderSource::Wgsl(module_text(base, lean, set).into())
}

#[cfg(test)]
mod tests;
