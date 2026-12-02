//! Which fragment-shader variant the renderer builds.
//!
//! The lean variants (`fast::lean_shaders`) give the same picture, up to the
//! small differences listed there, with the per-pixel transcendental math of
//! gradients and blurred shadows made cheap, for GPUs whose limit is that
//! math. They are off unless the embedding application turns them on with
//! [`set_lean_shaders`], before its first window.

use std::sync::OnceLock;

static LEAN: OnceLock<bool> = OnceLock::new();

/// Chooses the lean shader variants (`true`) or the exact ones (`false`) for
/// every renderer of this process; the default, when this is never called, is
/// the exact ones. This is the only switch. Call it before the first window
/// exists: the choice is read when the first shader module is made, and only
/// the first call counts (it returns whether this one did).
pub fn set_lean_shaders(lean: bool) -> bool {
    LEAN.set(lean).is_ok()
}

#[cfg(test)]
thread_local! {
    /// Tests: what `lean_shaders` answers on this thread (the pixel A/B tests
    /// of lean and exact shaders make one renderer of each).
    pub(crate) static FORCE_LEAN: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Whether the fragment shaders are the lean variants: what
/// [`set_lean_shaders`] chose, else no. This runs before the first shader
/// module is made, so every pipeline of the process is made from one variant.
pub(crate) fn lean_shaders() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCE_LEAN.with(std::cell::Cell::get) {
        return forced;
    }
    LEAN.get().copied().unwrap_or(false)
}
