//! The identity of the build an executable belongs to, read from its own image.
//!
//! Nothing compiles the identity in. A commit hash baked into every binary
//! made every commit an input to every crate that named it, so a one-line
//! change rebuilt the whole runtime. Instead every executable reserves a slot
//! in its own image -- a marker and room for the identity, in a section of
//! its own -- and the build writes the identity into that slot after the
//! linker is done (`scripts/build_identity.py stamp`). Cargo rebuilds only
//! what changed, and a copy of the file carries its identity wherever it is
//! copied, installed, snapshotted or frozen.
//!
//! An executable Cargo runs without a stamp, such as a test executable, is
//! told its build in `SEEDDESK_BUILD_ID`, which is read first. One that finds
//! neither reports [`UNIDENTIFIED_BUILD_ID`]. That is a legal spelling, so
//! every place a real identity matters compares it against an expected one
//! and refuses the placeholder there.
//!
//! [`stamped_build_id_of`] reads the same slot out of another executable's
//! file without running it, the way the stamper finds it.
use anyhow::{bail, ensure, Context, Result};
use std::env;
use std::ffi::OsStr;
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

/// The variable a launcher sets for a process whose build it knows.
pub const BUILD_ID_ENVIRONMENT: &str = "SEEDDESK_BUILD_ID";
pub const UNIDENTIFIED_BUILD_ID: &str = "unidentified-build";
/// The longest identity either source is believed, and the room the slot
/// keeps for one; a commit hash with a `-dirty` or `-fault` suffix is well
/// inside it.
pub const MAX_BUILD_ID_BYTES: usize = 128;
/// The section every executable keeps its slot in, which is how the stamper
/// finds the slot without searching the image for something that looks like
/// one.
pub const BUILD_ID_SLOT_SECTION: &str = ".seeddesk_build_id";
pub const BUILD_ID_SLOT_MARKER_BYTES: usize = 32;
pub const BUILD_ID_SLOT_BYTES: usize = BUILD_ID_SLOT_MARKER_BYTES + MAX_BUILD_ID_BYTES;

/// Slot magic prefix matching scripts/build_identity.py; kept in sync by stamping a copy of this
/// test executable below.
const BUILD_ID_SLOT_MARKER: &[u8] = b"SEEDDESK_BUILD_ID_SLOT_V1";

/// This executable's slot: the marker and an empty field, until the build
/// stamps the identity into the finished file. The section keeps it apart
/// from every other constant. Its bytes are atomics: the program never
/// writes them, but a load from mutable data is never folded into the
/// initial value the compiler can see in the source, so the executable reads
/// what the file holds. A static placed in a section counts as unsafe code
/// to the lint; nothing here dereferences anything.
#[allow(unsafe_code)]
#[used]
#[link_section = ".seeddesk_build_id"]
static BUILD_ID_SLOT: [AtomicU8; BUILD_ID_SLOT_BYTES] = unstamped_slot();

const fn unstamped_slot_bytes() -> [u8; BUILD_ID_SLOT_BYTES] {
    let mut slot = [0; BUILD_ID_SLOT_BYTES];
    let mut index = 0;
    while index < BUILD_ID_SLOT_MARKER.len() {
        slot[index] = BUILD_ID_SLOT_MARKER[index];
        index += 1;
    }
    slot
}

const fn unstamped_slot() -> [AtomicU8; BUILD_ID_SLOT_BYTES] {
    let bytes = unstamped_slot_bytes();
    let mut slot = [const { AtomicU8::new(0) }; BUILD_ID_SLOT_BYTES];
    let mut index = 0;
    while index < BUILD_ID_SLOT_BYTES {
        slot[index] = AtomicU8::new(bytes[index]);
        index += 1;
    }
    slot
}

pub fn plausible_build_id(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= MAX_BUILD_ID_BYTES
        && candidate
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub fn identity_in_slot(slot: &[u8; BUILD_ID_SLOT_BYTES]) -> Option<String> {
    let field = &slot[BUILD_ID_SLOT_MARKER_BYTES..];
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    let candidate = std::str::from_utf8(&field[..end]).ok()?;
    plausible_build_id(candidate).then(|| candidate.to_owned())
}

pub fn stamped_build_id() -> Option<String> {
    let mut slot = [0; BUILD_ID_SLOT_BYTES];
    for (byte, atomic) in slot.iter_mut().zip(BUILD_ID_SLOT.iter()) {
        *byte = atomic.load(Ordering::Relaxed);
    }
    identity_in_slot(&slot)
}

pub fn resolve_build_id(environment: Option<&OsStr>, stamped: Option<&str>) -> String {
    if let Some(value) = environment.and_then(|value| value.to_str()) {
        let value = value.trim();
        if plausible_build_id(value) {
            return value.to_owned();
        }
    }
    if let Some(identity) = stamped.filter(|identity| plausible_build_id(identity)) {
        return identity.to_owned();
    }
    UNIDENTIFIED_BUILD_ID.to_owned()
}

pub fn build_id() -> &'static str {
    static BUILD_ID: OnceLock<String> = OnceLock::new();
    BUILD_ID.get_or_init(|| {
        let environment = env::var_os(BUILD_ID_ENVIRONMENT);
        let stamped = stamped_build_id();
        resolve_build_id(environment.as_deref(), stamped.as_deref())
    })
}

/// This executable's build identity, or an error when nothing names it: for
/// the entry points that must not run as an unidentified build.
pub fn identified_build_id() -> Result<&'static str> {
    let identity = build_id();
    if identity == UNIDENTIFIED_BUILD_ID {
        bail!(
            "this SeedDesk executable's build is unidentified: neither {BUILD_ID_ENVIRONMENT} nor \
             the identity the build stamps into the executable names one. Repair: build it through \
             scripts/cargo.sh with --build-id, as make build does, or start it from a launcher that \
             knows its build. Verify: run it with --seeddesk-build-id"
        );
    }
    Ok(identity)
}

const ELF_MAGIC: &[u8] = b"\x7fELF";
const ELF_CLASS_64: u8 = 2;
const ELF_HEADER_BYTES: usize = 64;
/// The part of one section header this reader uses; an entry may be longer.
const ELF_SECTION_HEADER_BYTES: usize = 64;
const SHT_STRTAB: u32 = 3;
const SHT_PROGBITS: u32 = 1;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u64 = 2;
const SHN_UNDEF: u64 = 0;
const SHN_XINDEX: u16 = 0xffff;
/// Bounds on what an executable's headers may make this reader allocate.
/// Real executables have a few dozen sections, a name table of a few hundred
/// bytes, and one slot.
const MAX_SECTION_HEADER_TABLE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SECTION_NAME_TABLE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BUILD_ID_SLOTS: u64 = 64;

#[derive(Clone, Copy)]
struct ElfFields {
    big_endian: bool,
}

impl ElfFields {
    fn u16_at(self, bytes: &[u8], at: usize) -> u16 {
        let field = [bytes[at], bytes[at + 1]];
        if self.big_endian {
            u16::from_be_bytes(field)
        } else {
            u16::from_le_bytes(field)
        }
    }

    fn u32_at(self, bytes: &[u8], at: usize) -> u32 {
        let field = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        if self.big_endian {
            u32::from_be_bytes(field)
        } else {
            u32::from_le_bytes(field)
        }
    }

    fn u64_at(self, bytes: &[u8], at: usize) -> u64 {
        let mut field = [0; 8];
        field.copy_from_slice(&bytes[at..at + 8]);
        if self.big_endian {
            u64::from_be_bytes(field)
        } else {
            u64::from_le_bytes(field)
        }
    }
}

struct SectionHeader {
    name: u32,
    kind: u32,
    offset: u64,
    size: u64,
    link: u32,
}

fn read_up_to(file: &File, buffer: &mut [u8], offset: u64) -> Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = file.read_at(&mut buffer[filled..], offset + filled as u64)?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

fn read_range(file: &File, offset: u64, size: u64, length: u64, limit: u64) -> Result<Vec<u8>> {
    ensure!(
        size <= limit
            && offset
                .checked_add(size)
                .is_some_and(|end| end <= length),
        "an ELF header names {size} bytes at offset {offset}, outside the file or beyond what a SeedDesk executable holds"
    );
    let mut bytes = vec![0; usize::try_from(size)?];
    file.read_exact_at(&mut bytes, offset)?;
    Ok(bytes)
}

/// Reads stamped build ID via ELF section headers (matching scripts/build_identity.py, never raw
/// byte scanning). Returns Ok(None) if unslotted (e.g. X server), UNIDENTIFIED_BUILD_ID if
/// unstamped, or Err on conflicting/malformed slots.
pub fn stamped_build_id_of(file: &File) -> Result<Option<String>> {
    Ok(build_identity_slots(file)?.map(|(identity, _)| identity))
}

/// Restamps a private unpublished writable copy in place (refuses hard links to protect shared
/// immutable baseline inodes; caller must sync and publish). Requires all slots to equal expected;
/// returns false for unslotted files like Xwayland.
pub fn restamp_build_id(file: &File, expected: &str, replacement: &str) -> Result<bool> {
    ensure!(
        plausible_build_id(replacement),
        "invalid replacement build identity"
    );
    let Some((identity, offsets)) = build_identity_slots(file)? else {
        return Ok(false);
    };
    ensure!(
        identity == expected,
        "executable names build {identity}, not {expected}"
    );
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "restamping requires an unshared regular file"
    );
    let mut field = [0; MAX_BUILD_ID_BYTES];
    field[..replacement.len()].copy_from_slice(replacement.as_bytes());
    for offset in offsets {
        file.write_all_at(&field, offset)?;
    }
    Ok(true)
}

/// Read and validate all slots before answering their shared identity and
/// field offsets. Both the reader and restamper use this bounded ELF parser.
fn build_identity_slots(file: &File) -> Result<Option<(String, Vec<u64>)>> {
    let length = file.metadata().context("inspect an executable")?.len();
    let mut header = [0; ELF_HEADER_BYTES];
    let available = read_up_to(file, &mut header, 0).context("read an executable's header")?;
    if available < ELF_MAGIC.len() || &header[..ELF_MAGIC.len()] != ELF_MAGIC {
        return Ok(None);
    }
    ensure!(available == ELF_HEADER_BYTES, "the ELF header is truncated");
    ensure!(
        header[4] == ELF_CLASS_64,
        "the image is not a 64-bit ELF executable"
    );
    let fields = match header[5] {
        1 => ElfFields { big_endian: false },
        2 => ElfFields { big_endian: true },
        other => bail!("the ELF header names unknown byte order {other}"),
    };
    let table_offset = fields.u64_at(&header, 0x28);
    let entry_size = u64::from(fields.u16_at(&header, 0x3A));
    let mut entry_count = u64::from(fields.u16_at(&header, 0x3C));
    let names_index = fields.u16_at(&header, 0x3E);
    if table_offset == 0 {
        // Without section headers nothing can name a slot, and the stamper
        // would not find one either.
        return Ok(None);
    }
    ensure!(
        entry_size >= ELF_SECTION_HEADER_BYTES as u64,
        "the ELF section headers are {entry_size} bytes, shorter than one header"
    );
    let header_at = |index: u64, table: Option<&[u8]>| -> Result<SectionHeader> {
        let mut entry = [0; ELF_SECTION_HEADER_BYTES];
        match table {
            Some(table) => {
                let start = usize::try_from(index * entry_size)?;
                entry.copy_from_slice(&table[start..start + ELF_SECTION_HEADER_BYTES]);
            }
            None => {
                let at = table_offset
                    .checked_add(index * entry_size)
                    .context("the ELF section headers lie beyond any file")?;
                ensure!(
                    read_up_to(file, &mut entry, at)? == ELF_SECTION_HEADER_BYTES,
                    "the ELF section headers are truncated"
                );
            }
        }
        Ok(SectionHeader {
            name: fields.u32_at(&entry, 0),
            kind: fields.u32_at(&entry, 4),
            offset: fields.u64_at(&entry, 24),
            size: fields.u64_at(&entry, 32),
            link: fields.u32_at(&entry, 40),
        })
    };
    // A file with more sections than the header's field can count keeps the
    // true count, and the true name-table index, in section 0.
    let first = header_at(0, None)?;
    if entry_count == 0 {
        entry_count = first.size;
    }
    let names_index = if names_index == SHN_XINDEX {
        u64::from(first.link)
    } else {
        u64::from(names_index)
    };
    ensure!(
        entry_count != 0 && names_index != SHN_UNDEF && names_index < entry_count,
        "the ELF image has no section name table"
    );
    let table = read_range(
        file,
        table_offset,
        entry_count
            .checked_mul(entry_size)
            .context("the ELF section header table overflows")?,
        length,
        MAX_SECTION_HEADER_TABLE_BYTES,
    )?;
    let names_header = header_at(names_index, Some(&table))?;
    let names = read_range(
        file,
        names_header.offset,
        names_header.size,
        length,
        MAX_SECTION_NAME_TABLE_BYTES,
    )?;

    let mut identities = Vec::new();
    let mut offsets = Vec::new();
    for index in 0..entry_count {
        let section = header_at(index, Some(&table))?;
        let Some(name) = usize::try_from(section.name)
            .ok()
            .and_then(|start| names.get(start..))
            .map(|rest| rest.split(|byte| *byte == 0).next().unwrap_or(rest))
        else {
            continue;
        };
        if name != BUILD_ID_SLOT_SECTION.as_bytes() {
            continue;
        }
        ensure!(
            section.kind != SHT_NOBITS,
            "section {BUILD_ID_SLOT_SECTION} holds no file bytes"
        );
        ensure!(
            section.size != 0 && section.size % BUILD_ID_SLOT_BYTES as u64 == 0,
            "section {BUILD_ID_SLOT_SECTION} is {} bytes, not a whole number of {BUILD_ID_SLOT_BYTES}-byte slots",
            section.size
        );
        let slots = read_range(
            file,
            section.offset,
            section.size,
            length,
            MAX_BUILD_ID_SLOTS * BUILD_ID_SLOT_BYTES as u64,
        )?;
        let unstamped = unstamped_slot_bytes();
        for (index, slot) in slots
            .as_chunks::<BUILD_ID_SLOT_BYTES>()
            .0
            .iter()
            .enumerate()
        {
            ensure!(
                offsets.len() < MAX_BUILD_ID_SLOTS as usize,
                "the executable has too many build identity slots"
            );
            ensure!(
                slot[..BUILD_ID_SLOT_MARKER_BYTES] == unstamped[..BUILD_ID_SLOT_MARKER_BYTES],
                "a slot in section {BUILD_ID_SLOT_SECTION} does not begin with the marker; the executable was built from another slot layout"
            );
            identities
                .push(identity_in_slot(slot).unwrap_or_else(|| UNIDENTIFIED_BUILD_ID.to_owned()));
            offsets.push(
                section.offset + (index * BUILD_ID_SLOT_BYTES + BUILD_ID_SLOT_MARKER_BYTES) as u64,
            );
        }
    }
    let Some(identity) = identities.first() else {
        return Ok(None);
    };
    ensure!(
        identities.iter().all(|other| other == identity),
        "the executable's build identity slots disagree: {identities:?}"
    );
    Ok(Some((identity.clone(), offsets)))
}

/// Minimal non-runnable ELF image reserving a build-ID slot matching the stamper's layout so tests
/// stand in for release binaries; scripts/build_identity.py reads and stamps it too.
#[must_use]
pub fn stamped_executable_image(identity: &str) -> Vec<u8> {
    let mut slot = unstamped_slot_bytes();
    let field = &mut slot[BUILD_ID_SLOT_MARKER_BYTES..];
    let identity = &identity.as_bytes()[..identity.len().min(field.len())];
    field[..identity.len()].copy_from_slice(identity);
    executable_image_with_slots(&[slot])
}

fn executable_image_with_slots(slots: &[[u8; BUILD_ID_SLOT_BYTES]]) -> Vec<u8> {
    let names = format!("\0.shstrtab\0{BUILD_ID_SLOT_SECTION}\0").into_bytes();
    let names_offset = ELF_HEADER_BYTES;
    let slots_offset = names_offset + names.len();
    let slots_size = slots.len() * BUILD_ID_SLOT_BYTES;
    let table_offset = slots_offset + slots_size;

    let mut image = vec![0; ELF_HEADER_BYTES];
    image[..ELF_MAGIC.len()].copy_from_slice(ELF_MAGIC);
    image[4] = ELF_CLASS_64;
    image[5] = 1; // little-endian
    image[6] = 1; // ELF version
    image[16..18].copy_from_slice(&2u16.to_le_bytes()); // an executable
    image[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86-64
    image[20..24].copy_from_slice(&1u32.to_le_bytes());
    image[0x28..0x30].copy_from_slice(&(table_offset as u64).to_le_bytes());
    image[0x34..0x36].copy_from_slice(&(ELF_HEADER_BYTES as u16).to_le_bytes());
    image[0x3A..0x3C].copy_from_slice(&(ELF_SECTION_HEADER_BYTES as u16).to_le_bytes());
    image[0x3C..0x3E].copy_from_slice(&3u16.to_le_bytes());
    image[0x3E..0x40].copy_from_slice(&1u16.to_le_bytes());
    image.extend_from_slice(&names);
    for slot in slots {
        image.extend_from_slice(slot);
    }
    let section = |name: u32, kind: u32, flags: u64, offset: usize, size: usize| {
        let mut entry = [0; ELF_SECTION_HEADER_BYTES];
        entry[0..4].copy_from_slice(&name.to_le_bytes());
        entry[4..8].copy_from_slice(&kind.to_le_bytes());
        entry[8..16].copy_from_slice(&flags.to_le_bytes());
        entry[24..32].copy_from_slice(&(offset as u64).to_le_bytes());
        entry[32..40].copy_from_slice(&(size as u64).to_le_bytes());
        entry[48..56].copy_from_slice(&1u64.to_le_bytes());
        entry
    };
    image.extend_from_slice(&[0; ELF_SECTION_HEADER_BYTES]);
    image.extend_from_slice(&section(1, SHT_STRTAB, 0, names_offset, names.len()));
    image.extend_from_slice(&section(
        11,
        SHT_PROGBITS,
        SHF_ALLOC,
        slots_offset,
        slots_size,
    ));
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;
    use std::process::Command;
    use std::{fs, str};

    fn slot_naming(identity: &[u8]) -> [u8; BUILD_ID_SLOT_BYTES] {
        let mut slot = unstamped_slot_bytes();
        slot[BUILD_ID_SLOT_MARKER_BYTES..BUILD_ID_SLOT_MARKER_BYTES + identity.len()]
            .copy_from_slice(identity);
        slot
    }

    #[test]
    fn the_environment_is_read_first_and_only_when_plausible() {
        assert_eq!(
            resolve_build_id(Some(&OsString::from("fedcba-fault")), Some("abc123-dirty")),
            "fedcba-fault"
        );
        assert_eq!(
            resolve_build_id(Some(&OsString::from(" \t")), Some("abc123-dirty")),
            "abc123-dirty"
        );
        assert_eq!(
            resolve_build_id(
                Some(&OsString::from("no spaces allowed")),
                Some("abc123-dirty")
            ),
            "abc123-dirty"
        );
        assert_eq!(resolve_build_id(None, Some("abc123-dirty")), "abc123-dirty");
    }

    #[test]
    fn an_empty_or_malformed_slot_leaves_the_build_unidentified() {
        assert_eq!(identity_in_slot(&unstamped_slot_bytes()), None);
        assert_eq!(resolve_build_id(None, None), UNIDENTIFIED_BUILD_ID);
        assert_eq!(
            identity_in_slot(&slot_naming(b"abc123-dirty")),
            Some("abc123-dirty".to_owned())
        );
        // The field is NUL-padded: only the bytes before the first NUL are
        // the identity, and a full field carries one of the maximum length.
        assert_eq!(
            identity_in_slot(&slot_naming(b"abc\0not-this")),
            Some("abc".to_owned())
        );
        let longest = "a".repeat(MAX_BUILD_ID_BYTES);
        assert_eq!(
            identity_in_slot(&slot_naming(longest.as_bytes())),
            Some(longest)
        );
        assert_eq!(identity_in_slot(&slot_naming(b"has space")), None);
        assert_eq!(identity_in_slot(&slot_naming(b"\xff\xfe")), None);
        assert_eq!(resolve_build_id(None, Some("")), UNIDENTIFIED_BUILD_ID);
    }

    #[test]
    fn the_placeholder_is_spelled_legally_but_never_accepted_where_an_identity_is_required() {
        assert!(plausible_build_id(UNIDENTIFIED_BUILD_ID));
        assert!(plausible_build_id(
            "45583e6d5a55a777e22d373e960dca491771b466-dirty"
        ));
        assert!(!plausible_build_id(""));
        assert!(!plausible_build_id("has space"));
        assert!(!plausible_build_id("slash/inside"));
    }

    #[test]
    fn the_slot_begins_with_the_marker_the_stamper_looks_for() {
        assert_eq!(BUILD_ID_SLOT_BYTES, 160);
        assert!(BUILD_ID_SLOT_MARKER.len() < BUILD_ID_SLOT_MARKER_BYTES);
        let slot = unstamped_slot_bytes();
        assert_eq!(&slot[..BUILD_ID_SLOT_MARKER.len()], BUILD_ID_SLOT_MARKER);
        assert!(slot[BUILD_ID_SLOT_MARKER.len()..]
            .iter()
            .all(|byte| *byte == 0));
    }

    /// Subprocess target run by tests on a stamped copy of this binary to verify the build-stamped
    /// slot reaches the running process.
    #[test]
    fn report_this_executables_stamp() {
        println!(
            "stamped build identity: {}",
            stamped_build_id().unwrap_or_else(|| UNIDENTIFIED_BUILD_ID.to_owned())
        );
    }

    fn build_identity_script() -> Command {
        let mut command = Command::new("/usr/bin/python3");
        command.args(["-I", "-B"]).arg(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
                .join("scripts/build_identity.py"),
        );
        command
    }

    #[track_caller]
    fn run_identity_script(args: &[&str], path: &Path) -> String {
        let output = build_identity_script()
            .args(args)
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        str::from_utf8(&output.stdout).unwrap().trim().to_owned()
    }

    #[track_caller]
    fn assert_reports_stamp(exe: &Path, expected: &str) {
        let answer = Command::new(exe)
            .args([
                "build_identity::tests::report_this_executables_stamp",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_remove(BUILD_ID_ENVIRONMENT)
            .output()
            .unwrap();
        assert!(
            answer.status.success(),
            "{}",
            String::from_utf8_lossy(&answer.stderr)
        );
        let stdout = String::from_utf8_lossy(&answer.stdout);
        assert!(
            stdout.contains(&format!("stamped build identity: {expected}")),
            "{stdout}"
        );
    }

    #[track_caller]
    fn open_rw(path: &Path) -> File {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap()
    }

    #[test]
    fn the_stamp_the_build_writes_is_what_the_executable_answers() {
        let directory = tempfile::tempdir().unwrap();
        let copy = directory.path().join("stamped-copy");
        fs::copy(env::current_exe().unwrap(), &copy).unwrap();
        let identity = "0123456789abcdef0123456789abcdef01234567-stamped";

        assert_eq!(run_identity_script(&["read"], &copy), UNIDENTIFIED_BUILD_ID);
        run_identity_script(&["stamp", "--build-id", identity, "--"], &copy);
        assert_eq!(run_identity_script(&["read"], &copy), identity);

        // The copy is this test executable: run it with this module's
        // reporting test selected, told nothing in its environment, and it
        // answers with the stamp it found in its own image.
        assert_reports_stamp(&copy, identity);
    }

    fn identity_of(path: &Path) -> Result<Option<String>> {
        stamped_build_id_of(&File::open(path).unwrap())
    }

    /// The reader finds what the stamper wrote into a really linked
    /// executable, without running it: nothing before the stamp, the stamp
    /// after it.
    #[test]
    fn a_linked_executable_is_read_without_running_it() {
        let directory = tempfile::tempdir().unwrap();
        let copy = directory.path().join("stamped-copy");
        fs::copy(env::current_exe().unwrap(), &copy).unwrap();
        assert_eq!(
            identity_of(&copy).unwrap().as_deref(),
            Some(UNIDENTIFIED_BUILD_ID)
        );
        let identity = "89abcdef0123456789abcdef0123456789abcdef";
        run_identity_script(&["stamp", "--build-id", identity, "--"], &copy);
        assert_eq!(identity_of(&copy).unwrap().as_deref(), Some(identity));

        let private_copy = directory.path().join("private-copy");
        fs::copy(&copy, &private_copy).unwrap();
        let copy = private_copy;
        let replacement = "next-app-revision";
        let file = open_rw(&copy);
        assert!(restamp_build_id(&file, identity, replacement).unwrap());
        drop(file);
        assert_reports_stamp(&copy, replacement);
    }

    #[test]
    fn restamping_changes_only_identity_fields_and_never_a_shared_baseline() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("executable");
        let image = executable_image_with_slots(&[
            slot_naming(b"baseline-revision"),
            slot_naming(b"baseline-revision"),
        ]);
        seeddesk_atomic_file::write(&path, &image).unwrap();
        let file = open_rw(&path);
        assert!(restamp_build_id(&file, "wrong-baseline", "new").is_err());
        assert!(restamp_build_id(&file, "baseline-revision", "invalid identity").is_err());
        assert_eq!(fs::read(&path).unwrap(), image);

        let link = directory.path().join("immutable-baseline");
        fs::hard_link(&path, &link).unwrap();
        assert!(restamp_build_id(&file, "baseline-revision", "new").is_err());
        assert_eq!(fs::read(&link).unwrap(), image);
        fs::remove_file(link).unwrap();

        assert!(restamp_build_id(&file, "baseline-revision", "new").unwrap());
        assert_eq!(
            fs::read(&path).unwrap(),
            executable_image_with_slots(&[slot_naming(b"new"), slot_naming(b"new")])
        );
        drop(file);

        let disagrees = executable_image_with_slots(&[
            slot_naming(b"baseline-revision"),
            slot_naming(b"unexpected"),
        ]);
        seeddesk_atomic_file::write(&path, &disagrees).unwrap();
        let file = open_rw(&path);
        assert!(restamp_build_id(&file, "baseline-revision", "new").is_err());
        assert_eq!(fs::read(&path).unwrap(), disagrees);
        drop(file);

        seeddesk_atomic_file::write(&path, b"no SeedDesk identity slot").unwrap();
        let file = open_rw(&path);
        assert!(!restamp_build_id(&file, "baseline-revision", "new").unwrap());
        assert_eq!(fs::read(path).unwrap(), b"no SeedDesk identity slot");
    }

    /// The image tests stand in for stamped release output with is one the
    /// stamper reads and restamps like any executable, so a test built on it
    /// reads identities the way the build writes them.
    #[test]
    fn the_stand_in_image_carries_the_stampers_layout() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("stand-in");
        let first = "0123456789abcdef0123456789abcdef01234567";
        seeddesk_atomic_file::write(&path, stamped_executable_image(first)).unwrap();
        assert_eq!(identity_of(&path).unwrap().as_deref(), Some(first));
        assert_eq!(run_identity_script(&["read"], &path), first);

        let second = "fedcba9876543210fedcba9876543210fedcba98";
        run_identity_script(&["stamp", "--build-id", second, "--"], &path);
        assert_eq!(identity_of(&path).unwrap().as_deref(), Some(second));
    }

    #[test]
    fn a_file_that_reserves_no_slot_names_no_identity() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("script");
        seeddesk_atomic_file::write(&script, "#!/bin/sh\necho validated\n").unwrap();
        assert_eq!(identity_of(&script).unwrap(), None);
        let empty = directory.path().join("empty");
        seeddesk_atomic_file::write(&empty, "").unwrap();
        assert_eq!(identity_of(&empty).unwrap(), None);
        assert_eq!(identity_of(Path::new("/bin/sh")).unwrap(), None);
    }

    /// Bytes that only look like an executable carrying an identity are
    /// refused, never read as one.
    #[test]
    fn a_slot_layout_the_stamper_never_writes_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("refused");
        let write = |bytes: &[u8]| seeddesk_atomic_file::write(&path, bytes).unwrap();

        write(&executable_image_with_slots(&[
            slot_naming(b"one-build"),
            slot_naming(b"another-build"),
        ]));
        let error = identity_of(&path).unwrap_err();
        assert!(format!("{error:#}").contains("disagree"), "{error:#}");
        write(&executable_image_with_slots(&[
            slot_naming(b"one-build"),
            slot_naming(b"one-build"),
        ]));
        assert_eq!(identity_of(&path).unwrap().as_deref(), Some("one-build"));

        let mut image = stamped_executable_image("one-build");
        let marker = image
            .windows(BUILD_ID_SLOT_MARKER.len())
            .position(|window| window == BUILD_ID_SLOT_MARKER)
            .unwrap();
        image[marker] ^= 0xff;
        write(&image);
        let error = identity_of(&path).unwrap_err();
        assert!(format!("{error:#}").contains("marker"), "{error:#}");

        let image = stamped_executable_image("one-build");
        write(&image[..ELF_HEADER_BYTES - 1]);
        let error = identity_of(&path).unwrap_err();
        assert!(format!("{error:#}").contains("truncated"), "{error:#}");
        write(&image[..image.len() - 1]);
        assert!(identity_of(&path).is_err());
    }
}
