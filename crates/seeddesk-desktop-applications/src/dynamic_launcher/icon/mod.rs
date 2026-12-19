//! Immutable byte-only PNG input for DynamicLauncher (no icon name, untrusted path, theme lookup,
//! or FS access).
//! Run validation off the generation's event loop; inspect header first so the caller can reserve
//! global byte and decoder budgets.

use std::{borrow::Cow, fmt, sync::Arc};

use seeddesk_core::{
    dbus::Value,
    icon::{decode_png_with_max_pixels, Bitmap},
};

pub const MAX_ENCODED_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_EDGE: u32 = 512;
pub const MAX_RGBA_BYTES: u64 = 1024 * 1024;
const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconError {
    InvalidSerialization,
    UnsupportedSerialization,
    TooLarge,
    UnsupportedFormat,
    InvalidPng(&'static str),
    InvalidDimensions,
    Interlaced,
    UnsupportedPng,
    Decode(String),
}

impl fmt::Display for IconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSerialization => {
                f.write_str("The launcher icon must be a serialized byte icon.")
            }
            Self::UnsupportedSerialization => {
                f.write_str("Named, themed and file icons are not supported for launchers.")
            }
            Self::TooLarge => f.write_str("The launcher icon is larger than 4 MiB."),
            Self::UnsupportedFormat => f.write_str(
                "Only PNG launcher icons are supported; JPEG and SVG are not supported.",
            ),
            Self::InvalidPng(detail) => f.write_str(detail),
            Self::InvalidDimensions => f.write_str(
                "The launcher icon must be a nonempty square no larger than 512 pixels per edge.",
            ),
            Self::Interlaced => f.write_str("Interlaced PNG launcher icons are not supported."),
            Self::UnsupportedPng => f.write_str("This PNG uses an unsupported image format."),
            Self::Decode(_) => {
                f.write_str("The launcher icon's PNG image data could not be decoded.")
            }
        }
    }
}

impl std::error::Error for IconError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconHeader {
    pub encoded_bytes: usize,
    pub width: u32,
    pub height: u32,
    pub decoded_rgba_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedIcon {
    #[cfg(any(test, feature = "test-support"))]
    bytes: Arc<[u8]>,
    bitmap: Arc<Bitmap>,
    header: IconHeader,
}

impl ValidatedIcon {
    #[cfg(any(test, feature = "test-support"))]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn bitmap(&self) -> &Bitmap {
        &self.bitmap
    }

    pub fn bitmap_arc(&self) -> Arc<Bitmap> {
        Arc::clone(&self.bitmap)
    }

    pub fn header(&self) -> IconHeader {
        self.header
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn format(&self) -> &'static str {
        "png"
    }

    pub fn size(&self) -> u32 {
        self.header.width
    }

    /// Exactly the GIcon (sv) payload, for PrepareInstall results or GetIcon.
    /// The portal method's outer v is a separate transport wrapper.
    #[cfg(any(test, feature = "test-support"))]
    pub fn serialized(&self) -> Value {
        Value::Struct(vec![
            Value::Str("bytes".to_owned()),
            Value::Variant(Box::new(Value::Bytes(self.bytes.to_vec()))),
        ])
    }
}

/// Inspect the fixed PNG signature and first IHDR only, without decoding,
/// allocating a bitmap or asserting that the compressed image is valid.
pub fn inspect_png_header(bytes: &[u8]) -> Result<IconHeader, IconError> {
    if bytes.len() > MAX_ENCODED_BYTES {
        return Err(IconError::TooLarge);
    }
    if !bytes.starts_with(SIGNATURE) {
        return Err(IconError::UnsupportedFormat);
    }
    if bytes.len() < 33
        || &bytes[8..12] != 13_u32.to_be_bytes().as_slice()
        || &bytes[12..16] != b"IHDR"
    {
        return Err(IconError::InvalidPng(
            "The PNG must begin with a complete image header.",
        ));
    }
    let data = &bytes[16..29];
    let width = u32::from_be_bytes(data[..4].try_into().expect("fixed header"));
    let height = u32::from_be_bytes(data[4..8].try_into().expect("fixed header"));
    // An edge check is separate from the decoder's pixel budget: a 1024x1
    // picture would fit the budget while exceeding the portal's edge limit.
    let decoded_rgba_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4));
    if width == 0
        || height == 0
        || width != height
        || width > MAX_EDGE
        || height > MAX_EDGE
        || decoded_rgba_bytes.is_none_or(|size| size > MAX_RGBA_BYTES)
    {
        return Err(IconError::InvalidDimensions);
    }
    if data[12] == 1 {
        return Err(IconError::Interlaced);
    }
    let supported_depth = match data[9] {
        0 => matches!(data[8], 1 | 2 | 4 | 8 | 16),
        3 => matches!(data[8], 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(data[8], 8 | 16),
        _ => false,
    };
    if !supported_depth || data[10] != 0 || data[11] != 0 || data[12] != 0 {
        return Err(IconError::UnsupportedPng);
    }
    Ok(IconHeader {
        encoded_bytes: bytes.len(),
        width,
        height,
        decoded_rgba_bytes: decoded_rgba_bytes.expect("checked above"),
    })
}

pub fn validate_png(bytes: &[u8]) -> Result<ValidatedIcon, IconError> {
    let header = inspect_png_header(bytes)?;
    validate_chunks(bytes)?;
    let bitmap = decode_png_with_max_pixels(bytes, MAX_RGBA_BYTES / 4)
        .map_err(|error| IconError::Decode(format!("{error:#}")))?;
    // Never retain metadata for pixels of a different header, even if a future
    // shared decoder becomes permissive about repeated IHDR chunks.
    if bitmap.width != header.width
        || bitmap.height != header.height
        || u64::try_from(bitmap.pixels.len())
            .ok()
            .and_then(|pixels| pixels.checked_mul(4))
            != Some(header.decoded_rgba_bytes)
    {
        return Err(IconError::InvalidDimensions);
    }
    Ok(ValidatedIcon {
        #[cfg(any(test, feature = "test-support"))]
        bytes: Arc::from(bytes),
        bitmap: Arc::new(bitmap),
        header,
    })
}

/// Borrow compact ay storage directly, or validate the exact expanded ay form
/// before allocating. Do not use Value's recursive coercion helpers here.
/// This takes the unwrapped serialized GIcon (sv), not the method's outer v.
#[cfg(any(test, feature = "test-support"))]
pub fn parse_serialized(value: &Value) -> Result<ValidatedIcon, IconError> {
    validate_png(&serialized_bytes(value)?)
}

/// Validate the exact GBytesIcon envelope without decoding. The caller can
/// inspect this byte slice's header and reserve budgets before full validation.
pub fn serialized_bytes(value: &Value) -> Result<Cow<'_, [u8]>, IconError> {
    let Value::Struct(fields) = value else {
        return Err(IconError::InvalidSerialization);
    };
    let [Value::Str(kind), Value::Variant(payload)] = fields.as_slice() else {
        return Err(IconError::InvalidSerialization);
    };
    if kind != "bytes" {
        return Err(IconError::UnsupportedSerialization);
    }
    match payload.as_ref() {
        Value::Bytes(bytes) if bytes.len() <= MAX_ENCODED_BYTES => Ok(Cow::Borrowed(bytes)),
        Value::Bytes(_) => Err(IconError::TooLarge),
        Value::Array { element, items } if element == "y" => {
            if items.len() > MAX_ENCODED_BYTES {
                return Err(IconError::TooLarge);
            }
            let bytes = items
                .iter()
                .map(|item| match item {
                    Value::Byte(byte) => Ok(*byte),
                    _ => Err(IconError::InvalidSerialization),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Cow::Owned(bytes))
        }
        _ => Err(IconError::InvalidSerialization),
    }
}

// Shared PNG decoder tolerates loose framing for tray icons; installation requires strict framing
// and CRCs.
fn validate_chunks(bytes: &[u8]) -> Result<(), IconError> {
    let mut offset = SIGNATURE.len();
    let mut image_data = false;
    let mut image_data_ended = false;
    let mut palette_entries = None;
    let mut transparency = false;
    while offset < bytes.len() {
        let chunk = bytes
            .get(offset..offset + 8)
            .ok_or(IconError::InvalidPng("A PNG chunk header is truncated."))?;
        let length = u32::from_be_bytes(chunk[..4].try_into().expect("chunk header")) as usize;
        let kind = &chunk[4..8];
        let end = offset
            .checked_add(12)
            .and_then(|offset| offset.checked_add(length))
            .filter(|end| *end <= bytes.len())
            .ok_or(IconError::InvalidPng("A PNG chunk is truncated."))?;
        let data = &bytes[offset + 8..end - 4];
        let crc = u32::from_be_bytes(bytes[end - 4..end].try_into().expect("CRC bytes"));
        if !kind.iter().all(u8::is_ascii_alphabetic)
            || !kind[2].is_ascii_uppercase()
            || chunk_crc(&bytes[offset + 4..end - 4]) != crc
        {
            return Err(IconError::InvalidPng(
                "A PNG chunk has an invalid type or checksum.",
            ));
        }
        match kind {
            b"IHDR" if offset == SIGNATURE.len() => {}
            b"IHDR" => return Err(IconError::InvalidPng("The PNG repeats its image header.")),
            b"PLTE" => {
                if palette_entries.is_some()
                    || image_data
                    || transparency
                    || data.is_empty()
                    || data.len() > 768
                    || !data.len().is_multiple_of(3)
                    || matches!(bytes[25], 0 | 4)
                    || (bytes[25] == 3 && data.len() / 3 > 1_usize << bytes[24])
                {
                    return Err(IconError::InvalidPng(
                        "The PNG palette is malformed or out of order.",
                    ));
                }
                palette_entries = Some(data.len() / 3);
            }
            b"tRNS" => {
                let valid_length = match bytes[25] {
                    0 => data.len() == 2,
                    2 => data.len() == 6,
                    3 => palette_entries
                        .is_some_and(|entries| !data.is_empty() && data.len() <= entries),
                    _ => false,
                };
                if transparency || image_data || !valid_length {
                    return Err(IconError::InvalidPng(
                        "The PNG transparency is malformed, repeated or out of order.",
                    ));
                }
                transparency = true;
            }
            b"IDAT" => {
                if image_data_ended || (bytes[25] == 3 && palette_entries.is_none()) {
                    return Err(IconError::InvalidPng(
                        "The PNG image data is out of order or missing its palette.",
                    ));
                }
                image_data = true;
            }
            b"IEND" => {
                if !image_data || !data.is_empty() || end != bytes.len() {
                    return Err(IconError::InvalidPng(
                        "The PNG end marker is invalid or has trailing data.",
                    ));
                }
                return Ok(());
            }
            b"acTL" | b"fcTL" | b"fdAT" => return Err(IconError::UnsupportedPng),
            _ if kind[0].is_ascii_uppercase() => return Err(IconError::UnsupportedPng),
            _ => {}
        }
        if image_data && kind != b"IDAT" {
            image_data_ended = true;
        }
        offset = end;
    }
    Err(IconError::InvalidPng("The PNG has no complete end marker."))
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                0xedb8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

fn chunk_crc(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc = CRC_TABLE[((crc ^ u32::from(*byte)) & 255) as usize] ^ (crc >> 8);
    }
    !crc
}

#[cfg(test)]
mod tests;
