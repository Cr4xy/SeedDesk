//! The data grammar shared by the build and location parity tests.
use std::collections::BTreeMap;

pub fn parse(source: &str) -> Result<BTreeMap<String, String>, String> {
    let mut entries = BTreeMap::new();
    for (index, line) in source.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let invalid = || format!("invalid location declaration on line {}", index + 1);
        let (name, value) = line.split_once('=').ok_or_else(invalid)?;
        if name.is_empty()
            || !name.as_bytes()[0].is_ascii_uppercase()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
            || value.is_empty()
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/._-@".contains(&byte))
            || entries.insert(name.to_owned(), value.to_owned()).is_some()
        {
            return Err(invalid());
        }
    }
    if entries.is_empty() {
        return Err("the location table is empty".to_owned());
    }
    Ok(entries)
}
