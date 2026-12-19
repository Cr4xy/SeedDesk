//! What a generation bundle contains, and the name that content gives it.
//!
//! Three components answer "what is this generation called?". The controller
//! names the bundle it has just frozen; the broker re-derives that name from
//! the copy it takes into a root-owned snapshot before activating it; and the
//! Mutator names the build outputs it is about to hand the controller, so a
//! preview it did not build can never be activated. All three used to spell
//! the answer out separately. Previously, a bundle grew a third entry for
//! one working day; the Mutator's side never learned of it, the names stopped
//! agreeing, and every preview a session launched from those revisions
//! published was refused for a mismatch that said nothing about the build.
//! The entries, the fold and the artifact digest live here now, so a change
//! to any of them reaches every side in the same commit.
//!
//! [`generation_bundle_contract_version`] derives a short token from this
//! definition. The installed controller answers it, so a Mutator beside a
//! controller of another vintage can say so before publishing anything, and
//! the controller compatibility token carries it, so the merge manager
//! refuses to let such a controller stage a landing.

use crate::desktop_protocol::{GENERATION_BUNDLE_HASH_DOMAIN, MAX_GENERATION_ARTIFACT_BYTES};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub mod lifetime;

pub const DESKTOP_BUNDLE_ENTRY: &str = "seeddesk-desktop";

pub const RENDERER_BUNDLE_ENTRY: &str = crate::renderer_protocol::RENDERER_BUNDLE_ENTRY;

/// The argument an installed controller answers with its own
/// [`generation_bundle_contract_version`].
pub const GENERATION_BUNDLE_VERSION_ARGUMENT: &str = "--seeddesk-generation-bundle-version";

/// How many leading digits of the fold a contract token carries. Long enough
/// that two definitions cannot collide by accident, short enough to read in a
/// refusal or a compatibility token.
const CONTRACT_VERSION_DIGITS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenerationArtifactDigest {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

pub fn application_bundle_entry(artifact: &str) -> String {
    format!("applications/{artifact}")
}

pub fn generation_bundle_entries(
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
) -> BTreeMap<String, PathBuf> {
    let mut entries = BTreeMap::from([
        (DESKTOP_BUNDLE_ENTRY.to_owned(), desktop.to_path_buf()),
        (RENDERER_BUNDLE_ENTRY.to_owned(), renderer.to_path_buf()),
    ]);
    for (artifact, path) in applications {
        entries.insert(application_bundle_entry(artifact), path.clone());
    }
    entries
}

/// Concurrency limit (8) for hashing or probing ~40 generation executables at once; 8 overlaps I/O
/// across Mutator/controller/broker while disk and process creation bound anything wider.
pub const GENERATION_ARTIFACT_WORKERS: usize = 8;

pub fn generation_bundle_content_id(
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
) -> Result<String> {
    let entries = generation_bundle_entries(desktop, renderer, applications)
        .into_iter()
        .collect::<Vec<_>>();
    let digests = crate::ordered_parallel::try_map_in_order(
        &entries,
        GENERATION_ARTIFACT_WORKERS,
        |(entry, path)| {
            hash_generation_artifact(path)
                .with_context(|| format!("hash generation bundle entry {entry}"))
        },
    )?;
    let digests = entries
        .into_iter()
        .map(|(entry, _)| entry)
        .zip(digests)
        .collect::<BTreeMap<_, _>>();
    fold_generation_bundle(&digests)
}

/// One bounded regular file's length and digest, opened without following a
/// link and refused the moment it outgrows what a generation artifact may be.
pub fn hash_generation_artifact(path: &Path) -> Result<GenerationArtifactDigest> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open generation artifact {} without links", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!(
            "generation artifact {} is not a regular file",
            path.display()
        );
    }
    if metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
        bail!(
            "generation artifact {} is {} bytes, exceeding the per-artifact limit of {MAX_GENERATION_ARTIFACT_BYTES}",
            path.display(),
            metadata.len()
        );
    }
    let mut hash = Sha256::new();
    let mut bytes = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .with_context(|| format!("read generation artifact {}", path.display()))?;
        if count == 0 {
            break;
        }
        bytes = bytes
            .checked_add(u64::try_from(count).context("generation artifact read is unbounded")?)
            .context("generation artifact length overflow")?;
        if bytes > MAX_GENERATION_ARTIFACT_BYTES {
            bail!(
                "generation artifact {} grew beyond the per-artifact limit of {MAX_GENERATION_ARTIFACT_BYTES}",
                path.display()
            );
        }
        hash.update(&buffer[..count]);
    }
    Ok(GenerationArtifactDigest {
        bytes,
        sha256: hash.finalize().into(),
    })
}

/// Fold precomputed artifact digests into a bundle ID; the broker hashes entries itself while
/// copying into a root-owned snapshot under a polled deadline rather than passing paths.
pub fn fold_generation_bundle(
    entries: &BTreeMap<String, GenerationArtifactDigest>,
) -> Result<String> {
    let mut bundle_hash = Sha256::new();
    bundle_hash.update(GENERATION_BUNDLE_HASH_DOMAIN);
    for (name, artifact) in entries {
        bundle_hash.update(
            u64::try_from(name.len())
                .context("generation bundle entry name is too long")?
                .to_be_bytes(),
        );
        bundle_hash.update(name.as_bytes());
        bundle_hash.update(artifact.bytes.to_be_bytes());
        bundle_hash.update(artifact.sha256);
    }
    Ok(crate::digest::hex(bundle_hash.finalize()))
}

/// Self-invalidating contract token computed over a fixed synthetic generation, so changes to
/// entries, domain separator, or folding automatically change it; matching tokens guarantee
/// identical bundle IDs.
pub fn generation_bundle_contract_version() -> String {
    let applications = BTreeMap::from([(
        "sample-application".to_owned(),
        PathBuf::from("sample-application"),
    )]);
    let mut digests = BTreeMap::new();
    for name in generation_bundle_entries(
        Path::new(DESKTOP_BUNDLE_ENTRY),
        Path::new(RENDERER_BUNDLE_ENTRY),
        &applications,
    )
    .into_keys()
    {
        let mut sample = Sha256::new();
        sample.update(b"seeddesk-generation-bundle-contract-sample\0");
        sample.update(name.as_bytes());
        let sha256: [u8; 32] = sample.finalize().into();
        let bytes = u64::from_be_bytes(
            sha256[..8]
                .try_into()
                .expect("a digest has eight leading bytes"),
        );
        digests.insert(name, GenerationArtifactDigest { bytes, sha256 });
    }
    fold_generation_bundle(&digests)
        .expect("synthetic generation bundle entry names are bounded")
        .chars()
        .take(CONTRACT_VERSION_DIGITS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_digest(seed: u8) -> GenerationArtifactDigest {
        GenerationArtifactDigest {
            bytes: u64::from(seed),
            sha256: [seed; 32],
        }
    }

    #[test]
    fn a_bundle_contains_its_desktop_and_one_entry_for_each_application() {
        let applications = BTreeMap::from([
            ("notepad".to_owned(), PathBuf::from("/outputs/notepad")),
            ("app-catalog".to_owned(), PathBuf::from("/outputs/catalog")),
        ]);
        let entries = generation_bundle_entries(
            Path::new("/outputs/desktop"),
            Path::new("/outputs/renderer"),
            &applications,
        );
        assert_eq!(
            entries.keys().cloned().collect::<Vec<_>>(),
            vec![
                "applications/app-catalog".to_owned(),
                "applications/notepad".to_owned(),
                "seeddesk-desktop".to_owned(),
                "seeddesk-renderer".to_owned(),
            ]
        );
        assert_eq!(
            entries.get("seeddesk-desktop"),
            Some(&PathBuf::from("/outputs/desktop"))
        );
        assert_eq!(
            entries.get("seeddesk-renderer"),
            Some(&PathBuf::from("/outputs/renderer"))
        );
        assert_eq!(
            entries.get("applications/notepad"),
            Some(&PathBuf::from("/outputs/notepad"))
        );
    }

    #[test]
    fn a_name_answers_to_every_entry_its_name_and_its_bytes() {
        let base = BTreeMap::from([
            ("seeddesk-desktop".to_owned(), sample_digest(1)),
            ("seeddesk-renderer".to_owned(), sample_digest(5)),
            ("applications/notepad".to_owned(), sample_digest(2)),
        ]);
        let folded = fold_generation_bundle(&base).unwrap();

        let mut other_bytes = base.clone();
        other_bytes.insert("applications/notepad".to_owned(), sample_digest(3));
        assert_ne!(fold_generation_bundle(&other_bytes).unwrap(), folded);

        let mut other_renderer = base.clone();
        other_renderer.insert("seeddesk-renderer".to_owned(), sample_digest(6));
        assert_ne!(fold_generation_bundle(&other_renderer).unwrap(), folded);

        let mut other_name = base.clone();
        other_name.remove("applications/notepad");
        other_name.insert("applications/notes".to_owned(), sample_digest(2));
        assert_ne!(fold_generation_bundle(&other_name).unwrap(), folded);

        let mut extra_entry = base.clone();
        extra_entry.insert("build-id".to_owned(), sample_digest(4));
        assert_ne!(fold_generation_bundle(&extra_entry).unwrap(), folded);
    }

    #[test]
    fn the_content_id_reads_the_files_the_entries_name() {
        let directory = tempfile::tempdir().unwrap();
        let desktop = directory.path().join("seeddesk-desktop");
        let renderer = directory.path().join("seeddesk-renderer");
        let application = directory.path().join("seeddesk-notepad");
        seeddesk_atomic_file::write(&desktop, b"desktop").unwrap();
        seeddesk_atomic_file::write(&renderer, b"renderer").unwrap();
        seeddesk_atomic_file::write(&application, b"notepad").unwrap();
        let applications = BTreeMap::from([("notepad".to_owned(), application.clone())]);

        let expected = fold_generation_bundle(&BTreeMap::from([
            (
                "seeddesk-desktop".to_owned(),
                hash_generation_artifact(&desktop).unwrap(),
            ),
            (
                "seeddesk-renderer".to_owned(),
                hash_generation_artifact(&renderer).unwrap(),
            ),
            (
                "applications/notepad".to_owned(),
                hash_generation_artifact(&application).unwrap(),
            ),
        ]))
        .unwrap();
        assert_eq!(
            generation_bundle_content_id(&desktop, &renderer, &applications).unwrap(),
            expected
        );

        seeddesk_atomic_file::write(&renderer, b"renderer-two").unwrap();
        assert_ne!(
            generation_bundle_content_id(&desktop, &renderer, &applications).unwrap(),
            expected
        );

        seeddesk_atomic_file::write(&renderer, b"renderer").unwrap();
        seeddesk_atomic_file::write(&application, b"notepad-two").unwrap();
        assert_ne!(
            generation_bundle_content_id(&desktop, &renderer, &applications).unwrap(),
            expected
        );
    }

    #[test]
    fn the_contract_token_names_this_exact_definition_of_a_bundle() {
        // Changing bundle entries, domain separator, or fold intentionally changes this token;
        // update the literal in the same commit and expect installed controllers to mismatch until
        // SeedDesk restarts.
        assert_eq!(generation_bundle_contract_version(), "2f9451e453987e8d");
        assert_eq!(
            generation_bundle_contract_version().len(),
            CONTRACT_VERSION_DIGITS
        );
    }
}
