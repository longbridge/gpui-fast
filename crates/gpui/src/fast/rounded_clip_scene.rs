//! Transport rounded clip groups through the existing renderer layer graph.
//! No public primitive or ContentMask layout changes. Texture ids in
//! 0xF1000000.. identify clip groups, not atlas sprites or scroll tiles. Such a
//! group's LayerFrame has tile_size=0 and contains its drawable scene plus
//! a geometry LayerFrame (key u32::MAX). Horizontal radii are on the group
//! sprite and vertical radii occupy that frame's background RGBA, in
//! TL/TR/BR/BL order. This frame is metadata and is never composited.
//! Renderers evaluate the independent padding edges in colour fragments;
//! rounded groups do not allocate intermediate render targets.

use std::{mem, time::Duration};

use crate::fast::{
    rounded_clip::{ClipOperation, Shape},
    timed_sprites,
};
use crate::{
    AtlasTextureId, AtlasTextureKind, AtlasTile, ContentMask, LayerContent, LayerFrame, LayerKey,
    PolychromeSprite, Primitive, Rgba, ScaledPixels, Scene, TileId, bounds_tree::BoundsTree,
    scene::PaintOperation,
};

const CLIP_TEXTURE_BASE: u32 = 0xF100_0000;
const GEOMETRY_KEY: LayerKey = LayerKey(u32::MAX);

/// Materialize private paint scopes as existing, renderer-readable layer
/// objects. Preserve the original operation stream for retained paint ranges.
pub(crate) fn compile(scene: &mut Scene) {
    if scene.fast_rounded_clip.scopes.is_empty() || scene.fast_rounded_clip.compiled {
        return;
    }
    // The platform reads the original placements for layout, stacking, and
    // input. Only the renderer traverses holes inside clip groups.
    scene.native_views.sort_by_key(|view| view.order);
    scene.keep_first_painted_native_views();
    let operations = mem::take(&mut scene.paint_operations);
    // The operations name animations by their place in this list, and are
    // replayed from the compiled scene, so the root keeps the list whole. The
    // places of the root's own sprites are found again when it is finished.
    let mut animations = mem::take(&mut scene.animations);
    for animation in &mut animations {
        animation.sprite_index = usize::MAX;
    }
    let layers: Vec<LayerFrame> = scene
        .layers
        .frames
        .iter()
        .filter(|frame| frame.tile_size != 0)
        .cloned()
        .collect();
    // Each clip scene orders its primitives with the tree the clip opened
    // at the same place had last frame, so the tree is replayed.
    let mut trees = mem::take(&mut scene.fast_rounded_clip.trees);
    let new_scene = |tree| {
        let mut scene = Scene::default();
        scene.layers.frames = layers.clone();
        scene.primitive_bounds = tree;
        scene
    };
    let mut opened = 0;
    let mut slots = Vec::new();
    // The root's primitives and replayed operations go into storage kept
    // from earlier frames.
    let mut root = Scene::default();
    root.layers.frames.clone_from(&layers);
    root.primitive_bounds = trees.take(None);
    root.paint_operations = mem::take(&mut scene.fast_rounded_clip.replayed);
    reuse_primitive_storage(&mut root, scene);
    let mut stack = vec![root];
    let mut shapes = Vec::new();
    let mut redundant = Vec::new();
    // What popups painted goes in their bands again (see
    // `fast::beyond_window::bands`).
    let popups = mem::take(&mut scene.fast_popups);
    for (index, operation) in operations.iter().enumerate() {
        if !popups.operations.is_empty() {
            stack[0].fast_popups.forced = Some(popups.operations.band_at(index));
        }
        match operation {
            PaintOperation::FastRoundedClip(ClipOperation::Begin(shape)) => {
                let already_active = shapes.contains(shape);
                redundant.push(already_active);
                shapes.push(*shape);
                if !already_active {
                    stack.push(new_scene(trees.take(Some(opened))));
                    slots.push(opened);
                    opened += 1;
                }
            }
            PaintOperation::FastRoundedClip(ClipOperation::End) => {
                let shape = shapes.pop().expect("balanced rounded clips");
                if redundant.pop().expect("rounded clip ownership") {
                    continue;
                }
                let mut child = stack.pop().expect("rounded clip scene");
                let slot = slots.pop().expect("rounded clip tree");
                trees.put(Some(slot), mem::take(&mut child.primitive_bounds));
                if child.is_empty() {
                    continue;
                }
                child.layers.frames.push(geometry(shape));
                child.finish();
                let parent = stack.last_mut().expect("parent rounded clip scene");
                let key = LayerKey(0x0100_0000 + parent.layers.frames.len() as u32);
                parent.layers.frames.push(LayerFrame {
                    key,
                    generation: 0,
                    background: Rgba::default(),
                    tile_size: 0,
                    content: LayerContent::from(child),
                    dirty_tiles: Vec::new(),
                });
                parent.insert_primitive(PolychromeSprite {
                    order: 0,
                    pad: 0,
                    grayscale: false.into(),
                    opacity: 1.,
                    bounds: shape.bounds,
                    content_mask: ContentMask {
                        bounds: shape.bounds,
                    },
                    corner_radii: shape.radii.map(|radius| radius.width),
                    tile: AtlasTile {
                        texture_id: AtlasTextureId {
                            index: CLIP_TEXTURE_BASE + key.0 - 0x0100_0000,
                            kind: AtlasTextureKind::Polychrome,
                        },
                        tile_id: TileId(0),
                        padding: 0,
                        bounds: Default::default(),
                    },
                });
            }
            PaintOperation::Primitive(Primitive::NativeView(view)) => {
                // AppKit hosts one occurrence of each view. Keep its first paint
                // across sibling clip groups as well as within any one scene.
                if scene
                    .native_views
                    .iter()
                    .any(|first| first.id == view.id && first.hitbox_id == view.hitbox_id)
                {
                    stack.last_mut().unwrap().insert_primitive(*view);
                }
            }
            PaintOperation::Primitive(Primitive::MonochromeSprite(sprite))
                if let Some(animation) = animations.get(sprite.animation.0 as usize) =>
            {
                if let [root] = stack.as_mut_slice() {
                    // The scene keeps its animations, and the sprite's place
                    // among them.
                    timed_sprites::try_insert(root, *sprite, animation);
                    continue;
                }
                // Each clip scene moves the sprites it draws.
                scene.fast_rounded_clip.animated = true;
                for clip in &mut stack[1..] {
                    clip.fast_rounded_clip.animated = true;
                }
                stack
                    .last_mut()
                    .unwrap()
                    .insert_animated_sprite(*sprite, *animation);
            }
            PaintOperation::Primitive(primitive) => stack
                .last_mut()
                .unwrap()
                .insert_primitive(primitive.clone()),
            PaintOperation::StartLayer(bounds) => stack.last_mut().unwrap().push_layer(*bounds),
            PaintOperation::EndLayer => stack.last_mut().unwrap().pop_layer(),
        }
    }
    assert!(
        shapes.is_empty() && stack.len() == 1,
        "balanced rounded clips"
    );
    let mut compiled = stack.pop().unwrap();
    // The scene keeps the operations it was painted with; the replayed ones
    // are only kept for their storage.
    let mut replayed = mem::replace(&mut compiled.paint_operations, operations);
    replayed.clear();
    compiled.fast_popups = popups;
    compiled.animations = animations;
    compiled.fast_rounded_clip = mem::take(&mut scene.fast_rounded_clip);
    // The scene keeps the tree it was painted with, for the next paint.
    let root = mem::replace(
        &mut compiled.primitive_bounds,
        mem::take(&mut scene.primitive_bounds),
    );
    trees.put(None, root);
    compiled.fast_rounded_clip.trees = trees;
    compiled.fast_rounded_clip.replayed = replayed;
    if scene.native_views.len() != compiled.native_views.len() {
        let mut direct = mem::replace(
            &mut compiled.native_views,
            mem::take(&mut scene.native_views),
        );
        direct.sort_by_key(|view| view.order);
        let indices = direct
            .iter()
            .map(|view| {
                compiled
                    .native_views
                    .iter()
                    .position(|placement| {
                        placement.id == view.id && placement.hitbox_id == view.hitbox_id
                    })
                    .expect("every directly drawn native view has a placement")
            })
            .collect();
        compiled.fast_rounded_clip.native_batches =
            Some(Box::new(NativeBatches { direct, indices }));
    }
    compiled.fast_rounded_clip.compiled = true;
    compiled.sort_scratch = mem::take(&mut scene.sort_scratch);
    *scene = compiled;
}

/// Moves the animated sprites in the clip groups of `scene`, as
/// [`Scene::advance_animations`] moves the ones it draws itself.
pub(crate) fn advance_animations(scene: &mut Scene, elapsed: Duration) {
    if !scene.fast_rounded_clip.animated {
        return;
    }
    for frame in &mut scene.layers.frames {
        if frame.tile_size != 0 || frame.key == GEOMETRY_KEY {
            continue;
        }
        let clip = frame.content.scene_mut();
        debug_assert!(clip.is_some(), "a clip group is only held by its scene");
        if let Some(clip) = clip {
            clip.advance_animations(elapsed);
        }
    }
}

/// Give `root` the primitive vectors of `scene`, emptied. The window clears
/// a scene and paints it again every other frame, so its vectors already
/// have the capacity the compiled scene grows to; building into fresh ones
/// would reallocate them from empty each frame, and drop the old ones.
fn reuse_primitive_storage(root: &mut Scene, scene: &mut Scene) {
    macro_rules! reuse {
        ($($field:ident),*) => {$(
            mem::swap(&mut root.$field, &mut scene.$field);
            root.$field.clear();
        )*};
    }
    reuse!(
        shadows,
        quads,
        paths,
        underlines,
        monochrome_sprites,
        subpixel_sprites,
        polychrome_sprites,
        surfaces
    );
}

/// The bounds trees of the scenes `compile` builds: the root scene's, and
/// each clip's by the order the clips are opened in.
#[derive(Default)]
pub(crate) struct ClipTrees {
    root: BoundsTree<ScaledPixels>,
    clips: Vec<BoundsTree<ScaledPixels>>,
}

impl ClipTrees {
    /// The tree of the root (`None`) or of the clip opened `slot`th, cleared
    /// so that it replays what it was given last time.
    fn take(&mut self, slot: Option<usize>) -> BoundsTree<ScaledPixels> {
        let mut tree = match slot {
            None => mem::take(&mut self.root),
            Some(slot) => self.clips.get_mut(slot).map(mem::take).unwrap_or_default(),
        };
        tree.clear();
        tree
    }

    fn put(&mut self, slot: Option<usize>, tree: BoundsTree<ScaledPixels>) {
        match slot {
            None => self.root = tree,
            Some(slot) => {
                if self.clips.len() <= slot {
                    self.clips.resize_with(slot + 1, Default::default);
                }
                self.clips[slot] = tree;
            }
        }
    }
}

/// A clip's child scene draws its own native view holes. The root retains
/// all placements in upstream draw order for platform layout and input, and
/// emits GPU batches for just the views directly painted into that scene.
pub(crate) struct NativeBatches {
    direct: Vec<crate::PaintNativeView>,
    indices: Vec<usize>,
}

pub(crate) fn native_batches(scene: &Scene) -> (&[crate::PaintNativeView], Option<&[usize]>) {
    match scene.fast_rounded_clip.native_batches.as_deref() {
        Some(batches) => (&batches.direct, Some(&batches.indices)),
        None => (&scene.native_views, None),
    }
}

fn geometry(shape: Shape) -> LayerFrame {
    let r = shape.radii;
    LayerFrame {
        key: GEOMETRY_KEY,
        generation: 0,
        // Private analytic geometry: horizontal radii are on the group sprite;
        // this non-composited frame carries the corresponding vertical radii.
        background: Rgba {
            r: r.top_left.height.0,
            g: r.top_right.height.0,
            b: r.bottom_right.height.0,
            a: r.bottom_left.height.0,
        },
        tile_size: 0,
        content: Scene::default().into(),
        dirty_tiles: Vec::new(),
    }
}
