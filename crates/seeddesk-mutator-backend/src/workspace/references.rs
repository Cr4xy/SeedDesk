//! A Git reference's value read from the files Git keeps it in, without
//! starting Git.
//!
//! A chat host's Git reads are sandboxed processes, and each one is a fork of
//! the host, a containment chain and a `git`. Asking Git where a branch points
//! costs all of that, while the answer is a few bytes in one file. The
//! questions that recur — has the base branch moved, has this coordinator's
//! branch moved since a child's commit was last found missing from it — are
//! answered here from the loose reference file or `packed-refs`, the way Git's
//! files backend resolves them.
//!
//! Anything this does not recognise is an error rather than an answer: the
//! reftable backend, a per-worktree namespace, a value that is no object id, a
//! symbolic chain that does not end. Every caller then asks Git, so the reader
//! can only make a repeated question cheaper, never answer it differently.

use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The longest loose reference file this reads; Git writes an object id or
/// one `ref:` line.
const MAX_LOOSE_REFERENCE_BYTES: u64 = 4096;

/// The largest `packed-refs` this reads. A repository with every chat's branch
/// and accounted snapshot packed holds a few megabytes at most.
const MAX_PACKED_REFERENCES_BYTES: u64 = 64 * 1024 * 1024;

/// How many symbolic references one resolution follows, as Git does.
const MAX_SYMBOLIC_DEPTH: usize = 5;

pub const MERGE_MANAGER_REFERENCES: &str = "refs/seeddesk/merge-manager/";
pub const ACCOUNTED_REFERENCES: &str = "refs/seeddesk/chat-range/accounted/";

const MAX_LISTED_DIRECTORIES: usize = 4096;

/// Which `packed-refs` a cached copy was read from: a rewrite renames a new
/// file into place, so its inode or times change with every update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    modified_ns: i128,
    changed_ns: i128,
}

impl FileStamp {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
            changed_ns: i128::from(metadata.ctime()) * 1_000_000_000
                + i128::from(metadata.ctime_nsec()),
        }
    }
}

/// Reads references of one repository, keeping the last `packed-refs` it read
/// for as long as that file stays the same.
#[derive(Clone, Debug)]
pub struct ReferenceFiles {
    common: PathBuf,
    private: Option<PathBuf>,
    packed: Option<(FileStamp, Arc<str>)>,
}

impl ReferenceFiles {
    /// References of the repository whose common Git directory is `common`.
    /// `private` is a linked worktree's own administration directory, which
    /// holds that worktree's `HEAD`; without it `HEAD` is the main worktree's.
    pub fn new(common: &Path, private: Option<&Path>) -> Self {
        Self {
            common: common.to_owned(),
            private: private.map(Path::to_owned),
            packed: None,
        }
    }

    /// References of the repository checked out at `repository`, a main
    /// checkout whose `.git` is a directory, or a bare repository.
    pub fn of_checkout(repository: &Path) -> Result<Self> {
        let dot_git = repository.join(".git");
        let metadata = fs::symlink_metadata(&dot_git);
        let common = match metadata {
            Ok(metadata) if metadata.is_dir() => dot_git,
            Ok(_) => bail!(
                "{} is a linked worktree, not a checkout",
                repository.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                ensure!(
                    repository.join("HEAD").is_file() && repository.join("objects").is_dir(),
                    "{} is not a Git repository",
                    repository.display()
                );
                repository.to_owned()
            }
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", dot_git.display()))
            }
        };
        Ok(Self::new(&common, None))
    }

    /// The object id `name` points at, following symbolic references, or
    /// `None` when no such reference exists. `name` is a full reference name
    /// under `refs/`, `HEAD`, or `main-worktree/HEAD`.
    pub fn resolve(&mut self, name: &str) -> Result<Option<String>> {
        ensure!(
            !self.common.join("reftable").exists(),
            "the repository keeps its references in a reftable"
        );
        let mut name = name.to_owned();
        for _ in 0..=MAX_SYMBOLIC_DEPTH {
            match self.read_one(&name)? {
                Value::Missing => return Ok(None),
                Value::Object(oid) => return Ok(Some(oid)),
                Value::Symbolic(target) => name = target,
            }
        }
        bail!("symbolic reference chain is too long")
    }

    /// Lists refs under namespace root accepted by wanted, returning OIDs or "ref: <target>" for
    /// symrefs; loose refs override packed ones per Git semantics.
    pub fn listed(
        &mut self,
        root: &str,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<BTreeMap<String, String>> {
        ensure!(
            !self.common.join("reftable").exists(),
            "the repository keeps its references in a reftable"
        );
        ensure!(
            root.starts_with("refs/") && root.ends_with('/') && !root.contains(".."),
            "{root:?} is not a reference namespace"
        );
        let mut listed = BTreeMap::new();
        if let Some(packed) = self.packed()? {
            for line in packed.lines() {
                if line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                let Some((oid, reference)) = line.split_once(' ') else {
                    bail!("packed-refs holds a line that names no reference");
                };
                if reference.starts_with(root) && wanted(reference) {
                    ensure!(
                        is_object_id(oid),
                        "packed-refs names {reference} with no object id"
                    );
                    listed.insert(reference.to_owned(), oid.to_owned());
                }
            }
        }
        let mut pending = vec![root.trim_end_matches('/').to_owned()];
        let mut visited = 0_usize;
        while let Some(directory) = pending.pop() {
            visited += 1;
            ensure!(
                visited <= MAX_LISTED_DIRECTORIES,
                "{root} holds too many directories"
            );
            let entries = match fs::read_dir(self.common.join(&directory)) {
                Ok(entries) => entries,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue
                }
                Err(error) => return Err(error).with_context(|| format!("list {directory}")),
            };
            for entry in entries {
                let entry = entry.with_context(|| format!("list {directory}"))?;
                let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                    bail!("{directory} holds a name that is not UTF-8");
                };
                // A lock is an update in progress, never a reference.
                if name.ends_with(".lock") {
                    continue;
                }
                let reference = format!("{directory}/{name}");
                let kind = entry
                    .file_type()
                    .with_context(|| format!("inspect {reference}"))?;
                if kind.is_dir() {
                    pending.push(reference);
                } else if wanted(&reference) {
                    let Some(bytes) =
                        read_bounded(&self.common.join(&reference), MAX_LOOSE_REFERENCE_BYTES)?
                    else {
                        // Removed or packed since the directory was read.
                        continue;
                    };
                    let value =
                        match parse_loose(&bytes).with_context(|| format!("read {reference}"))? {
                            Value::Object(oid) => oid,
                            Value::Symbolic(target) => format!("ref: {target}"),
                            Value::Missing => continue,
                        };
                    listed.insert(reference, value);
                }
            }
        }
        Ok(listed)
    }

    /// One digest of every reference `merged_in_commits` reads: where
    /// `canonical` points (when named), each accounted integration snapshot,
    /// and the merge manager's integration references.
    pub fn accounting_state(&mut self, canonical: Option<&str>) -> Result<String> {
        use sha2::Digest;
        let mut digest = sha2::Sha256::new();
        let canonical = match canonical {
            Some(reference) => self.resolve(reference)?,
            None => None,
        };
        digest.update(canonical.as_deref().unwrap_or("-").as_bytes());
        digest.update(b"\n");
        let integrations = self.listed(MERGE_MANAGER_REFERENCES, |name| {
            name.strip_prefix(MERGE_MANAGER_REFERENCES)
                .is_some_and(|rest| {
                    rest == "integration"
                        || rest
                            .strip_suffix("/integration")
                            .is_some_and(|key| !key.is_empty() && !key.contains('/'))
                })
        })?;
        let accounted = self.listed(ACCOUNTED_REFERENCES, |_| true)?;
        for (name, value) in integrations.iter().chain(&accounted) {
            digest.update(name.as_bytes());
            digest.update(b" ");
            digest.update(value.as_bytes());
            digest.update(b"\n");
        }
        Ok(seeddesk_core::digest::hex(digest.finalize()))
    }

    fn read_one(&mut self, name: &str) -> Result<Value> {
        let path = match name {
            "HEAD" => self.private.as_deref().unwrap_or(&self.common).join("HEAD"),
            "main-worktree/HEAD" => self.common.join("HEAD"),
            _ => {
                ensure!(
                    name.starts_with("refs/")
                        && !["refs/worktree/", "refs/bisect/", "refs/rewritten/"]
                            .iter()
                            .any(|private| name.starts_with(private))
                        && name
                            .split('/')
                            .all(|part| !part.is_empty() && part != "." && part != "..")
                        && !name.contains(['\\', '\0', ' ', '~', '^', ':', '?', '*', '[']),
                    "{name:?} is not a shared reference this reads"
                );
                self.common.join(name)
            }
        };
        match read_bounded(&path, MAX_LOOSE_REFERENCE_BYTES)? {
            Some(bytes) => parse_loose(&bytes).with_context(|| format!("read {name}")),
            // A pseudo-reference such as HEAD is never packed.
            None if !name.starts_with("refs/") => Ok(Value::Missing),
            None => Ok(self
                .packed_value(name)?
                .map_or(Value::Missing, Value::Object)),
        }
    }

    fn packed_value(&mut self, name: &str) -> Result<Option<String>> {
        let Some(packed) = self.packed()? else {
            return Ok(None);
        };
        for line in packed.lines() {
            if line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            let Some((oid, reference)) = line.split_once(' ') else {
                bail!("packed-refs holds a line that names no reference");
            };
            if reference == name {
                ensure!(
                    is_object_id(oid),
                    "packed-refs names {name} with no object id"
                );
                return Ok(Some(oid.to_owned()));
            }
        }
        Ok(None)
    }

    fn packed(&mut self) -> Result<Option<Arc<str>>> {
        let path = self.common.join("packed-refs");
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.packed = None;
                return Ok(None);
            }
            Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
        };
        let stamp = FileStamp::of(&metadata);
        if let Some((cached, text)) = &self.packed {
            if *cached == stamp {
                return Ok(Some(text.clone()));
            }
        }
        let Some(bytes) = read_bounded(&path, MAX_PACKED_REFERENCES_BYTES)? else {
            self.packed = None;
            return Ok(None);
        };
        let text: Arc<str> = String::from_utf8(bytes)
            .context("packed-refs is not UTF-8")?
            .into();
        // Read the stamp before the file so a concurrent rewrite leaves an older stamp and
        // invalidates on the next check.
        self.packed = Some((stamp, text.clone()));
        Ok(Some(text))
    }
}

enum Value {
    Missing,
    Object(String),
    Symbolic(String),
}

fn parse_loose(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes).context("the reference is not UTF-8")?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    if let Some(target) = text.strip_prefix("ref: ") {
        ensure!(!target.contains('\n'), "the symbolic reference spans lines");
        return Ok(Value::Symbolic(target.trim().to_owned()));
    }
    ensure!(is_object_id(text), "the reference holds no object id");
    Ok(Value::Object(text.to_owned()))
}

fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The bytes of a regular file of at most `limit` bytes, or `None` when there
/// is no file there: nothing at all, or a directory of longer reference names.
fn read_bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {}", path.display()))?;
    if metadata.is_dir() {
        return Ok(None);
    }
    ensure!(
        metadata.is_file(),
        "{} is not a regular file",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{} is larger than a reference",
        path.display()
    );
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(repository: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn repository() -> (tempfile::TempDir, PathBuf, String) {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().join("repository");
        fs::create_dir(&repository).unwrap();
        git(&repository, &["init", "-q", "-b", "main"]);
        git(
            &repository,
            &["commit", "-q", "--allow-empty", "-m", "first"],
        );
        let first = git(&repository, &["rev-parse", "HEAD"]);
        (temporary, repository, first)
    }

    #[test]
    fn loose_packed_symbolic_and_missing_references_read_as_git_reads_them() {
        let (_temporary, repository, first) = repository();
        git(&repository, &["branch", "packed"]);
        git(&repository, &["pack-refs", "--all"]);
        git(
            &repository,
            &["commit", "-q", "--allow-empty", "-m", "second"],
        );
        let second = git(&repository, &["rev-parse", "HEAD"]);
        git(
            &repository,
            &["update-ref", "refs/seeddesk/nested/name", &second],
        );
        let mut references = ReferenceFiles::of_checkout(&repository).unwrap();

        assert_eq!(
            references.resolve("refs/heads/main").unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            references.resolve("refs/heads/packed").unwrap(),
            Some(first.clone())
        );
        assert_eq!(references.resolve("HEAD").unwrap(), Some(second.clone()));
        assert_eq!(
            references.resolve("main-worktree/HEAD").unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            references.resolve("refs/seeddesk/nested/name").unwrap(),
            Some(second.clone())
        );
        assert_eq!(references.resolve("refs/heads/absent").unwrap(), None);
        assert_eq!(references.resolve("refs/seeddesk/nested").unwrap(), None);

        // A loose value overrides the packed one, and a repacked reference
        // keeps its value once its loose file is gone.
        git(&repository, &["update-ref", "refs/heads/packed", &second]);
        assert_eq!(
            references.resolve("refs/heads/packed").unwrap(),
            Some(second.clone())
        );
        git(&repository, &["pack-refs", "--all"]);
        assert!(!repository.join(".git/refs/heads/packed").exists());
        assert_eq!(
            references.resolve("refs/heads/packed").unwrap(),
            Some(second.clone())
        );
        git(&repository, &["update-ref", "-d", "refs/heads/packed"]);
        assert_eq!(references.resolve("refs/heads/packed").unwrap(), None);
    }

    #[test]
    fn a_namespace_lists_loose_and_packed_references_the_way_git_lists_them() {
        let (_temporary, repository, first) = repository();
        git(
            &repository,
            &["commit", "-q", "--allow-empty", "-m", "second"],
        );
        let second = git(&repository, &["rev-parse", "HEAD"]);
        for (name, oid) in [
            ("refs/seeddesk/chat-range/accounted/a", &first),
            ("refs/seeddesk/chat-range/accounted/b", &first),
            ("refs/seeddesk/merge-manager/integration", &first),
            ("refs/seeddesk/merge-manager/0123/integration", &first),
            ("refs/seeddesk/merge-manager/0123/proposals/x", &first),
        ] {
            git(&repository, &["update-ref", name, oid]);
        }
        git(&repository, &["pack-refs", "--all"]);
        git(
            &repository,
            &[
                "update-ref",
                "refs/seeddesk/chat-range/accounted/b",
                &second,
            ],
        );
        git(
            &repository,
            &[
                "update-ref",
                "refs/seeddesk/chat-range/accounted/c",
                &second,
            ],
        );
        seeddesk_atomic_file::write(
            repository.join(".git/refs/seeddesk/chat-range/accounted/d.lock"),
            "in progress\n",
        )
        .unwrap();
        let mut references = ReferenceFiles::of_checkout(&repository).unwrap();

        let integrations = references
            .listed("refs/seeddesk/merge-manager/", |name| {
                name.ends_with("/integration")
            })
            .unwrap();
        assert_eq!(
            integrations.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "refs/seeddesk/merge-manager/0123/integration",
                "refs/seeddesk/merge-manager/integration"
            ]
        );
        let accounted = references
            .listed("refs/seeddesk/chat-range/accounted/", |_| true)
            .unwrap();
        let expected = git(
            &repository,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/seeddesk/chat-range/accounted/",
            ],
        );
        assert_eq!(
            accounted
                .iter()
                .map(|(name, oid)| format!("{name} {oid}"))
                .collect::<Vec<_>>()
                .join("\n"),
            expected
        );
        assert!(references
            .listed("refs/absent/", |_| true)
            .unwrap()
            .is_empty());
        assert!(references.listed("refs/seeddesk", |_| true).is_err());
    }

    #[test]
    fn a_linked_worktree_reads_its_own_head_and_the_shared_references() {
        let (temporary, repository, first) = repository();
        let linked = temporary.path().join("linked");
        git(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        git(&linked, &["commit", "-q", "--allow-empty", "-m", "side"]);
        let side = git(&linked, &["rev-parse", "HEAD"]);
        let common = PathBuf::from(git(&linked, &["rev-parse", "--git-common-dir"]));
        let private = PathBuf::from(git(&linked, &["rev-parse", "--absolute-git-dir"]));
        let mut references = ReferenceFiles::new(&common, Some(&private));

        assert_eq!(references.resolve("HEAD").unwrap(), Some(side.clone()));
        assert_eq!(
            references.resolve("main-worktree/HEAD").unwrap(),
            Some(first)
        );
        assert_eq!(references.resolve("refs/heads/side").unwrap(), Some(side));
    }

    #[test]
    fn what_the_files_cannot_answer_is_refused_rather_than_guessed() {
        let (_temporary, repository, _) = repository();
        let mut references = ReferenceFiles::of_checkout(&repository).unwrap();
        assert!(references.resolve("refs/worktree/own").is_err());
        assert!(references.resolve("refs/heads/../HEAD").is_err());
        assert!(references.resolve("main").is_err());
        seeddesk_atomic_file::write(repository.join(".git/refs/heads/broken"), "not an object\n")
            .unwrap();
        assert!(references.resolve("refs/heads/broken").is_err());
        seeddesk_atomic_file::write(
            repository.join(".git/refs/heads/loop"),
            "ref: refs/heads/loop\n",
        )
        .unwrap();
        assert!(references.resolve("refs/heads/loop").is_err());
        fs::create_dir(repository.join(".git/reftable")).unwrap();
        assert!(references.resolve("refs/heads/main").is_err());
    }
}
