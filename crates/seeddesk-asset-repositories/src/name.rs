//! What a repository is called.
//!
//! A name is the directory its clone takes in the store and the word a chat
//! names the repository by, so it is short, lowercase and safe as one path
//! component: ASCII letters, digits, `.`, `_` and `-`, starting with a letter
//! or a digit. It comes from the last part of the repository's address and is
//! made unique when the repository is added; the configuration then keeps it,
//! so removing another repository never renames this one.

pub use seeddesk_asset_approvals::name::{
    name_character, NameError, RepositoryName, MAX_NAME_BYTES, RESERVED_NAMES,
};

/// The longest part of a name taken from an address, leaving room for the
/// `-<n>` that makes it unique.
const MAX_BASE_BYTES: usize = 56;

const FALLBACK_BASE: &str = "repository";

pub fn base_name(url: &str) -> String {
    let address = url.trim();
    let address = address
        .split(['?', '#'])
        .next()
        .unwrap_or(address)
        .trim_end_matches('/');
    let last = address.rsplit(['/', ':', '\\']).next().unwrap_or(address);
    let last = last
        .strip_suffix(".git")
        .or_else(|| last.strip_suffix(".GIT"))
        .unwrap_or(last);
    let mut base = String::new();
    for character in last.chars() {
        let character = character.to_ascii_lowercase();
        if name_character(character) {
            base.push(character);
        } else if !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = base.trim_start_matches(|character: char| {
        !character.is_ascii_lowercase() && !character.is_ascii_digit()
    });
    let mut base = base.to_owned();
    base.truncate(MAX_BASE_BYTES);
    let base = base.trim_end_matches('-');
    if base.is_empty() {
        FALLBACK_BASE.to_owned()
    } else {
        base.to_owned()
    }
}

/// The name for a repository at `url` that `taken` does not refuse: the
/// address's [`base_name`], or the first of `<base>-2`, `<base>-3`, ... that
/// is free. A reserved name is always taken.
pub fn unique_name(url: &str, taken: impl Fn(&RepositoryName) -> bool) -> RepositoryName {
    let base = base_name(url);
    let free = |candidate: &str| {
        RepositoryName::parse(candidate)
            .ok()
            .filter(|name| !taken(name))
    };
    if let Some(name) = free(&base) {
        return name;
    }
    (2_u64..)
        .find_map(|number| free(&format!("{base}-{number}")))
        .expect("a finite set of taken names leaves a number free")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_comes_from_the_last_part_of_any_kind_of_address() {
        for (url, expected) in [
            ("https://example.invalid/team/Our-Apps.git", "our-apps"),
            ("https://example.invalid/team/our-apps/", "our-apps"),
            ("git@example.invalid:team/our-apps.git", "our-apps"),
            ("ssh://git@example.invalid:2222/team/our-apps", "our-apps"),
            ("file:///srv/git/our-apps.git", "our-apps"),
            ("/srv/git/our-apps.git/", "our-apps"),
            ("https://example.invalid/our apps?x=1#y", "our-apps"),
            ("https://example.invalid/__", "repository"),
            ("https://example.invalid/", "example.invalid"),
        ] {
            assert_eq!(base_name(url), expected, "{url}");
        }
        assert!(base_name(&format!("https://example.invalid/{}", "a".repeat(200))).len() <= 56);
    }

    #[test]
    fn a_taken_or_reserved_name_is_numbered_until_it_is_free() {
        let taken = ["apps", "apps-2"];
        let name = unique_name("https://example.invalid/apps.git", |name| {
            taken.contains(&name.as_str())
        });
        assert_eq!(name.as_str(), "apps-3");
        let name = unique_name("https://example.invalid/SeedDesk.git", |_| false);
        assert_eq!(name.as_str(), "seeddesk-2");
    }
}
