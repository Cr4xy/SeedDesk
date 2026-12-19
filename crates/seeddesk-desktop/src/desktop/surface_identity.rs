use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One creation of a generation-owned input surface. Observation and edits
/// never mint this identity; serialized migration retains the actual creation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SurfaceIdentity([u8; 32]);

impl SurfaceIdentity {
    pub(super) fn new() -> Self {
        let mut encoded = [0; 32];
        uuid::Uuid::new_v4().simple().encode_lower(&mut encoded);
        Self(encoded)
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("surface identity is canonical ASCII")
    }
}

impl Serialize for SurfaceIdentity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SurfaceIdentity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.len() != 32
            || value
                .bytes()
                .any(|b| !b.is_ascii_digit() && !(b'a'..=b'f').contains(&b))
            || value.bytes().all(|b| b == b'0')
        {
            return Err(serde::de::Error::custom(
                "invalid surface creation identity",
            ));
        }
        let mut encoded = [0; 32];
        encoded.copy_from_slice(value.as_bytes());
        Ok(Self(encoded))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_identity_is_created_once_and_validated_across_serialization() {
        let first = SurfaceIdentity::new();
        let second = SurfaceIdentity::new();
        assert_ne!(first, second);
        let encoded = serde_json::to_string(&first).unwrap();
        assert_eq!(
            serde_json::from_str::<SurfaceIdentity>(&encoded).unwrap(),
            first
        );
        for value in [
            "",
            "0",
            &"0".repeat(32),
            &"a".repeat(31),
            &"a".repeat(33),
            &"A".repeat(32),
            &"é".repeat(16),
            &"\n".repeat(32),
        ] {
            assert!(serde_json::from_str::<SurfaceIdentity>(
                &serde_json::to_string(value).unwrap()
            )
            .is_err());
        }
    }
}
