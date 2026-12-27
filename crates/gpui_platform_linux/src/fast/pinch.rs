//! The delta of a touchpad pinch, relative to the update before it.
//!
//! Wayland's pointer gestures and XInput report the scale of the whole gesture
//! since it began. `PinchEvent::delta` is a zoom increase (0.1 is 10% more),
//! which applications multiply their zoom by, and the Windows backend sends
//! the ratio of two scales less one. Upstream sends their difference here, so
//! the steps compound: fingers moved from scale 1 to 2 in ten updates zoom
//! 1.1^10, about 2.59 times.

/// The `PinchEvent::delta` of an update that takes the gesture from
/// `previous_scale` to `scale`; zero when there is no scale to compare with.
pub(crate) fn delta(previous_scale: f32, scale: f32) -> f32 {
    if previous_scale > 0.0 {
        scale / previous_scale - 1.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::delta;

    fn zoom(scales: impl IntoIterator<Item = f32>) -> f32 {
        let mut previous_scale = 1.0;
        scales.into_iter().fold(1.0, |zoom, scale| {
            let zoom = zoom * (1.0 + delta(previous_scale, scale));
            previous_scale = scale;
            zoom
        })
    }

    #[test]
    fn deltas_compound_to_the_scale_of_the_gesture() {
        let zoomed_in = zoom((1..=10).map(|step| 1.0 + step as f32 / 10.0));
        assert!((zoomed_in - 2.0).abs() < 1e-5, "{zoomed_in}");

        let zoomed_out = zoom((1..=10).map(|step| 1.0 - step as f32 / 20.0));
        assert!((zoomed_out - 0.5).abs() < 1e-5, "{zoomed_out}");
    }

    #[test]
    fn no_delta_without_a_scale_to_compare_with() {
        assert_eq!(delta(0.0, 1.5), 0.0);
        assert_eq!(delta(-1.0, 1.5), 0.0);
    }
}
