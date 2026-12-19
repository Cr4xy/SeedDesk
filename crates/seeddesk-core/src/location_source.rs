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

pub fn rust(source: &str) -> Result<String, String> {
    use std::fmt::Write as _;
    let entries = parse(source)?;
    let mut out = String::new();
    for (name, value) in &entries {
        let _ = writeln!(out, "pub const {name}: &str = {value:?};");
    }
    out.push_str("#[macro_export]\nmacro_rules! seeddesk_location {\n");
    for (name, value) in &entries {
        let _ = writeln!(out, "    ({name}) => {{ {value:?} }};");
    }
    out.push_str("}\n#[cfg(test)]\nconst ALL: &[(&str, &str)] = &[\n");
    for name in entries.keys() {
        let _ = writeln!(out, "    ({name:?}, {name}),");
    }
    out.push_str("];\n");
    Ok(out)
}
