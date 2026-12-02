//! Debug labels, and why OpenGL ES gets none.
//!
//! wgpu-hal's GLES backend turns a labelled render pass, compute pass or command
//! encoder into `glPushDebugGroup(source, id, length, ptr)`, and a labelled buffer,
//! texture, sampler, program or shader into `glObjectLabel(.., length, ptr)`. The
//! string is a slice of the command buffer's `data_bytes` heap vector (or of a
//! `String`) and is **not NUL-terminated**. The Adreno 506 driver of the Huawei Y7
//! (`libGLESv2_adreno.so`, `EsxContext::GlPushDebugGroup`) ignores `length` and runs
//! `strlcpy` on it: when the label ends within a few bytes of the end of the heap
//! mapping and the bytes up to the page boundary hold no NUL, it reads past the end
//! and the process dies with SIGSEGV (`SEGV_MAPERR`, fault address = the page
//! boundary just after the label pointer; 5 tombstones on one phone in two days,
//! `main_pass` / `layer_tile_pass` / `main_encoder`).
//!
//! Two things keep every label away from the GL driver:
//!
//! * [`backend_options`] turns wgpu's own switch off, `GlDebugFns::Disabled`: the
//!   backend then never calls `glPushDebugGroup`, `glPopDebugGroup`,
//!   `glDebugMessageInsert` or `glObjectLabel` for buffers, textures, samplers,
//!   programs and encoders (its `PrivateCapabilities::DEBUG_FNS` gate), whatever
//!   the labels are. Every `wgpu::Instance` of this crate is made with it.
//! * [`hal_label`] gives `None` on GL for what that gate does not cover (the
//!   shader modules' `glObjectLabel` is only gated on the driver *supporting*
//!   debug) and for the passes and encoders, so the commands that would push the
//!   group are not even recorded. Vulkan and Metal keep their labels.

/// wgpu's options for every instance this crate makes: the GL backend's debug
/// functions off (see the module docs), the rest as wgpu defaults.
pub(crate) fn backend_options() -> wgpu::BackendOptions {
    wgpu::BackendOptions {
        gl: wgpu::GlBackendOptions {
            debug_fns: wgpu::GlDebugFns::Disabled,
            ..wgpu::GlBackendOptions::default()
        },
        ..wgpu::BackendOptions::default()
    }
}

/// The debug label for a pass, encoder, shader module or pipeline created on
/// `backend`: none on GL (see the module docs), `label` elsewhere.
#[inline]
pub(crate) fn hal_label(backend: wgpu::Backend, label: &str) -> Option<&str> {
    (backend != wgpu::Backend::Gl).then_some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gl_gets_no_labels_and_the_other_backends_keep_theirs() {
        assert_eq!(hal_label(wgpu::Backend::Gl, "main_pass"), None);
        for backend in [
            wgpu::Backend::Vulkan,
            wgpu::Backend::Metal,
            wgpu::Backend::BrowserWebGpu,
        ] {
            assert_eq!(hal_label(backend, "main_pass"), Some("main_pass"));
        }
    }

    #[test]
    fn every_instance_turns_the_gl_debug_functions_off() {
        let options = backend_options();
        assert_eq!(options.gl.debug_fns, wgpu::GlDebugFns::Disabled);
        // Nothing else of the GL options moved from wgpu's defaults.
        let default = wgpu::GlBackendOptions::default();
        assert_eq!(options.gl.gles_minor_version, default.gles_minor_version);
        assert_eq!(options.gl.fence_behavior, default.fence_behavior);
    }
}
