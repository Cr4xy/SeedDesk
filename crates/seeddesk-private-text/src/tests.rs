use super::{wipe_text, zero_bytes};

#[test]
fn zeroes_only_the_owned_slice() {
    let mut bytes = [11, 12, 13, 14, 15];
    zero_bytes(&mut bytes[1..4]);
    assert_eq!(bytes, [11, 0, 0, 0, 15]);
}

#[test]
fn byte_wipe_preserves_length_capacity_and_allocation() {
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(b"private bytes");
    let length = bytes.len();
    let capacity = bytes.capacity();
    let allocation = bytes.as_ptr();

    zero_bytes(&mut bytes);

    assert_eq!(bytes, vec![0; length]);
    assert_eq!(bytes.len(), length);
    assert_eq!(bytes.capacity(), capacity);
    assert_eq!(bytes.as_ptr(), allocation);
}

#[test]
fn text_wipe_clears_multibyte_text_and_zeroes_its_current_bytes() {
    let mut text = String::with_capacity(64);
    text.push_str("private \0 é 🔒");
    let length = text.len();
    let capacity = text.capacity();
    let allocation = text.as_ptr();

    wipe_text(&mut text);

    assert!(text.is_empty());
    assert_eq!(text.capacity(), capacity);
    assert_eq!(text.as_ptr(), allocation);
    // SAFETY: wipe_text preserved this allocation. These bytes were initialized
    // before the wipe, and clearing changed only the length. The immutable
    // slice is used before any mutation or release of the string.
    let erased = unsafe { std::slice::from_raw_parts(text.as_ptr(), length) };
    assert!(erased.iter().all(|byte| *byte == 0));
    text.push_str("reused");
    assert_eq!(text, "reused");
    assert_eq!(text.as_ptr(), allocation);
}

#[test]
fn empty_and_repeated_wipes_keep_the_buffer_usable() {
    zero_bytes(&mut []);
    let mut text = String::new();
    wipe_text(&mut text);
    assert!(text.is_empty());
    assert_eq!(text.capacity(), 0);

    text.push_str("another secret");
    wipe_text(&mut text);
    let capacity = text.capacity();
    wipe_text(&mut text);
    assert!(text.is_empty());
    assert_eq!(text.capacity(), capacity);
}

#[test]
fn growth_prepares_new_storage_then_wipes_the_old_initialized_bytes() {
    let mut old = b"private-fixture".to_vec();
    let previous_capacity = old.capacity();
    let next = super::prepared_replacement(&mut old, previous_capacity * 2).unwrap();
    assert_eq!(next, b"private-fixture");
    assert!(next.capacity() >= previous_capacity * 2);
    assert!(old.iter().all(|&byte| byte == 0));
}
#[test]
fn growth_refusal_preserves_original_bytes_and_allocation() {
    let mut bytes = b"private-fixture".to_vec();
    let pointer = bytes.as_ptr();
    let capacity = bytes.capacity();
    assert!(super::prepared_replacement(&mut bytes, usize::MAX).is_err());
    assert_eq!(bytes, b"private-fixture");
    assert_eq!(bytes.as_ptr(), pointer);
    assert_eq!(bytes.capacity(), capacity);
    let _ = super::capacity_error();
}
#[test]
fn append_reuses_capacity_and_preserves_content_across_geometric_growth() {
    let mut bytes = Vec::with_capacity(8);
    super::try_extend_bytes(&mut bytes, b"private").unwrap();
    let pointer = bytes.as_ptr();
    super::try_extend_bytes(&mut bytes, b"!").unwrap();
    assert_eq!(bytes.as_ptr(), pointer);
    super::try_extend_bytes(&mut bytes, b" fixture").unwrap();
    assert_eq!(bytes, b"private! fixture");
    let pointer = bytes.as_ptr();
    super::try_extend_bytes(&mut bytes, b"").unwrap();
    assert_eq!(bytes.as_ptr(), pointer);
}
