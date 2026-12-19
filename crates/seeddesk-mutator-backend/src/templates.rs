use crate::{create_or_verify_real_subdirectory, require_owned_real_directory, sync_directory};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const CHAT_TEMPLATE_DIRECTORY_NAME: &str = "mutator-templates-v1";
pub const CHAT_TEMPLATE_REVISION_FILE_NAME: &str = ".revision";
pub const CHAT_TEMPLATE_SCHEMA: u32 = 1;
// A template name is the chooser's identifier, not its message content.
pub const MAX_CHAT_TEMPLATE_NAME_CHARACTERS: usize = 120;
pub const MAX_CHAT_TEMPLATE_NAME_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatTemplate {
    pub read_only: bool,
    pub name: String,
    pub text: String,
}

pub struct TemplateCatalog {
    pub templates: Vec<ChatTemplate>,
    pub unreadable: usize,
    pub first_reason: Option<String>,
    pub transient: bool,
}

impl TemplateCatalog {
    #[cfg(any(test, feature = "test-support"))]
    pub fn notice(&self) -> Option<String> {
        (self.unreadable > 0).then(|| {
            format!(
                "{} unreadable. {}",
                self.unreadable,
                self.first_reason
                    .as_deref()
                    .unwrap_or("Could not read a saved template.")
            )
        })
    }
}

pub fn permanent_template_failure(error: &anyhow::Error) -> bool {
    error.downcast_ref::<io::Error>().is_none_or(|error| {
        error.raw_os_error() == Some(libc::ELOOP)
            || matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::InvalidData
                    | io::ErrorKind::Unsupported
            )
    })
}

impl ChatTemplate {
    pub fn retained_bytes(&self) -> usize {
        self.name.len().saturating_add(self.text.len())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StoredChatTemplate {
    schema: u32,
    name: String,
    text: String,
}

/// Fingerprint of .revision marker; watching it avoids observing temp files before rename.
pub type ChatTemplateRevision = (u64, u64, i64, i64);

#[derive(Clone, Debug)]
pub struct ChatTemplateStore {
    directory: PathBuf,
}

impl ChatTemplateStore {
    pub fn observed_directory(&self) -> &Path {
        &self.directory
    }

    pub fn open(shared_state_directory: &Path) -> Result<Self> {
        let directory = create_or_verify_real_subdirectory(
            shared_state_directory,
            Path::new(CHAT_TEMPLATE_DIRECTORY_NAME),
            "shared Mutator template store",
        )?;
        require_owned_real_directory(&directory, "shared Mutator template store")?;
        crate::restrict_directory_mode(&directory, 0o700, "shared Mutator template store")?;
        Ok(Self { directory })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn load(&self) -> Result<Vec<ChatTemplate>> {
        let catalog = self.load_catalog()?;
        ensure!(
            catalog.unreadable == 0,
            "{}",
            catalog.notice().unwrap_or_default()
        );
        Ok(catalog.templates)
    }

    pub fn load_catalog(&self) -> Result<TemplateCatalog> {
        self.load_catalog_with(read_template_file)
    }

    fn load_catalog_with(
        &self,
        mut read: impl FnMut(&Path) -> Result<StoredChatTemplate>,
    ) -> Result<TemplateCatalog> {
        require_owned_real_directory(&self.directory, "shared Mutator template store")?;
        let entries = fs::read_dir(&self.directory)
            .with_context(|| format!("list Mutator templates in {}", self.directory.display()))?;
        let mut catalog = TemplateCatalog {
            templates: Vec::new(),
            unreadable: 0,
            first_reason: None,
            transient: false,
        };
        for entry in entries {
            let entry = entry.context("read a Mutator template directory entry")?;
            let name = entry.file_name();
            if !template_file_name(&name) {
                continue;
            }
            let result = read(&entry.path()).and_then(|stored| {
                ensure!(stored.schema == CHAT_TEMPLATE_SCHEMA,
                    "a Mutator template declares schema {}; this Mutator supports schema {CHAT_TEMPLATE_SCHEMA}", stored.schema);
                ensure!(!stored.text.is_empty(), "the template message is empty");
                let normalized = validate_template_name(&stored.name);
                let problem = match &normalized {
                    Err(error) => Some(format!("{error:#}")),
                    Ok(normalized) if name != OsStr::new(&template_file_leaf(normalized)) => Some("a Mutator template is published under the wrong content digest".into()),
                    _ => None,
                };
                let read_only = problem.is_some();
                Ok((ChatTemplate { name: if read_only { stored.name } else { normalized? }, text: stored.text, read_only }, problem))
            });
            let (template, problem) = match result {
                Ok((template, problem)) => (Some(template), problem),
                Err(error) => {
                    catalog.transient |= !permanent_template_failure(&error);
                    (None, Some(format!("{error:#}")))
                }
            };
            if let Some(problem) = problem {
                catalog.unreadable += 1;
                catalog.first_reason.get_or_insert(problem);
            }
            if let Some(template) = template {
                catalog
                    .templates
                    .try_reserve(1)
                    .context("Not enough memory to read the templates")?;
                catalog.templates.push(template);
            }
        }
        catalog.templates.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(catalog)
    }

    /// Publishes each template as its own file so concurrent Mutator windows can save or delete
    /// different names without clobbering a shared catalog; same-name writes linearize at rename or
    /// unlink.
    pub fn save(&self, name: &str, text: &str) -> Result<ChatTemplate> {
        let template = validate_template(name, text)?;
        // Read and validate the existing target before replacing it. An unreadable
        // template remains an error, and unrelated names need no shared catalog.
        let path = self.directory.join(template_file_leaf(&template.name));
        match read_template_file(&path) {
            Ok(previous) => {
                ensure!(
                    previous.schema == CHAT_TEMPLATE_SCHEMA && previous.name == template.name,
                    "the existing template has a different name or format"
                );
                validate_template(&previous.name, &previous.text)?;
            }
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
            Err(error) => return Err(error),
        }
        #[derive(Serialize)]
        struct TemplatePublication<'a> {
            schema: u32,
            name: &'a str,
            text: &'a str,
        }
        let stored = TemplatePublication {
            schema: CHAT_TEMPLATE_SCHEMA,
            name: &template.name,
            text: &template.text,
        };
        require_owned_real_directory(&self.directory, "shared Mutator template store")?;
        publish_owned_file_with(
            &self.directory,
            &path,
            ".template",
            "Mutator template publication",
            |file| {
                serde_json::to_writer_pretty(&mut *file, &stored)
                    .context("write Mutator template")?;
                file.write_all(b"\n").context("end Mutator template")
            },
        )?;
        self.publish_revision()?;
        Ok(template)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        let normalized = validate_template_name(name)?;
        let path = self.directory.join(template_file_leaf(&normalized));
        let stored = match read_template_file(&path) {
            Ok(stored) => stored,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|io| io.kind() == io::ErrorKind::NotFound) =>
            {
                // Republish revision on NotFound in case an earlier unlink crashed before updating
                // it.
                return self.publish_revision();
            }
            Err(error) => return Err(error),
        };
        ensure!(
            validate_template_name(&stored.name)? == normalized,
            "the Mutator template name does not match its published file"
        );
        fs::remove_file(&path).context("delete Mutator template")?;
        sync_directory(&self.directory, "Mutator template deletion")?;
        self.publish_revision()
    }

    pub fn revision(&self) -> Option<ChatTemplateRevision> {
        let metadata =
            fs::symlink_metadata(self.directory.join(CHAT_TEMPLATE_REVISION_FILE_NAME)).ok()?;
        Some((
            metadata.ino(),
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
        ))
    }

    fn publish_revision(&self) -> Result<()> {
        let mut contents = uuid::Uuid::new_v4().hyphenated().to_string().into_bytes();
        contents.push(b'\n');
        publish_owned_file(
            &self.directory,
            &self.directory.join(CHAT_TEMPLATE_REVISION_FILE_NAME),
            ".revision",
            &contents,
            "Mutator template revision",
        )
    }
}

/// Install one private regular file atomically and make its directory entry
/// durable. The temporary leaf contains only an internal prefix and a random
/// nonce; neither user-controlled names nor message text reach a path.
pub fn publish_owned_file(
    directory: &Path,
    destination: &Path,
    temporary_prefix: &str,
    contents: &[u8],
    label: &str,
) -> Result<()> {
    publish_owned_file_with(directory, destination, temporary_prefix, label, |file| {
        file.write_all(contents)
            .with_context(|| format!("write {label} stage"))
    })
}

pub fn publish_owned_file_with(
    directory: &Path,
    destination: &Path,
    temporary_prefix: &str,
    label: &str,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    publish_owned_file_stream(
        directory,
        destination,
        temporary_prefix,
        label,
        false,
        write,
        || Ok(()),
    )
}

pub fn publish_owned_file_with_publication(
    directory: &Path,
    destination: &Path,
    temporary_prefix: &str,
    label: &str,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
    after_publication: impl FnOnce() -> Result<()>,
) -> Result<()> {
    publish_owned_file_stream(
        directory,
        destination,
        temporary_prefix,
        label,
        false,
        write,
        after_publication,
    )
}

pub fn publish_immutable_owned_file_with(
    directory: &Path,
    destination: &Path,
    temporary_prefix: &str,
    label: &str,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    publish_owned_file_stream(
        directory,
        destination,
        temporary_prefix,
        label,
        true,
        write,
        || Ok(()),
    )
}

fn publish_owned_file_stream(
    directory: &Path,
    destination: &Path,
    temporary_prefix: &str,
    label: &str,
    immutable: bool,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
    after_publication: impl FnOnce() -> Result<()>,
) -> Result<()> {
    require_owned_real_directory(directory, label)?;
    let temporary = directory.join(format!(
        "{temporary_prefix}-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let staged = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&temporary)
            .with_context(|| format!("create {label} stage {}", temporary.display()))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "{label} stage is not a private owned regular file"
        );
        write(&mut file)?;
        file.sync_all()
            .with_context(|| format!("sync {label} stage"))?;
        let opened = file.metadata()?;
        let named = fs::symlink_metadata(&temporary)?;
        ensure!(
            opened.is_file()
                && opened.uid() == unsafe { libc::geteuid() }
                && opened.nlink() == 1
                && named.is_file()
                && !named.file_type().is_symlink()
                && named.dev() == opened.dev()
                && named.ino() == opened.ino(),
            "{label} stage was replaced before publication"
        );
        if immutable {
            use std::os::unix::ffi::OsStrExt;
            let source = std::ffi::CString::new(temporary.as_os_str().as_bytes())?;
            let target = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
            if unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    source.as_ptr(),
                    libc::AT_FDCWD,
                    target.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("publish {label}"));
            }
        } else {
            fs::rename(&temporary, destination).with_context(|| format!("publish {label}"))?;
        }
        after_publication()
    })();
    if let Err(error) = staged {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    sync_directory(directory, label)
}

fn validate_template(name: &str, text: &str) -> Result<ChatTemplate> {
    let name = validate_template_name(name)?;
    if text.is_empty() {
        bail!("the template message is empty");
    }
    let mut retained = String::new();
    retained
        .try_reserve_exact(text.len())
        .context("Not enough memory to keep the template message")?;
    retained.push_str(text);
    Ok(ChatTemplate {
        read_only: false,
        name,
        text: retained,
    })
}

pub fn validate_template_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("give this template a name");
    }
    if name.len() > MAX_CHAT_TEMPLATE_NAME_BYTES
        || name.chars().count() > MAX_CHAT_TEMPLATE_NAME_CHARACTERS
    {
        bail!("template names may contain at most {MAX_CHAT_TEMPLATE_NAME_CHARACTERS} characters");
    }
    if name.chars().any(char::is_control) {
        bail!("template names cannot contain line breaks or control characters");
    }
    Ok(name.to_owned())
}

fn template_file_leaf(name: &str) -> String {
    format!(
        "{}.json",
        seeddesk_core::digest::hex(Sha256::digest(name.as_bytes()))
    )
}

fn template_file_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(digest) = name.strip_suffix(".json") else {
        return false;
    };
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn read_template_file(path: &Path) -> Result<StoredChatTemplate> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open Mutator template {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Mutator template {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } && metadata.nlink() == 1,
        "Mutator template {} must be an owned regular file",
        path.display()
    );
    let bytes = crate::read_content_bytes(file)
        .with_context(|| format!("read Mutator template {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("parse Mutator template {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ChatTemplateStore) {
        let temporary = tempfile::tempdir().unwrap();
        let store = ChatTemplateStore::open(temporary.path()).unwrap();
        (temporary, store)
    }

    #[test]
    fn templates_round_trip_replace_and_delete_by_name() {
        let (_temporary, store) = store();
        assert_eq!(store.revision(), None);
        store.save("Daily check", "first message").unwrap();
        let first_revision = store.revision().unwrap();
        store.save("Another", "second message").unwrap();
        store.save("Daily check", "replacement").unwrap();
        let replaced_revision = store.revision().unwrap();
        assert_ne!(first_revision, replaced_revision);

        assert_eq!(
            store.load().unwrap(),
            vec![
                ChatTemplate {
                    read_only: false,
                    name: "Another".to_owned(),
                    text: "second message".to_owned(),
                },
                ChatTemplate {
                    read_only: false,
                    name: "Daily check".to_owned(),
                    text: "replacement".to_owned(),
                },
            ]
        );
        store.delete("Daily check").unwrap();
        assert_ne!(store.revision().unwrap(), replaced_revision);
        assert_eq!(store.load().unwrap().len(), 1);
        store.delete("Daily check").unwrap();
    }

    #[test]
    fn mixed_catalog_keeps_safe_messages_and_counts_every_rejection() {
        use std::os::unix::ffi::OsStrExt;
        let (_temporary, store) = store();
        store.save("Healthy", "usable message").unwrap();
        let misplaced = store.directory.join(template_file_leaf("other"));
        seeddesk_atomic_file::write(
            &misplaced,
            br#"{"schema":1,"name":"Misplaced","text":"copy this"}"#,
        )
        .unwrap();
        let invalid_name = store.directory.join(template_file_leaf("invalid"));
        seeddesk_atomic_file::write(
            &invalid_name,
            br#"{"schema":1,"name":"bad\tname","text":"also usable"}"#,
        )
        .unwrap();
        let malformed = store.directory.join(template_file_leaf("malformed"));
        seeddesk_atomic_file::write(&malformed, b"{broken").unwrap();
        seeddesk_atomic_file::write(
            store.directory.join(template_file_leaf("future")),
            br#"{"schema":2,"name":"Future","text":"unknown"}"#,
        )
        .unwrap();
        let too_long = store.directory.join(template_file_leaf("overlong"));
        seeddesk_atomic_file::write(&too_long, serde_json::to_vec(&serde_json::json!({"schema":1,"name":"n".repeat(MAX_CHAT_TEMPLATE_NAME_CHARACTERS + 1),"text":"long name message"})).unwrap()).unwrap();
        let link = store.directory.join(template_file_leaf("linked"));
        std::os::unix::fs::symlink(&malformed, &link).unwrap();
        let before = fs::read_dir(&store.directory)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let bytes = if fs::symlink_metadata(&path)
                    .unwrap()
                    .file_type()
                    .is_symlink()
                {
                    fs::read_link(&path)
                        .unwrap()
                        .as_os_str()
                        .as_bytes()
                        .to_vec()
                } else {
                    fs::read(&path).unwrap()
                };
                (path, bytes)
            })
            .collect::<Vec<_>>();
        let catalog = store.load_catalog().unwrap();
        assert_eq!(catalog.templates.len(), 4);
        assert_eq!(catalog.unreadable, 6);
        assert!(!catalog.transient);
        assert!(catalog.notice().unwrap().starts_with("6 unreadable."));
        assert!(
            !catalog
                .templates
                .iter()
                .find(|entry| entry.name == "Healthy")
                .unwrap()
                .read_only
        );
        assert!(catalog
            .templates
            .iter()
            .filter(|entry| entry.name != "Healthy")
            .all(|entry| entry.read_only));
        assert_eq!(
            fs::read(&misplaced).unwrap(),
            br#"{"schema":1,"name":"Misplaced","text":"copy this"}"#
        );
        for (path, bytes) in before {
            let after = if fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
            {
                fs::read_link(&path)
                    .unwrap()
                    .as_os_str()
                    .as_bytes()
                    .to_vec()
            } else {
                fs::read(&path).unwrap()
            };
            assert_eq!(after, bytes);
        }
        let transient = store
            .load_catalog_with(|path| {
                if path == malformed {
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "retry read").into())
                } else {
                    read_template_file(path)
                }
            })
            .unwrap();
        assert_eq!(transient.unreadable, 6);
        assert!(
            transient.transient,
            "a transient rejection wins over permanent ones"
        );
        fs::remove_file(malformed).unwrap();
        assert_eq!(store.load_catalog().unwrap().unreadable, 5);
    }

    #[test]
    fn template_names_are_trimmed_and_reject_control_text() {
        let (_temporary, store) = store();
        let saved = store.save("  Performance  ", "measure it").unwrap();
        assert_eq!(saved.name, "Performance");
        assert!(store.save("\n", "measure it").is_err());
        assert!(store.save("bad\tname", "measure it").is_err());
        assert!(store
            .save(
                &"n".repeat(MAX_CHAT_TEMPLATE_NAME_CHARACTERS + 1),
                "measure it"
            )
            .is_err());
        assert!(store.save("Empty", "").is_err());
        let content = "x".repeat(8 * 1024 * 1024 + 1);
        store.save("Large", &content).unwrap();
        let reopened = ChatTemplateStore::open(store.directory.parent().unwrap()).unwrap();
        assert_eq!(
            reopened
                .load()
                .unwrap()
                .iter()
                .find(|entry| entry.name == "Large")
                .unwrap()
                .text,
            content
        );
    }

    #[test]
    fn matching_symlinks_and_malformed_files_are_refused() {
        use std::os::unix::fs::symlink;

        let (temporary, store) = store();
        let name = "linked";
        let outside = temporary.path().join("outside");
        seeddesk_atomic_file::write(&outside, b"{}").unwrap();
        symlink(&outside, store.directory.join(template_file_leaf(name))).unwrap();
        assert!(store.load().is_err());
        fs::remove_file(store.directory.join(template_file_leaf(name))).unwrap();

        let path = store.directory.join(template_file_leaf("large"));
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        let file = fs::File::create(path).unwrap();
        file.set_len(8 * 1024 * 1024 + 1).unwrap();
        assert!(store.load().is_err());
    }

    #[test]
    fn unrelated_files_do_not_become_templates() {
        let (_temporary, store) = store();
        seeddesk_atomic_file::write(store.directory.join("notes.txt"), b"not a template").unwrap();
        seeddesk_atomic_file::write(
            store.directory.join(".template-dead.tmp"),
            b"not a template",
        )
        .unwrap();
        assert!(store.load().unwrap().is_empty());
    }

    #[test]
    fn template_count_is_not_limited_and_each_template_stays_deletable() {
        let (_temporary, store) = store();
        for index in 0..=256 {
            let name = format!("Template {index:02}");
            let stored = StoredChatTemplate {
                schema: CHAT_TEMPLATE_SCHEMA,
                name: name.clone(),
                text: "message".to_owned(),
            };
            seeddesk_atomic_file::write(
                store.directory.join(template_file_leaf(&name)),
                serde_json::to_vec(&stored).unwrap(),
            )
            .unwrap();
        }

        assert_eq!(store.load().unwrap().len(), 256 + 1);
        store.save("One more", "message").unwrap();
        store.delete("Template 00").unwrap();
        assert_eq!(store.load().unwrap().len(), 257);
    }
}
