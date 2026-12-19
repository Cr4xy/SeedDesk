//! Lexical Mutator identifier validators shared across markdown, store,
//! wishlist and presentation layers.

pub const WISHLIST_REFERENCE_PREFIX: &str = "seeddesk-wishlist:";

/// Whether `identity` is a chat's own 32-hex-digit UUID, which every per-chat
/// file and directory in the shared state directory is named by. Anything
/// else found there — control sockets, foreign files — belongs to no chat.
pub fn is_chat_identity(identity: &str) -> bool {
    identity.len() == 32
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn wishlist_referenced_id(word: &str) -> Option<&str> {
    let id = word.strip_prefix(WISHLIST_REFERENCE_PREFIX)?;
    is_chat_identity(id).then_some(id)
}

pub fn short_oid(oid: &str) -> &str {
    oid.get(..oid.len().min(10)).unwrap_or(oid)
}
