//! Float data a world module hands its materials with `write_data_texture`,
//! during `world_step` or `world_render_output`.
//!
//! A world has [`MAX_DATA_TEXTURE_SLOTS`] slots. Each holds one `RGBA32F`
//! texture of at most [`MAX_DATA_TEXTURE_BYTES`], the same limit the
//! renderer's data textures ([`crate::pass3d::ResourceTextureStore::insert_data`])
//! keep, so every texture a module writes can be uploaded as it stands. A
//! write replaces its slot whole once the call that made it returns; a call
//! that traps leaves every slot as it was, and ends the world with them.
//!
//! Values that are not finite are stored as `0.0`, as the renderer's data
//! textures store them, so no shader ever reads NaN or infinity from a
//! module; [`DynamicTextureData::sanitized_values`] counts them.

use std::sync::Arc;

pub use crate::pass3d::MAX_DATA_TEXTURE_BYTES;

use super::host_api::{HOST_ERR_BUDGET_EXCEEDED, HOST_ERR_INVALID_INPUT, HOST_ERR_OUT_OF_RANGE};

/// How many data textures a world may hold at once.
pub const MAX_DATA_TEXTURE_SLOTS: usize = 4;

/// Bytes per texel: four `f32`.
pub const DATA_TEXTURE_TEXEL_BYTES: usize = 16;

/// Disjoint top-16-bit tag for world-module dynamic data textures registered in
/// [`crate::pass3d::ResourceTextureStore`] (kept separate from bundle shaders `0x5EB5`,
/// bundle assets `0x5EBA`, and custom particle sprites `0x5EBC`).
pub const WORLD_DATA_TEXTURE_RESOURCE_TAG: u64 = 0x5EBD;

/// Deterministic [`seeddesk_scene::ResourceId`] for world-module data texture `slot`
/// (`0..MAX_DATA_TEXTURE_SLOTS`), or `None` when `slot` is out of range.
#[must_use]
pub const fn world_data_texture_resource_id(slot: u32) -> Option<seeddesk_scene::ResourceId> {
    if (slot as usize) < MAX_DATA_TEXTURE_SLOTS {
        Some(seeddesk_scene::ResourceId(
            (WORLD_DATA_TEXTURE_RESOURCE_TAG << 48) | (slot as u64),
        ))
    } else {
        None
    }
}

/// One slot's texture, never changed once written: a later write replaces it.
#[derive(Clone, Debug, PartialEq)]
pub struct DynamicTextureData {
    pub slot: u32,
    pub width: u32,
    pub height: u32,
    /// Row-major texels, every value finite.
    pub texels: Vec<[f32; 4]>,
    /// Moves with every write any slot of this world takes, counted from 1,
    /// so a renderer uploads a slot again only when it changed.
    pub revision: u64,
    /// How many values were not finite and are held as `0.0`.
    pub sanitized_values: u32,
}

/// Every slot of a world, empty until written.
pub type DataTextureSlots = [Option<Arc<DynamicTextureData>>; MAX_DATA_TEXTURE_SLOTS];

/// Writes one call made, the newest per slot, not yet numbered.
pub(crate) type PendingDataTextures = [Option<DynamicTextureData>; MAX_DATA_TEXTURE_SLOTS];

/// Checks a `write_data_texture` request before memory is read, answering its
/// byte length or the host error the call returns.
pub(crate) fn check_data_texture_request(
    slot: u32,
    width: u32,
    height: u32,
    len_bytes: u32,
) -> Result<usize, i32> {
    if slot as usize >= MAX_DATA_TEXTURE_SLOTS {
        return Err(HOST_ERR_OUT_OF_RANGE);
    }
    if width == 0 || height == 0 {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    let len = len_bytes as usize;
    // Two u32 sides multiply within u64; the texel count is held to the
    // limit before it is turned into bytes, so nothing overflows.
    let texels = u64::from(width) * u64::from(height);
    let most_texels = (MAX_DATA_TEXTURE_BYTES / DATA_TEXTURE_TEXEL_BYTES) as u64;
    if len > MAX_DATA_TEXTURE_BYTES || texels > most_texels {
        return Err(HOST_ERR_BUDGET_EXCEEDED);
    }
    if texels * DATA_TEXTURE_TEXEL_BYTES as u64 != len as u64 {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    Ok(len)
}

/// Decodes little-endian `RGBA32F` texels from `bytes`, a whole number of
/// texels, holding every value that is not finite as `0.0`.
pub(crate) fn decode_data_texture(
    slot: u32,
    width: u32,
    height: u32,
    bytes: &[u8],
) -> DynamicTextureData {
    let mut sanitized_values = 0u32;
    let texels = bytes
        .as_chunks::<DATA_TEXTURE_TEXEL_BYTES>()
        .0
        .iter()
        .map(|texel| {
            let mut out = [0.0f32; 4];
            for (value, raw) in out.iter_mut().zip(texel.as_chunks::<4>().0) {
                let read = f32::from_le_bytes(*raw);
                if read.is_finite() {
                    *value = read;
                } else {
                    sanitized_values += 1;
                }
            }
            out
        })
        .collect();
    DynamicTextureData {
        slot,
        width,
        height,
        texels,
        revision: 0,
        sanitized_values,
    }
}

/// Numbers `pending`'s writes from `revision` on and puts them in `slots`.
pub(crate) fn commit_data_textures(
    slots: &mut DataTextureSlots,
    revision: &mut u64,
    pending: PendingDataTextures,
) {
    for (slot, written) in slots.iter_mut().zip(pending) {
        if let Some(mut written) = written {
            *revision = revision.wrapping_add(1);
            written.revision = *revision;
            *slot = Some(Arc::new(written));
        }
    }
}
