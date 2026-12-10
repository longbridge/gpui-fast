//! How the GLES 2 renderer changes the sprite atlas: no array layers and no
//! `R8Unorm` sampling, so monochrome sprites are stored as RGBA.

use gpui::AtlasTextureKind;
use std::sync::Arc;

pub(crate) fn is_sm2(adapter: &wgpu::Adapter) -> bool {
    adapter.get_downlevel_capabilities().shader_model == wgpu::ShaderModel::Sm2
}

pub(crate) fn from_context(
    context: &crate::WgpuContext,
    new: fn(Arc<wgpu::Device>, Arc<wgpu::Queue>, wgpu::TextureFormat) -> crate::WgpuAtlas,
) -> crate::WgpuAtlas {
    let atlas = new(
        context.device.clone(),
        context.queue.clone(),
        context.color_texture_format(),
    );
    atlas.set_fast_gles2(is_sm2(&context.adapter));
    atlas
}

pub(crate) fn from_limits(device: &wgpu::Device) -> bool {
    device.limits().max_texture_array_layers <= 6
}

pub(crate) fn monochrome_format(gles2: bool) -> wgpu::TextureFormat {
    if gles2 {
        wgpu::TextureFormat::Rgba8Unorm
    } else {
        wgpu::TextureFormat::R8Unorm
    }
}

/// The bytes to upload for a monochrome sprite when the atlas stores it as RGBA.
pub(crate) fn upload_data(gles2: bool, kind: AtlasTextureKind, bytes: &[u8]) -> Option<Vec<u8>> {
    (gles2 && kind == AtlasTextureKind::Monochrome).then(|| {
        bytes
            .iter()
            .flat_map(|value| [*value, *value, *value, 255])
            .collect()
    })
}

pub(crate) fn texture_size(texture: &wgpu::Texture) -> [f32; 2] {
    [texture.width() as f32, texture.height() as f32]
}
