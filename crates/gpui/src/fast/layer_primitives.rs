use super::{PaintOperation, Primitive, PrimitiveKind, Scene};
use crate::{Bounds, ScaledPixels};

#[inline(always)]
pub(super) fn record(
    scene: &mut Scene,
    kind: PrimitiveKind,
    clipped_bounds: Bounds<ScaledPixels>,
) -> bool {
    if scene.fast_purpose == crate::fast::scene::ScenePurpose::RowRecording {
        return true;
    }
    if let Some(&layer) = scene.layer_stack.last()
        && let Some(layer) = scene.pending_layers.get_mut(layer)
    {
        layer.bounds = if layer.bounds.is_empty() {
            clipped_bounds
        } else {
            layer.bounds.union(&clipped_bounds)
        };
        layer.max_kind = layer.max_kind.max(kind);
        layer.max_shared_kind = layer.max_shared_kind.min(kind.max_shared_kind());
        layer.has_native_view |= kind == PrimitiveKind::NativeView;
        let index = scene.paint_operations.len();
        match layer.primitives.last_mut() {
            Some(range) if range.end == index => range.end += 1,
            _ => layer.primitives.push(index..index + 1),
        }
        true
    } else {
        false
    }
}

impl Scene {
    #[inline]
    pub(crate) fn insert_layer_text(
        &mut self,
        sprite: impl Into<Primitive>,
        bounds: Bounds<ScaledPixels>,
        mask: Bounds<ScaledPixels>,
    ) {
        let clipped = bounds.intersect(&mask);
        if clipped.is_empty() {
            return;
        }
        let primitive = sprite.into();
        debug_assert!(
            matches!(
                primitive,
                Primitive::MonochromeSprite(_) | Primitive::SubpixelSprite(_)
            ) && primitive.transformation() == super::TransformationMatrix::unit()
        );
        if record(self, primitive.kind(), clipped) {
            self.paint_operations
                .push(PaintOperation::Primitive(primitive));
        } else {
            self.try_insert_primitive(primitive);
        }
    }
}
