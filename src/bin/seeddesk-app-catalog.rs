use std::{
    env,
    io::{self, Write},
    process,
    sync::atomic::{AtomicU8, Ordering},
};

/// Build ID is injected at runtime; shared Cargo target makes embedded IDs race across concurrent
/// builds.
const CATALOG: &[u8] = include_bytes!(env!("SEEDDESK_APP_CATALOG_JSON"));

/// Mirrors `seeddesk::build_id` (`SEEDDESK_BUILD_ID` env first, then binary-stamped slot);
/// duplicated here because this binary compiles standalone without the library.
fn build_id() -> String {
    if let Some(value) = env::var_os("SEEDDESK_BUILD_ID") {
        if let Some(value) = value
            .to_str()
            .map(str::trim)
            .filter(|value| plausible(value))
        {
            return value.to_owned();
        }
    }
    stamped_build_id().unwrap_or_else(|| "unidentified-build".to_owned())
}

fn plausible(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= 128
        && candidate
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// The slot the build stamps this executable's identity into, laid out as
/// `scripts/build_identity.py` expects: a marker in a section of its own,
/// then the identity NUL-padded to 128 bytes, empty until stamped. Atomic
/// bytes, so a load is never folded into the source's initial value.
#[allow(unsafe_code)]
#[used]
#[link_section = ".seeddesk_build_id"]
static BUILD_ID_SLOT: [AtomicU8; 160] = unstamped_slot();

const fn unstamped_slot() -> [AtomicU8; 160] {
    const MARKER: &[u8] = b"SEEDDESK_BUILD_ID_SLOT_V1";
    let mut slot = [const { AtomicU8::new(0) }; 160];
    let mut index = 0;
    while index < MARKER.len() {
        slot[index] = AtomicU8::new(MARKER[index]);
        index += 1;
    }
    slot
}

fn stamped_build_id() -> Option<String> {
    let field = BUILD_ID_SLOT[32..]
        .iter()
        .map(|byte| byte.load(Ordering::Relaxed))
        .take_while(|byte| *byte != 0)
        .collect::<Vec<u8>>();
    let candidate = String::from_utf8(field).ok()?;
    plausible(&candidate).then_some(candidate)
}

fn main() {
    match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [argument] if argument == "--seeddesk-build-id" => println!("{}", build_id()),
        [argument] if argument == "--seeddesk-app-catalog" => {
            let document = match catalog_naming_build(CATALOG, &build_id()) {
                Ok(document) => document,
                Err(error) => {
                    eprintln!("SeedDesk app catalog was generated wrongly: {error}");
                    process::exit(1);
                }
            };
            if let Err(error) = io::stdout().lock().write_all(&document) {
                eprintln!("SeedDesk app catalog failed to write: {error}");
                process::exit(1);
            }
        }
        _ => {
            eprintln!(
                "SeedDesk app catalog accepts only --seeddesk-build-id or --seeddesk-app-catalog"
            );
            process::exit(2);
        }
    }
}

fn catalog_naming_build(document: &[u8], build_id: &str) -> Result<Vec<u8>, &'static str> {
    let Some(members) = document.strip_prefix(b"{") else {
        return Err("the generated catalog is not a JSON object");
    };
    let mut composed = Vec::with_capacity(document.len() + build_id.len() + 16);
    composed.extend_from_slice(b"{\"build_id\":");
    push_json_string(&mut composed, build_id);
    if !members.trim_ascii_start().starts_with(b"}") {
        composed.push(b',');
    }
    composed.extend_from_slice(members);
    Ok(composed)
}

fn push_json_string(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    for byte in text.bytes() {
        match byte {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            0x00..=0x1f => out.extend_from_slice(format!("\\u{byte:04x}").as_bytes()),
            _ => out.push(byte),
        }
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::catalog_naming_build;

    #[test]
    fn the_answer_names_this_build_and_keeps_every_generated_member() {
        let composed = catalog_naming_build(
            b"{\"applications\":[{\"id\":\"focus-timer\"}],\"schema\":1}\n",
            "0123abcd-dirty",
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&composed).unwrap();
        assert_eq!(parsed["build_id"], "0123abcd-dirty");
        assert_eq!(parsed["schema"], 1);
        assert_eq!(parsed["applications"][0]["id"], "focus-timer");
        assert_eq!(parsed.as_object().unwrap().len(), 3);
        assert!(composed.ends_with(b"}\n"));
    }

    #[test]
    fn an_identity_is_written_as_a_json_string_whatever_it_holds() {
        let identity = "quote\" backslash\\ tab\t umlaut ü";
        let composed = catalog_naming_build(b"{}", identity).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&composed).unwrap();
        assert_eq!(parsed["build_id"], identity);
        assert_eq!(parsed.as_object().unwrap().len(), 1);
    }

    #[test]
    fn a_generated_document_that_is_not_an_object_is_refused() {
        assert!(catalog_naming_build(b"[]", "0123abcd").is_err());
        assert!(catalog_naming_build(b"", "0123abcd").is_err());
    }
}
