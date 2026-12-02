//! Helpers shared by the tests of this module: a small random number
//! generator, device-pixel rectangles and the sRGB transfer functions in
//! `f64`.

use gpui::{Bounds, ScaledPixels, point, size};

/// A xorshift generator: the same numbers for the same seed, whatever the
/// platform.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    /// A number in `[0, 1)`.
    pub(crate) fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    pub(crate) fn range(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next()
    }

    /// A coordinate, on a whole pixel half the time.
    #[cfg(feature = "test-support")]
    pub(crate) fn coordinate(&mut self, low: f32, high: f32) -> f32 {
        let value = self.range(low, high);
        if self.next() < 0.5 {
            value.round()
        } else {
            value
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[(self.next() * items.len() as f32) as usize % items.len()]
    }
}

pub(crate) fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    Bounds {
        origin: point(ScaledPixels(x), ScaledPixels(y)),
        size: size(ScaledPixels(width), ScaledPixels(height)),
    }
}

pub(crate) fn srgb_to_linear(c: f64) -> f64 {
    if c < 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(c: f64) -> f64 {
    if c < 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}
