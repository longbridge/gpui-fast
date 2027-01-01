//! Timed transformations ([`crate::Svg::with_timed_transformation`]) of
//! sprites copied from one scene into another.
//!
//! A sprite names its animation by its place in the list of the scene it was
//! inserted into, so a copy has to bring the animation along. A copy drawn as
//! part of the frame is inserted with it ([`insert_moved`],
//! [`insert_clipped`]) and moves with the frame's own. A copy handed to
//! another surface to be drawn at once is inserted as it is turned now
//! ([`insert_posed`]).

use std::{ops::Range, time::Duration};

use crate::{
    Bounds, MonochromeSprite, Point, ScaledPixels, Scene,
    fast::layers::{paint::Viewports, scene as layer_scene},
    point, px,
    scene::{PaintOperation, Primitive, PrimitiveKind, SpriteAnimation, SpriteAnimationId},
};

/// The time on the animation clock a scene's animated sprites were last moved
/// to.
#[derive(Clone, Copy, Default)]
pub(crate) struct AnimatedTo(Duration);

/// Notes that the animations of `scene` were advanced to `elapsed`, and
/// advances those of its clip groups.
pub(crate) fn advance(scene: &mut Scene, elapsed: Duration) {
    scene.fast_animated_to = AnimatedTo(elapsed);
    crate::fast::rounded_clip_scene::advance_animations(scene, elapsed);
}

/// The animation of `primitive`, painted in a scene with `animations`.
fn animation_of<'a>(
    primitive: &Primitive,
    animations: &'a [SpriteAnimation],
) -> Option<&'a SpriteAnimation> {
    match primitive {
        Primitive::MonochromeSprite(sprite) => animations.get(sprite.animation.0 as usize),
        _ => None,
    }
}

/// The first sprite in `operations`, painted in a scene with `animations`,
/// that moves, with the operations before and after it.
pub(crate) fn next_moving<'a>(
    operations: &'a [PaintOperation],
    animations: &[SpriteAnimation],
) -> Option<(&'a [PaintOperation], &'a Primitive, &'a [PaintOperation])> {
    if animations.is_empty() {
        return None;
    }
    operations.iter().enumerate().find_map(|(ix, operation)| {
        let PaintOperation::Primitive(primitive) = operation else {
            return None;
        };
        animation_of(primitive, animations)?;
        Some((&operations[..ix], primitive, &operations[ix + 1..]))
    })
}

/// `animation` for its sprite moved by `delta`.
fn moved(animation: &SpriteAnimation, delta: Point<ScaledPixels>) -> SpriteAnimation {
    let mut moved = *animation;
    let scale_factor = moved.scale_factor;
    moved.center += point(px(delta.x.0 / scale_factor), px(delta.y.0 / scale_factor));
    moved
}

fn insert(scene: &mut Scene, primitive: Primitive, animation: Option<SpriteAnimation>) {
    match (primitive, animation) {
        (Primitive::MonochromeSprite(sprite), Some(animation)) => {
            scene.insert_animated_sprite(sprite, animation)
        }
        (primitive, _) => scene.insert_primitive(primitive),
    }
}

/// Inserts into `scene` `primitive`, painted in a scene with `animations`,
/// moved by `delta`.
pub(crate) fn insert_moved(
    scene: &mut Scene,
    primitive: &Primitive,
    animations: &[SpriteAnimation],
    delta: Point<ScaledPixels>,
) {
    let animation = animation_of(primitive, animations).map(|animation| moved(animation, delta));
    let primitive = layer_scene::translate_primitive(primitive, delta);
    insert(scene, primitive, animation);
}

/// [`insert_moved`], clipped to `viewports` as well.
pub(crate) fn insert_clipped(
    scene: &mut Scene,
    primitive: &Primitive,
    animations: &[SpriteAnimation],
    delta: Point<ScaledPixels>,
    viewports: &Viewports,
) {
    let Some(animation) = animation_of(primitive, animations) else {
        return layer_scene::insert_clipped(scene, primitive, delta, viewports);
    };
    let clipped = layer_scene::translate_clipped(primitive, delta, viewports);
    insert(scene, clipped, Some(moved(animation, delta)));
}

/// The animations of the sprites in `operations`, a list row's painted in a
/// scene with `animations`, for the row moved by `delta`, each with the index
/// of its sprite's operation.
pub(crate) fn of_row(
    operations: &[PaintOperation],
    animations: &[SpriteAnimation],
    delta: Point<ScaledPixels>,
) -> Vec<(usize, SpriteAnimation)> {
    if animations.is_empty() {
        return Vec::new();
    }
    let animation = |operation: &PaintOperation| match operation {
        PaintOperation::Primitive(primitive) => animation_of(primitive, animations).copied(),
        _ => None,
    };
    operations
        .iter()
        .enumerate()
        .filter_map(|(ix, operation)| Some((ix, moved(&animation(operation)?, delta))))
        .collect()
}

/// Every pixel `operations`, a row's whose sprites move by `animations`, from
/// [`of_row`], can draw over, when `still` is what they draw over as painted.
#[inline]
pub(crate) fn row_reach(
    still: Bounds<ScaledPixels>,
    operations: &[PaintOperation],
    animations: &[(usize, SpriteAnimation)],
) -> Bounds<ScaledPixels> {
    animations.iter().fold(still, |row, (ix, animation)| {
        let PaintOperation::Primitive(Primitive::MonochromeSprite(sprite)) = &operations[*ix]
        else {
            return row;
        };
        let reach = sprite_reach(sprite, animation);
        match (row.is_empty(), reach.is_empty()) {
            (_, true) => row,
            (true, false) => reach,
            (false, false) => row.union(&reach),
        }
    })
}

/// A row's `operations` whose sprites move by `animations`, from [`of_row`],
/// with the animations they now name.
pub(crate) fn moving_row(
    mut operations: Vec<PaintOperation>,
    animations: Vec<(usize, SpriteAnimation)>,
) -> (Vec<PaintOperation>, Vec<SpriteAnimation>) {
    for (place, (ix, _)) in animations.iter().enumerate() {
        if let PaintOperation::Primitive(Primitive::MonochromeSprite(sprite)) = &mut operations[*ix]
        {
            sprite.animation = SpriteAnimationId(place as u32);
        }
    }
    let animations = animations.iter().map(|(_, animation)| *animation);
    (operations, animations.collect())
}

/// Every pixel `primitive`, painted in a scene with `animations`, can draw
/// over as it moves, or `None` for one that does not.
pub(crate) fn reach(
    primitive: &Primitive,
    animations: &[SpriteAnimation],
) -> Option<Bounds<ScaledPixels>> {
    match primitive {
        Primitive::MonochromeSprite(sprite) => animations
            .get(sprite.animation.0 as usize)
            .map(|animation| sprite_reach(sprite, animation)),
        _ => None,
    }
}

/// In plain numbers, as every moving sprite painted is measured.
#[inline]
fn sprite_reach(sprite: &MonochromeSprite, animation: &SpriteAnimation) -> Bounds<ScaledPixels> {
    let scale_factor = animation.scale_factor;
    let center = animation.center.map(|center| center.0 * scale_factor);
    let (from, to) = (&animation.transformation.from, &animation.transformation.to);
    // However far it is turned, no corner gets further from the center it
    // turns about than this. A pixel more for its smoothed edge.
    let far = |min: f32, length: f32, center: f32| {
        let min = min - center;
        min.abs().max((min + length).abs())
    };
    let Bounds { origin, size } = sprite.bounds;
    let (x, y) = (
        far(origin.x.0, size.width.0, center.x),
        far(origin.y.0, size.height.0, center.y),
    );
    let widths = from.scale.width.abs().max(to.scale.width.abs());
    let heights = from.scale.height.abs().max(to.scale.height.abs());
    let radius = (x * x + y * y).sqrt() * widths.max(heights) + 1.;
    // From where the center is furthest one way to where it is furthest the
    // other, within the mask.
    let span = |center: f32, from: f32, to: f32, origin: f32, length: f32| {
        let min = center + from.min(to) * scale_factor - radius;
        let max = center + from.max(to) * scale_factor + radius;
        let min = min.max(origin);
        let length = (max.min(origin + length) - min).max(0.);
        (ScaledPixels(min), ScaledPixels(length))
    };
    let Bounds { origin, size } = sprite.content_mask.bounds;
    let (from, to) = (from.translate, to.translate);
    let (left, width) = span(center.x, from.x.0, to.x.0, origin.x.0, size.width.0);
    let (top, height) = span(center.y, from.y.0, to.y.0, origin.y.0, size.height.0);
    Bounds {
        origin: point(left, top),
        size: crate::size(width, height),
    }
}

/// Inserts `sprite`, which moves by `animation`, into `scene`, and returns
/// whether it was kept rather than clipped away. All it can reach as it moves
/// decides that, and its place in the drawing order, so that it is there when
/// it moves into view and stays under what is painted over it.
pub(crate) fn try_insert(
    scene: &mut Scene,
    mut sprite: MonochromeSprite,
    animation: &SpriteAnimation,
) -> bool {
    let reach = sprite_reach(&sprite, animation);
    if reach.is_empty() {
        return false;
    }
    if !scene.record_in_layer(PrimitiveKind::MonochromeSprite, reach) {
        let index = scene.len();
        sprite.order = crate::fast::beyond_window::bands::order(scene, reach, index);
        scene.monochrome_sprites.push(sprite);
    }
    scene
        .paint_operations
        .push(PaintOperation::Primitive(Primitive::MonochromeSprite(
            sprite,
        )));
    true
}

/// Inserts into `scene` `primitive`, one of the operations of `source`, moved
/// by `delta`: as it is turned now if it moves.
pub(crate) fn insert_posed(
    scene: &mut Scene,
    primitive: &Primitive,
    source: &Scene,
    delta: Point<ScaledPixels>,
) {
    let Some(animation) = animation_of(primitive, &source.animations) else {
        return scene.insert_primitive(layer_scene::translate_primitive(primitive, delta));
    };
    let animation = moved(animation, delta);
    if let Primitive::MonochromeSprite(mut sprite) =
        layer_scene::translate_primitive(primitive, delta)
    {
        let pose = animation.transformation.at(source.fast_animated_to.0);
        sprite.transformation = pose.into_matrix(animation.center, animation.scale_factor);
        sprite.color = sprite.color.opacity(pose.alpha_factor());
        try_insert(scene, sprite, &animation);
    }
}

impl Scene {
    /// Whether any of the operations `ranges` draws a sprite that moves.
    pub(crate) fn animates(&self, ranges: &[Range<usize>]) -> bool {
        !self.animations.is_empty()
            && ranges
                .iter()
                .flat_map(|range| &self.paint_operations[range.clone()])
                .any(|operation| {
                    matches!(operation, PaintOperation::Primitive(primitive)
                        if animation_of(primitive, &self.animations).is_some())
                })
    }
}
