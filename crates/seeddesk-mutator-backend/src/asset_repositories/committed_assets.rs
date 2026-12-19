//! Asset discovery against exact Git object identities, never clone contents.
use super::{
    clone_folder_present, git_command, run_git, text, BoundedCommandOutput, GitSetup,
    LOCAL_GIT_TIMEOUT,
};
use seeddesk_asset_repositories::{
    assets::{self, EntryKind, Source, SourceError},
    theme_installation::valid_commit,
    Locations,
};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

/// These queries read the repository root, trees and raw blobs without any
/// checkout filters. Running checkout maintenance here could overwrite a
/// co-developer's index and files while inspecting a committed package.
fn read_git<'a>(
    locations: &Locations,
    directory: &Path,
    arguments: impl IntoIterator<Item = &'a OsStr>,
) -> io::Result<BoundedCommandOutput> {
    let git_directory = directory.join(".git");
    if !clone_folder_present(&git_directory)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The clone has no Git directory.",
        ));
    }
    clone_folder_present(&git_directory.join("info"))?;
    run_git(
        git_command(locations, GitSetup::Hermetic, Some(directory), arguments),
        LOCAL_GIT_TIMEOUT,
    )
}

#[derive(Clone)]
struct Entry {
    kind: EntryKind,
    object: String,
    bytes: Option<usize>,
}
pub(super) struct Committed<'a> {
    locations: &'a Locations,
    directory: &'a Path,
    commit: String,
    directories: Vec<String>,
    entries: RefCell<BTreeMap<PathBuf, Option<Entry>>>,
}
impl<'a> Committed<'a> {
    pub(super) fn open(
        locations: &'a Locations,
        directory: &'a Path,
        commit: &str,
    ) -> Result<Self, String> {
        if !valid_commit(commit) {
            return Err("The repository commit is invalid.".into());
        }
        let top = text(read_git(
            locations,
            directory,
            ["rev-parse", "--path-format=absolute", "--show-toplevel"].map(OsStr::new),
        ))?;
        let expected = std::fs::canonicalize(directory).map_err(|error| error.to_string())?;
        if Path::new(top.trim()) != expected {
            return Err("The asset source is not the root of its repository.".into());
        }
        let root = list(locations, directory, commit, &[])?;
        let directories = root
            .iter()
            .filter(|(_, entry)| entry.kind == EntryKind::Directory)
            .map(|(path, _)| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        if directories.len() > assets::MAX_PACKAGES {
            return Err("The repository has more than 4096 top-level directories.".into());
        }
        let mut entries = root
            .into_iter()
            .map(|(path, entry)| (path, Some(entry)))
            .collect::<BTreeMap<_, _>>();
        // Batch the two manifest lookups. Ordinary app source trees can be
        // large; discovering a package never needs to enumerate their files.
        let manifests = directories
            .iter()
            .filter(|id| !id.starts_with('.'))
            .flat_map(|id| {
                [
                    PathBuf::from(id).join(assets::APP_MANIFEST),
                    PathBuf::from(id).join(assets::ASSET_MANIFEST),
                ]
            })
            .collect::<Vec<_>>();
        for chunk in manifests.chunks(128) {
            for path in chunk {
                entries.insert(path.clone(), None);
            }
            entries.extend(
                list(locations, directory, commit, chunk)?
                    .into_iter()
                    .map(|(path, entry)| (path, Some(entry))),
            );
        }
        Ok(Self {
            locations,
            directory,
            commit: commit.into(),
            directories,
            entries: RefCell::new(entries),
        })
    }

    fn entry(&self, path: &Path) -> Result<Option<Entry>, String> {
        if let Some(entry) = self.entries.borrow().get(path) {
            return Ok(entry.clone());
        }
        let found = list(
            self.locations,
            self.directory,
            &self.commit,
            &[path.to_owned()],
        )?
        .remove(path);
        self.entries
            .borrow_mut()
            .insert(path.to_owned(), found.clone());
        Ok(found)
    }

    /// Look up these paths together, so reading many files of one package
    /// costs one listing per 128 paths rather than one each.
    pub(super) fn prefetch(&self, paths: &[PathBuf]) -> Result<(), String> {
        let missing = paths
            .iter()
            .filter(|path| !self.entries.borrow().contains_key(*path))
            .cloned()
            .collect::<Vec<_>>();
        for chunk in missing.chunks(128) {
            let mut found = list(self.locations, self.directory, &self.commit, chunk)?;
            let mut entries = self.entries.borrow_mut();
            for path in chunk {
                entries.insert(path.clone(), found.remove(path));
            }
        }
        Ok(())
    }

    pub(super) fn fingerprint(&self, package: &assets::Package) -> String {
        let mut hash = Sha256::new();
        // Discovery already visited these exact paths; no process is needed.
        // The package directory's own tree identity covers every bundle file
        // its theme may declare, so a changed bundle file is validated again.
        let entries = self.entries.borrow();
        for file in [
            package.directory.clone(),
            package.directory.join(assets::ASSET_MANIFEST),
            package.directory.join(&package.file),
        ] {
            hash.update(file.as_os_str().as_encoded_bytes());
            hash.update([0]);
            if let Some(Some(entry)) = entries.get(&file) {
                hash.update(entry.object.as_bytes());
            }
            hash.update([0]);
        }
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

fn list(
    locations: &Locations,
    directory: &Path,
    commit: &str,
    paths: &[PathBuf],
) -> Result<BTreeMap<PathBuf, Entry>, String> {
    let mut arguments = vec![
        OsStr::new("--no-replace-objects"),
        OsStr::new("--literal-pathspecs"),
        OsStr::new("ls-tree"),
        OsStr::new("-l"),
        OsStr::new("-z"),
        OsStr::new(commit),
        OsStr::new("--"),
    ];
    arguments.extend(paths.iter().map(|path| path.as_os_str()));
    let listed = text(read_git(locations, directory, arguments))?;
    let mut entries = BTreeMap::new();
    for line in listed.split('\0').filter(|line| !line.is_empty()) {
        let (description, path) = line
            .split_once('\t')
            .ok_or("The committed file list is malformed.")?;
        let mut fields = description.split_whitespace();
        let mode = fields.next().ok_or("A committed file has no mode.")?;
        let _kind = fields.next().ok_or("A committed file has no kind.")?;
        let object = fields
            .next()
            .ok_or("A committed file has no identity.")?
            .to_owned();
        let bytes = fields.next().and_then(|size| size.parse().ok());
        let kind = match mode {
            "040000" => EntryKind::Directory,
            "100644" | "100755" => EntryKind::File,
            _ => EntryKind::Other,
        };
        if !valid_commit(&object) {
            return Err("The committed file list has an unsupported object.".into());
        }
        entries.insert(
            PathBuf::from(path),
            Entry {
                kind,
                object,
                bytes,
            },
        );
    }
    Ok(entries)
}
impl Source for Committed<'_> {
    fn directories(&self) -> Result<Vec<String>, String> {
        Ok(self.directories.clone())
    }
    fn kind(&self, path: &Path) -> Result<Option<EntryKind>, String> {
        Ok(self.entry(path)?.map(|entry| entry.kind))
    }
    fn read(&self, path: &Path, limit: usize) -> Result<Vec<u8>, String> {
        self.read_classified(path, limit)
            .map_err(|error| error.to_string())
    }
    fn read_classified(&self, path: &Path, limit: usize) -> Result<Vec<u8>, SourceError> {
        let entry = self
            .entry(path)
            .map_err(SourceError::Operational)?
            .ok_or("The committed package file is missing.")?;
        if entry.kind != EntryKind::File {
            return Err(
                "The committed package file is not regular or exceeds its size limit.".into(),
            );
        }
        let bytes = entry.bytes.ok_or_else(|| {
            SourceError::Operational("The committed file list has no valid file size.".into())
        })?;
        if bytes > limit {
            return Err("The committed package file exceeds its size limit.".into());
        }
        let output = read_git(
            self.locations,
            self.directory,
            [
                "--no-replace-objects",
                "cat-file",
                "blob",
                entry.object.as_str(),
            ]
            .map(OsStr::new),
        )
        .map_err(|error| SourceError::Operational(error.to_string()))?;
        if !output.status.success() {
            return Err(SourceError::Operational(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ));
        }
        if output.stdout.len() > limit {
            return Err("The committed package file exceeds its size limit.".into());
        }
        Ok(output.stdout)
    }
}
