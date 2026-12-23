//! Float data a world hands its materials.

use crate::{
    ffi, HostError, DATA_TEXTURE_TEXEL_BYTES, MAX_DATA_TEXTURE_SLOTS, MAX_DATA_TEXTURE_TEXELS,
};

/// Writes `texels`, row-major `RGBA32F`, into `slot`. It replaces the slot
/// whole once the running export returns. Values that are not finite count as 0.
pub fn write_data_texture(
    slot: u32,
    width: u32,
    height: u32,
    texels: &[f32],
) -> Result<(), HostError> {
    if slot as usize >= MAX_DATA_TEXTURE_SLOTS {
        return Err(HostError::OutOfRange);
    }
    if width == 0 || height == 0 {
        return Err(HostError::InvalidInput);
    }
    let count = u64::from(width) * u64::from(height);
    if count > MAX_DATA_TEXTURE_TEXELS as u64 {
        return Err(HostError::BudgetExceeded);
    }
    if texels.len() as u64 != count * 4 {
        return Err(HostError::InvalidInput);
    }
    let bytes = count as u32 * DATA_TEXTURE_TEXEL_BYTES as u32;
    // SAFETY: the slice holds exactly `bytes` bytes.
    HostError::check(unsafe {
        ffi::write_data_texture(slot, width, height, texels.as_ptr(), bytes)
    })?;
    Ok(())
}

/// A data texture kept in the module and changed texel by texel. `TEXELS` is
/// its capacity, at most [`MAX_DATA_TEXTURE_TEXELS`].
#[derive(Clone, Debug)]
pub struct DataTextureWriter<const TEXELS: usize> {
    texels: [[f32; 4]; TEXELS],
    width: u32,
    height: u32,
}

impl<const TEXELS: usize> DataTextureWriter<TEXELS> {
    /// A `width` × `height` texture of zeros, or none when it is empty or
    /// larger than `TEXELS`.
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Option<Self> {
        const {
            assert!(
                TEXELS <= MAX_DATA_TEXTURE_TEXELS,
                "a data texture has at most 64 KiB"
            );
        }
        let count = width as u64 * height as u64;
        if count == 0 || count > TEXELS as u64 {
            return None;
        }
        Some(Self {
            texels: [[0.0; 4]; TEXELS],
            width,
            height,
        })
    }

    #[must_use]
    pub const fn size(&self) -> [u32; 2] {
        [self.width, self.height]
    }

    /// Stores a texel; one outside the texture is refused with `false`.
    pub fn set(&mut self, x: u32, y: u32, texel: [f32; 4]) -> bool {
        match self.index(x, y) {
            Some(index) => {
                self.texels[index] = texel;
                true
            }
            None => false,
        }
    }

    #[must_use]
    pub fn get(&self, x: u32, y: u32) -> Option<[f32; 4]> {
        self.index(x, y).map(|index| self.texels[index])
    }

    pub fn fill(&mut self, texel: [f32; 4]) {
        self.texels.fill(texel);
    }

    /// Hands the whole texture to the host as `slot`.
    pub fn write(&self, slot: u32) -> Result<(), HostError> {
        let used = self.width as usize * self.height as usize;
        let texels = self.texels[..used].as_flattened();
        write_data_texture(slot, self.width, self.height, texels)
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        (x < self.width && y < self.height).then(|| y as usize * self.width as usize + x as usize)
    }
}
