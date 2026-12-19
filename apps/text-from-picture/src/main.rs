//! Headless stdin-to-stdout clipboard OCR helper launched by the broker on paste. Models are
//! embedded so it needs no model paths, cache, or network inside its private mount namespace.

mod engine;
mod large_picture;
mod picture;

use std::io::{Read, Write};

/// Reads SEEDDESK_BUILD_ID or the post-link slot stamped by scripts/build_identity.py via the
/// Makefile. Not compiled in so unrelated commits skip rebuilding this binary; must preserve the
/// slot layout.
pub fn build_id() -> &'static str {
    use std::sync::atomic::{AtomicU8, Ordering};
    // The slot: a marker and an empty field in a section of its own, until
    // the build stamps the identity into the finished file. Atomic bytes, so
    // the program reads what the file holds: a load from mutable data is
    // never folded into the source's initial value. A static placed in a
    // section counts as unsafe code to the lint; nothing here dereferences.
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
    static BUILD_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BUILD_ID.get_or_init(|| {
        fn plausible(candidate: &str) -> bool {
            !candidate.is_empty()
                && candidate.len() <= 128
                && candidate
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        }
        if let Some(value) = std::env::var_os("SEEDDESK_BUILD_ID") {
            if let Some(value) = value
                .to_str()
                .map(str::trim)
                .filter(|value| plausible(value))
            {
                return value.to_owned();
            }
        }
        let field = BUILD_ID_SLOT[32..]
            .iter()
            .map(|byte| byte.load(Ordering::Relaxed))
            .take_while(|byte| *byte != 0)
            .collect::<Vec<u8>>();
        String::from_utf8(field)
            .ok()
            .filter(|identity| plausible(identity))
            .unwrap_or_else(|| "unidentified-build".to_owned())
    })
}

/// Matches the broker's 64 MiB clipboard selection cap; rejects oversized untrusted clipboard
/// payloads before pixel decoding.
const MAX_PICTURE_BYTES: usize = 64 * 1024 * 1024;

fn main() {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments == ["--seeddesk-build-id"] {
        println!("{}", build_id());
        return;
    }
    if !arguments.is_empty() {
        eprintln!("text-from-picture reads one picture on standard input and takes no arguments");
        std::process::exit(2);
    }
    match run() {
        Ok(()) => {}
        Err(error) => {
            // The complaint names what went wrong with the picture and never
            // what was in it. The broker discards this stream; it exists for
            // somebody running the program by hand.
            eprintln!("text-from-picture: {error}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<(), String> {
    let encoded = read_bounded_input()?;
    let text = convert(&encoded)?;
    let mut output = std::io::stdout().lock();
    output
        .write_all(text.as_bytes())
        .map_err(|error| format!("the recognized text could not be written: {error}"))?;
    output
        .flush()
        .map_err(|error| format!("the recognized text could not be written: {error}"))
}

/// Uses the in-memory path within decoded/detector bounds and indexed disk storage beyond them;
/// header checks only select storage while the decoded raster remains authoritative on dimensions.
fn convert(encoded: &[u8]) -> Result<String, String> {
    let reader = engine::Reader::new()?;
    if needs_indexed_storage(reader.detector(), encoded) {
        let mut picture = large_picture::LargePicture::decode(encoded)?;
        reader.read_large_text(&mut picture)
    } else {
        let picture = picture::decode(encoded)?;
        reader.read_text(&picture)
    }
}

fn needs_indexed_storage(detector: engine::DetectorInput, encoded: &[u8]) -> bool {
    let raw = picture::stated_size(encoded);
    let oriented = seeddesk_app_media::picture::indexed::size(encoded).ok();
    raw.into_iter().chain(oriented).any(|(width, height)| {
        !detector
            .prepared_pixels(width, height)
            .is_some_and(|pixels| pixels <= engine::MAX_PREPARED_PIXELS)
    })
}

fn read_bounded_input() -> Result<Vec<u8>, String> {
    let mut input = std::io::stdin().lock();
    let mut encoded = Vec::new();
    // One byte beyond the budget is read deliberately, so a picture of exactly
    // the limit is told apart from a larger one without holding the excess.
    let read = input
        .by_ref()
        .take((MAX_PICTURE_BYTES + 1) as u64)
        .read_to_end(&mut encoded)
        .map_err(|error| format!("the picture could not be read: {error}"))?;
    if read > MAX_PICTURE_BYTES {
        return Err(format!(
            "the picture is larger than the {MAX_PICTURE_BYTES}-byte limit this program reads"
        ));
    }
    if encoded.is_empty() {
        return Err("there was no picture on standard input".to_owned());
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests;
