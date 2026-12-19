//! Names shared by the native media-key survey and the cooperation domain.

pub const NAME_PREFIX: &str = "org.mpris.MediaPlayer2.";
pub const ALIAS_PREFIX: &str = "org.mpris.MediaPlayer2.seeddesk_relay.";

/// Synthetic aliases never reenter source discovery or native media dispatch.
pub fn source_name(name: &str) -> bool {
    name.starts_with(NAME_PREFIX)
        && !name.starts_with(ALIAS_PREFIX)
        && name.len() <= 255
        && name.split('.').all(|part| {
            !part.is_empty()
                && !part.as_bytes()[0].is_ascii_digit()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}
