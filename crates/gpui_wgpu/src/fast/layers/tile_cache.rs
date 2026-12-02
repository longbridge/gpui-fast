//! The textures scroll layer tiles are rasterized into, kept from frame to
//! frame so that a frame that only scrolled draws them again without
//! rasterizing anything.
//!
//! A tile's texture holds the layer's content of one generation. The core
//! bumps a layer's generation whenever it repaints the content and lists the
//! tiles whose pixels changed (`LayerFrame::dirty_tiles`); every other tile
//! of the previous generation stays as it is. A tile the cache has missed a
//! generation of could have changed in it, so it is rasterized again.
//!
//! Textures are never drawn into while a frame in flight may still sample
//! them (the GL driver would stall or copy): a tile rasterized again takes a
//! texture from the pool, and the one it held goes to the pool to be reused
//! [`RETIRE_FRAMES`] frames later, as do the textures of evicted tiles. The
//! pool is topped up a little at a time, so that a scroll does not create
//! textures after its first frames.

use collections::{FxHashMap, FxHashSet};
use gpui::{LayerFrame, LayerKey, SceneLayers, TileCoord};

use crate::fast::frame::FrameTarget;

/// How much tile texture memory a window keeps, by default (spec §5.6).
pub(crate) const DEFAULT_BUDGET_BYTES: u64 = 64 * 1024 * 1024;

/// Frames a layer that no frame composites keeps its tiles for; the core
/// drops such a layer after as many.
const LAYER_KEEP_FRAMES: u64 = 120;

/// Frames a tile no frame composites or rasterizes is kept for.
const TILE_KEEP_FRAMES: u64 = 120;

/// Textures of released tiles kept for new tiles to reuse, at most.
const POOL_LIMIT: usize = 24;

/// How many textures the pool tops itself up to, when a layer's tiles are
/// composited: what a scroll that rasterizes a tile a frame needs ahead of
/// the frames that still sample the textures it replaces.
const POOL_TARGET: usize = 6;

/// How many textures a frame creates for the pool at most, beyond the ones
/// its tiles need.
const POOL_TOP_UP_PER_FRAME: usize = 2;

/// Frames a texture that a tile let go of waits before a tile is
/// rasterized into it: a frame in flight may still sample it.
const RETIRE_FRAMES: u64 = 3;

/// A window's scroll layer tiles.
pub(crate) struct TileCache {
    tiles: FxHashMap<(LayerKey, TileCoord), Tile>,
    layers: FxHashMap<LayerKey, SeenLayer>,
    pool: Vec<Pooled>,
    frame: u64,
    budget_bytes: u64,
}

impl Default for TileCache {
    fn default() -> Self {
        Self {
            tiles: FxHashMap::default(),
            layers: FxHashMap::default(),
            pool: Vec::new(),
            frame: 0,
            budget_bytes: DEFAULT_BUDGET_BYTES,
        }
    }
}

struct Tile {
    /// The generation of the content the texture holds, or will hold once
    /// this frame's rasterization runs.
    generation: u64,
    /// The size of the tile, in device pixels.
    size: (u32, u32),
    valid: bool,
    /// The last frame that composited or rasterized the tile.
    last_used: u64,
    texture: Option<TileTexture>,
}

struct SeenLayer {
    generation: u64,
    last_frame: u64,
}

pub(crate) struct TileTexture {
    size: (u32, u32),
    /// Read back by the pixel tests; the view keeps it alive otherwise.
    #[cfg_attr(not(test), allow(dead_code))]
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// A texture no tile holds.
struct Pooled {
    texture: TileTexture,
    /// The first frame a tile may be rasterized into it.
    free_at: u64,
}

fn tile_bytes(size: (u32, u32)) -> u64 {
    size.0 as u64 * size.1 as u64 * 4
}

impl TileCache {
    /// The texture of `tile` of `layer`, if the cache holds its content.
    pub(crate) fn texture(&self, layer: LayerKey, tile: TileCoord) -> Option<&wgpu::TextureView> {
        self.tiles
            .get(&(layer, tile))
            .filter(|tile| tile.valid)
            .and_then(|tile| tile.texture.as_ref())
            .map(|texture| &texture.view)
    }

    #[cfg(test)]
    pub(crate) fn tile_texture(&self, layer: LayerKey, tile: TileCoord) -> Option<&wgpu::Texture> {
        self.tiles
            .get(&(layer, tile))
            .filter(|tile| tile.valid)
            .and_then(|tile| tile.texture.as_ref())
            .map(|texture| &texture.texture)
    }

    #[cfg(test)]
    pub(crate) fn holds(&self, layer: LayerKey, tile: TileCoord) -> bool {
        self.tiles
            .get(&(layer, tile))
            .is_some_and(|tile| tile.valid)
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.tiles.is_empty() && self.layers.is_empty() && self.pool.is_empty()
    }

    /// Starts a frame that composites the tiles `composited` of the layers in
    /// `layers`. Returns the tiles to rasterize before they are drawn, each
    /// with the index of its layer in `layers.frames`: every composited tile
    /// the cache does not hold, or holds from an older generation. A dirty
    /// tile the frame does not composite is only marked stale, and waits
    /// until a frame shows it: a scrolling list dirties the tiles at the edge
    /// of its overscan on most frames. They count as held from here on.
    pub(crate) fn begin_frame(
        &mut self,
        layers: &SceneLayers,
        composited: impl Iterator<Item = (LayerKey, TileCoord)>,
    ) -> Vec<(usize, TileCoord)> {
        self.frame += 1;
        let frame = self.frame;
        let mut planned = FxHashSet::default();

        for layer in &layers.frames {
            let seen = self.layers.entry(layer.key).or_insert(SeenLayer {
                generation: layer.generation.wrapping_sub(2),
                last_frame: frame,
            });
            seen.last_frame = frame;
            if seen.generation == layer.generation {
                continue;
            }
            let previous = seen.generation;
            let consecutive = previous.wrapping_add(1) == layer.generation;
            seen.generation = layer.generation;
            let dirty: FxHashSet<TileCoord> = layer.dirty_tiles.iter().copied().collect();
            for ((key, coord), tile) in &mut self.tiles {
                if *key != layer.key {
                    continue;
                }
                if consecutive
                    && tile.valid
                    && tile.generation == previous
                    && tile.size == size_of_layer(layer)
                    && !dirty.contains(coord)
                {
                    tile.generation = layer.generation;
                } else {
                    tile.valid = false;
                }
            }
        }

        let mut indices = FxHashMap::default();
        for (index, layer) in layers.frames.iter().enumerate() {
            indices.insert(layer.key, index);
        }
        for (key, coord) in composited {
            let Some(&index) = indices.get(&key) else {
                debug_assert!(false, "a composited layer tile has no layer frame");
                continue;
            };
            let layer = &layers.frames[index];
            match self.tiles.get_mut(&(key, coord)) {
                Some(tile)
                    if tile.valid
                        && tile.generation == layer.generation
                        && tile.size == size_of_layer(layer) =>
                {
                    tile.last_used = frame;
                }
                _ => {
                    planned.insert((index, coord));
                }
            }
        }

        let mut planned: Vec<(usize, TileCoord)> = planned.into_iter().collect();
        planned.sort();
        for &(index, coord) in &planned {
            let layer = &layers.frames[index];
            let tile = self.tiles.entry((layer.key, coord)).or_insert(Tile {
                generation: layer.generation,
                size: size_of_layer(layer),
                valid: false,
                last_used: frame,
                texture: None,
            });
            tile.generation = layer.generation;
            tile.size = size_of_layer(layer);
            tile.valid = true;
            tile.last_used = frame;
        }

        self.drop_unseen_layers();
        planned
    }

    /// Releases the tiles of layers no frame has composited for a while.
    fn drop_unseen_layers(&mut self) {
        let frame = self.frame;
        let gone: Vec<LayerKey> = self
            .layers
            .iter()
            .filter(|(_, seen)| seen.last_frame + LAYER_KEEP_FRAMES < frame)
            .map(|(key, _)| *key)
            .collect();
        if gone.is_empty() {
            return;
        }
        for key in &gone {
            self.layers.remove(key);
        }
        let released: Vec<(LayerKey, TileCoord)> = self
            .tiles
            .keys()
            .filter(|(key, _)| gone.contains(key))
            .copied()
            .collect();
        for key in released {
            if let Some(texture) = self.tiles.remove(&key).and_then(|tile| tile.texture) {
                self.retire(texture);
            }
        }
    }

    /// Lets go of `texture`: it goes to the pool, to be reused once the
    /// frames that may still sample it are done, unless the pool is full.
    fn retire(&mut self, texture: TileTexture) {
        self.pool.push(Pooled {
            texture,
            free_at: self.frame + RETIRE_FRAMES,
        });
        while self.pool.len() > POOL_LIMIT {
            // The one that has waited longest is the cheapest to drop.
            let oldest = self
                .pool
                .iter()
                .enumerate()
                .min_by_key(|(_, pooled)| pooled.free_at)
                .map(|(position, _)| position)
                .expect("a pool over its limit has textures");
            self.pool.swap_remove(oldest);
        }
    }

    /// Releases tiles, least recently used first, until the tiles and the
    /// pool fit in `budget_bytes`, and the tiles nothing has composited or
    /// rasterized for [`TILE_KEEP_FRAMES`] frames whatever the budget. Tiles
    /// this frame composites or rasterizes are kept even when they alone
    /// exceed the budget.
    pub(crate) fn evict_to_budget(&mut self, budget_bytes: u64) {
        let frame = self.frame;
        let old: Vec<(LayerKey, TileCoord)> = self
            .tiles
            .iter()
            .filter(|(_, tile)| tile.last_used + TILE_KEEP_FRAMES < frame)
            .map(|((key, coord), _)| (*key, *coord))
            .collect();
        for key in old {
            if let Some(texture) = self.tiles.remove(&key).and_then(|tile| tile.texture) {
                self.retire(texture);
            }
        }
        let mut bytes: u64 = self
            .tiles
            .values()
            .filter(|tile| tile.valid || tile.texture.is_some())
            .map(|tile| tile_bytes(tile.size))
            .sum::<u64>()
            + self
                .pool
                .iter()
                .map(|pooled| tile_bytes(pooled.texture.size))
                .sum::<u64>();
        while bytes > budget_bytes {
            // The pool's textures first, those free the soonest last.
            let Some(position) = self
                .pool
                .iter()
                .enumerate()
                .max_by_key(|(_, pooled)| pooled.free_at)
                .map(|(position, _)| position)
            else {
                break;
            };
            let pooled = self.pool.swap_remove(position);
            bytes -= tile_bytes(pooled.texture.size);
        }
        if bytes <= budget_bytes {
            return;
        }
        let mut candidates: Vec<(u64, LayerKey, TileCoord)> = self
            .tiles
            .iter()
            .filter(|(_, tile)| tile.last_used != self.frame)
            .map(|((key, coord), tile)| (tile.last_used, *key, *coord))
            .collect();
        candidates.sort_by_key(|&(last_used, key, coord)| (last_used, key.0, coord));
        for (_, key, coord) in candidates {
            if bytes <= budget_bytes {
                break;
            }
            if let Some(tile) = self.tiles.remove(&(key, coord))
                && (tile.valid || tile.texture.is_some())
            {
                bytes -= tile_bytes(tile.size);
                // The evicted texture is not kept: the budget is what to fit.
                drop(tile.texture);
            }
        }
    }

    /// Releases every tile and texture, as when the window's size or scale,
    /// or its GPU device, changes.
    pub(crate) fn clear(&mut self) {
        self.tiles.clear();
        self.layers.clear();
        self.pool.clear();
    }

    /// Gives every tile in `planned` a texture, fits the cache in its
    /// budget, and tops up the pool. A tile rasterized again takes another
    /// texture than the one it held, which waits in the pool for the frames
    /// that may still sample it.
    pub(crate) fn prepare(
        &mut self,
        target: &FrameTarget,
        layers: &SceneLayers,
        planned: &[(usize, TileCoord)],
    ) {
        self.evict_to_budget(self.budget_bytes);
        let frame = self.frame;
        for &(index, coord) in planned {
            let layer = &layers.frames[index];
            let size = size_of_layer(layer);
            let Some(tile) = self.tiles.get_mut(&(layer.key, coord)) else {
                continue;
            };
            let old = tile.texture.take();
            let texture = match self
                .pool
                .iter()
                .enumerate()
                .filter(|(_, pooled)| pooled.texture.size == size && pooled.free_at <= frame)
                .min_by_key(|(_, pooled)| pooled.free_at)
                .map(|(position, _)| position)
            {
                Some(position) => self.pool.swap_remove(position).texture,
                None => create_tile_texture(target.device, target.format, size),
            };
            // `tile` borrows the map; `retire` borrows the pool.
            if let Some(tile) = self.tiles.get_mut(&(layer.key, coord)) {
                tile.texture = Some(texture);
            }
            if let Some(old) = old {
                self.retire(old);
            }
        }
        self.top_up_pool(target, layers);
    }

    /// Creates a few textures for the pool while a layer's tiles are being
    /// composited and it holds fewer than [`POOL_TARGET`] that are free or
    /// soon will be, so that rasterizing a tile later does not create one.
    fn top_up_pool(&mut self, target: &FrameTarget, layers: &SceneLayers) {
        let Some(size) = layers
            .frames
            .iter()
            .find(|layer| layer.tile_size != 0)
            .map(size_of_layer)
        else {
            return;
        };
        let mut made = 0;
        while made < POOL_TOP_UP_PER_FRAME
            && self
                .pool
                .iter()
                .filter(|pooled| pooled.texture.size == size)
                .count()
                < POOL_TARGET
            && self.tile_bytes_held() + self.pool_bytes() + tile_bytes(size) <= self.budget_bytes
        {
            let texture = create_tile_texture(target.device, target.format, size);
            self.pool.push(Pooled {
                texture,
                free_at: 0,
            });
            made += 1;
        }
    }

    fn tile_bytes_held(&self) -> u64 {
        self.tiles
            .values()
            .filter(|tile| tile.texture.is_some())
            .map(|tile| tile_bytes(tile.size))
            .sum()
    }

    fn pool_bytes(&self) -> u64 {
        self.pool
            .iter()
            .map(|pooled| tile_bytes(pooled.texture.size))
            .sum()
    }
}

/// The size of a tile of `layer`, in device pixels.
fn size_of_layer(layer: &LayerFrame) -> (u32, u32) {
    (layer.tile_width(), layer.tile_height())
}

fn create_tile_texture(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    size: (u32, u32),
) -> TileTexture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scroll_layer_tile"),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    TileTexture {
        size,
        texture,
        view,
    }
}
