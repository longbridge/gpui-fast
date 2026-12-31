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
    fast::{
        layers::{paint::Viewports, scene as layer_scene},
        scene::ScenePurpose,
    },
    point, px,
    scene::{PaintOperation, Primitive, SpriteAnimation, SpriteAnimationId},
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

/// A recording of a row's `operations` whose sprites move by `animations`,
/// from [`of_row`].
pub(crate) fn row_scene(
    mut operations: Vec<PaintOperation>,
    animations: Vec<(usize, SpriteAnimation)>,
) -> Scene {
    let mut scene = Scene::default();
    for (ix, animation) in animations {
        if let PaintOperation::Primitive(Primitive::MonochromeSprite(sprite)) = &mut operations[ix]
        {
            sprite.animation = SpriteAnimationId(scene.animations.len() as u32);
            scene.animations.push(animation);
        }
    }
    scene.paint_operations = operations;
    scene
}

/// Every pixel `primitive`, painted in a scene with `animations`, can draw
/// over as it moves, or `None` for one that does not.
pub(crate) fn reach(
    primitive: &Primitive,
    animations: &[SpriteAnimation],
) -> Option<Bounds<ScaledPixels>> {
    animation_of(primitive, animations).map(|animation| sprite_reach(primitive, animation))
}

fn sprite_reach(primitive: &Primitive, animation: &SpriteAnimation) -> Bounds<ScaledPixels> {
    let scale_factor = animation.scale_factor;
    let center = animation.center.scale(scale_factor);
    let bounds = primitive.bounds();
    // However far it is turned, no corner gets further from the center it
    // turns about than this. A pixel more for its smoothed edge.
    let far = |min: ScaledPixels, max: ScaledPixels, center: ScaledPixels| {
        (min.0 - center.0).abs().max((max.0 - center.0).abs())
    };
    let end = bounds.bottom_right();
    let radius = far(bounds.origin.x, end.x, center.x).hypot(far(bounds.origin.y, end.y, center.y));
    let transformation = &animation.transformation;
    let around = [transformation.from, transformation.to].map(|pose| {
        let center = center + pose.translate.scale(scale_factor);
        (center, pose.scale.width.abs().max(pose.scale.height.abs()))
    });
    let scale = around[0].1.max(around[1].1);
    let radius = ScaledPixels(radius * scale + 1.);
    let [from, to] = around.map(|(center, _)| {
        Bounds::from_corners(
            center - point(radius, radius),
            center + point(radius, radius),
        )
    });
    from.union(&to).intersect(&primitive.content_mask().bounds)
}

/// Inserts `sprite`, which moves by `animation`, into `scene`, and returns
/// whether it was kept rather than clipped away. It takes its place in the
/// drawing order with all it can reach as it moves, so that it stays under
/// what is painted over it.
pub(crate) fn try_insert(
    scene: &mut Scene,
    sprite: MonochromeSprite,
    animation: &SpriteAnimation,
) -> bool {
    let primitive = Primitive::from(sprite);
    if !scene.fast_top_level() || scene.fast_purpose == ScenePurpose::RowRecording {
        return scene.try_insert_primitive(primitive);
    }
    let bounds = primitive.clipped_bounds();
    if bounds.is_empty() {
        return false;
    }
    let bounds = bounds.union(&sprite_reach(&primitive, animation));
    let index = scene.len();
    let order = crate::fast::beyond_window::bands::order(scene, bounds, index);
    scene.fast_push_painted(&primitive, order);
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
