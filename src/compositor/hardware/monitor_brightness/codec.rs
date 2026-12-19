//! Original, brightness-only DDC/CI framing. No arbitrary VCP opcode is accepted.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Reading {
    pub level: u16,
    pub maximum: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReplyError {
    Length,
    Checksum,
    Header,
    Unsupported,
    Range,
}

pub(super) fn get_brightness() -> [u8; 5] {
    let mut bytes = [0x51, 0x82, 0x01, 0x10, 0];
    bytes[4] = checksum(0x6e, &bytes[..4]);
    bytes
}

pub(super) fn set_brightness(level: u16, maximum: u16) -> Result<[u8; 7], ReplyError> {
    if maximum == 0 || level > maximum {
        return Err(ReplyError::Range);
    }
    let [hi, lo] = level.to_be_bytes();
    let mut bytes = [0x51, 0x84, 0x03, 0x10, hi, lo, 0];
    bytes[6] = checksum(0x6e, &bytes[..6]);
    Ok(bytes)
}

fn checksum(seed: u8, bytes: &[u8]) -> u8 {
    bytes.iter().fold(seed, |value, byte| value ^ byte)
}

/// A Get VCP reply, without the I2C address byte. Brightness is continuous
/// (type zero). Unsupported or null replies are never valid observations.
pub(super) fn brightness_reply(bytes: &[u8]) -> Result<Reading, ReplyError> {
    if bytes.len() != 11 {
        return Err(ReplyError::Length);
    }
    // DDC/CI replies use the host's virtual destination address, 0x50,
    // for the checksum, rather than the bus read address 0x6f.
    if checksum(0x50, bytes) != 0 {
        return Err(ReplyError::Checksum);
    }
    if bytes[..3] != [0x6e, 0x88, 0x02] || bytes[4] != 0x10 || bytes[5] != 0 {
        return Err(ReplyError::Header);
    }
    if bytes[3] != 0 {
        return Err(ReplyError::Unsupported);
    }
    let maximum = u16::from_be_bytes([bytes[6], bytes[7]]);
    let level = u16::from_be_bytes([bytes[8], bytes[9]]);
    if maximum == 0 || level > maximum {
        return Err(ReplyError::Range);
    }
    Ok(Reading { level, maximum })
}
