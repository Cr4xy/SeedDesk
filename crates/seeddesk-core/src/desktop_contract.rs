//! The exact production desktop contract, independently of a build or commit.
//!
//! This is the key's value and wire form only. The key a build carries is
//! `seeddesk_desktop_contract::current()`, which only the programs presenting
//! or checking it link, so its inputs never rebuild this crate.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContractKey([u8; 32]);

impl ContractKey {
    pub fn parse(value: &str) -> Result<Self, &'static str> {
        if value.len() != 64
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("a desktop contract key is 64 lowercase hexadecimal digits");
        }
        let mut bytes = [0; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
                .map_err(|_| "invalid desktop contract key")?;
        }
        Ok(Self(bytes))
    }

    pub fn from_digest(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Display for ContractKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl Serialize for ContractKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ContractKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_have_one_strict_bounded_wire_representation() {
        let key = ContractKey::from_digest(std::array::from_fn(|index| index as u8 * 7));
        let text = key.to_string();
        assert_eq!(text.len(), 64);
        assert_eq!(ContractKey::parse(&text).unwrap(), key);
        assert_eq!(
            serde_json::from_str::<ContractKey>(&serde_json::to_string(&key).unwrap()).unwrap(),
            key
        );
        for value in [
            "",
            "abc",
            &"A".repeat(64),
            &"0".repeat(63),
            &"0".repeat(65),
            &"g".repeat(64),
        ] {
            assert!(ContractKey::parse(value).is_err());
        }
        assert!(serde_json::from_str::<ContractKey>("[0,1]").is_err());
    }
}
