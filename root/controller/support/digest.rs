//! Stable hexadecimal encoding for persisted digest identities.

/// Encodes every digest byte, including leading zeroes, independently of the
/// hash library's output container and its formatting trait implementations.
pub fn hex(digest: impl AsRef<[u8]>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let bytes = digest.as_ref();
    let mut result = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        result.push(char::from(DIGITS[usize::from(byte >> 4)]));
        result.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn digest_identities_keep_their_existing_encoding() {
        assert_eq!(super::hex([0, 1, 15, 16, 127, 128, 255]), "00010f107f80ff");
    }
}
