//! What a repository is called.
//!
//! A name is the directory its clone takes in the store and the word a chat
//! names the repository by, so it is short, lowercase and safe as one path
//! component: ASCII letters, digits, `.`, `_` and `-`, starting with a letter
//! or a digit. It comes from the last part of the repository's address and is
//! made unique when the repository is added; the configuration then keeps it,
//! so removing another repository never renames this one.

use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_NAME_BYTES: usize = 64;

/// Names a repository can never have, because something else answers to them:
/// a chat names SeedDesk's own repository `seeddesk`.
pub const RESERVED_NAMES: [&str; 1] = ["seeddesk"];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RepositoryName(String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    TooLong,
    Character(char),
    Start,
    Reserved,
}

impl fmt::Display for NameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(formatter, "a repository name cannot be empty"),
            Self::TooLong => write!(
                formatter,
                "a repository name is at most {MAX_NAME_BYTES} characters long"
            ),
            Self::Character(character) => write!(
                formatter,
                "a repository name holds only lowercase letters, digits, '.', '_' and '-', not {character:?}"
            ),
            Self::Start => write!(
                formatter,
                "a repository name starts with a lowercase letter or a digit"
            ),
            Self::Reserved => write!(formatter, "that repository name is reserved"),
        }
    }
}

impl std::error::Error for NameError {}

impl RepositoryName {
    pub fn parse(value: &str) -> Result<Self, NameError> {
        let Some(first) = value.chars().next() else {
            return Err(NameError::Empty);
        };
        if value.len() > MAX_NAME_BYTES {
            return Err(NameError::TooLong);
        }
        if let Some(character) = value.chars().find(|character| !name_character(*character)) {
            return Err(NameError::Character(character));
        }
        if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
            return Err(NameError::Start);
        }
        if RESERVED_NAMES.contains(&value) {
            return Err(NameError::Reserved);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn name_character(character: char) -> bool {
    character.is_ascii_lowercase()
        || character.is_ascii_digit()
        || matches!(character, '.' | '_' | '-')
}

impl TryFrom<String> for RepositoryName {
    type Error = NameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RepositoryName> for String {
    fn from(name: RepositoryName) -> Self {
        name.0
    }
}

impl AsRef<str> for RepositoryName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RepositoryName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_safe_lowercase_path_component() {
        for good in ["apps", "our-apps", "a", "x.y_z-1", "0apps"] {
            assert!(RepositoryName::parse(good).is_ok(), "{good}");
        }
        assert_eq!(RepositoryName::parse(""), Err(NameError::Empty));
        assert_eq!(RepositoryName::parse(".git"), Err(NameError::Start));
        assert_eq!(RepositoryName::parse("-x"), Err(NameError::Start));
        assert_eq!(
            RepositoryName::parse("Apps"),
            Err(NameError::Character('A'))
        );
        assert_eq!(RepositoryName::parse("a/b"), Err(NameError::Character('/')));
        assert_eq!(
            RepositoryName::parse("seeddesk"),
            Err(NameError::Reserved),
            "SeedDesk's own repository answers to that name"
        );
        assert_eq!(
            RepositoryName::parse(&"a".repeat(MAX_NAME_BYTES + 1)),
            Err(NameError::TooLong)
        );
    }

    #[test]
    fn names_travel_as_plain_strings_and_refuse_bad_ones() {
        let name: RepositoryName = serde_json::from_str("\"apps\"").unwrap();
        assert_eq!(serde_json::to_string(&name).unwrap(), "\"apps\"");
        assert!(serde_json::from_str::<RepositoryName>("\"../apps\"").is_err());
    }
}
