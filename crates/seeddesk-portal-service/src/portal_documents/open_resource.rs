//! Incoming OpenURI descriptors. All filesystem and document-service calls in
//! this module run on the public service's bounded worker, never its dispatcher.
use super::*;
use seeddesk_core::link_free::{open_beneath, open_link_free, ObjectKind};
use std::os::{
    fd::{AsFd, AsRawFd, IntoRawFd},
    unix::fs::MetadataExt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    directory: bool,
}
fn identity(metadata: &fs::Metadata) -> Result<Identity> {
    if !metadata.is_file() && !metadata.is_dir() {
        bail!("Only named regular files and folders can be opened.");
    }
    if metadata.nlink() == 0 {
        bail!("That file has been deleted.");
    }
    Ok(Identity {
        device: metadata.dev(),
        inode: metadata.ino(),
        directory: metadata.is_dir(),
    })
}

pub struct OpenResource {
    descriptor: fs::File,
    caller: CallerAccess,
    source: PathBuf,
    source_identity: Identity,
    pub path: PathBuf,
    /// For a document the portal mediates, the object it holds and the names
    /// below it: the host object is reached by these, never by `path`.
    document: Option<DocumentLocation>,
    host_descriptor: fs::File,
    host_identity: Identity,
    source_document: Option<SourceDocument>,
    pub writable: bool,
}
struct SourceDocument {
    endpoint: DocumentEndpoint,
    document_id: String,
    application_id: String,
    writable: bool,
}
/// Opens a mediated document path without following symlinks in the document root itself; symlinks
/// below a shared folder are followed only while they remain inside that granted folder.
fn open_document_object(document: &DocumentLocation, directory: bool) -> Result<OwnedFd> {
    let kind = if directory {
        ObjectKind::Folder
    } else {
        ObjectKind::File
    };
    if document.suffix.as_os_str().is_empty() {
        return open_link_free(&document.host, kind, false)
            .context("open the document's object without following a link");
    }
    let folder = open_link_free(&document.host, ObjectKind::Folder, false)
        .context("open the document's folder without following a link")?;
    open_beneath(folder.as_fd(), &document.suffix, kind, false)
        .context("open a name within the document's folder")
}

/// The identity of the object `path` names now: for a mediated document by
/// the same link-free opens that pinned it, otherwise by the caller's name.
fn current_host_identity(
    document: Option<&DocumentLocation>,
    path: &Path,
    directory: bool,
) -> Result<Identity> {
    match document {
        Some(document) => {
            identity(&fs::File::from(open_document_object(document, directory)?).metadata()?)
        }
        None => identity(&fs::metadata(path)?),
    }
}

fn source_permissions_allow(permissions: Option<&BTreeSet<String>>, writable: bool) -> bool {
    permissions.is_some_and(|permissions| {
        permissions.contains("read") && (!writable || permissions.contains("write"))
    })
}
impl OpenResource {
    pub fn directory(&self) -> bool {
        self.host_identity.directory
    }
    pub fn confined_application(&self) -> Option<&str> {
        match &self.caller {
            CallerAccess::Flatpak { application_id, .. } => Some(application_id),
            CallerAccess::Native { .. } => None,
        }
    }
    /// Source-document authority remains tied to the original proven sandbox,
    /// not to an application ID inferred from a filename or metadata alone.
    pub fn source_document_application(&self) -> Option<&str> {
        self.source_document
            .as_ref()
            .map(|source| source.application_id.as_str())
    }
    /// Convert this already mediated/pinned exact object to read access. This
    /// runs under the adapter account only after its caller admission; it does
    /// not claim that an arbitrary O_PATH descriptor grants read permission.
    pub fn read_descriptor(&self) -> Result<OwnedFd> {
        self.revalidate()?;
        let file = fs::File::options()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            // descriptor-path: in-process this adapter reopens its own pinned host descriptor for reading
            .open(format!(
                "/proc/self/fd/{}",
                self.host_descriptor.as_raw_fd()
            ))?;
        if self.host_identity.directory || identity(&file.metadata()?)? != self.host_identity {
            bail!("the mediated object changed before read admission");
        }
        self.revalidate()?;
        Ok(file.into())
    }
    /// The pinned host object itself, opened without following a link, for
    /// a program that only reads it in a sandbox, such as the file-type check.
    pub fn host_object(&self) -> &fs::File {
        &self.host_descriptor
    }
    /// Recheck both views while the original descriptor still pins its object.
    pub fn revalidate(&self) -> Result<()> {
        self.revalidate_with(document_info)
    }
    fn revalidate_with(
        &self,
        read_document: impl FnOnce(&DocumentEndpoint, &str) -> Result<(Vec<u8>, DocumentPermissions)>,
    ) -> Result<()> {
        if let Some(source) = self.source_document.as_ref() {
            let (_, permissions) = read_document(&source.endpoint, &source.document_id)?;
            if !source_permissions_allow(permissions.get(&source.application_id), source.writable) {
                bail!("The requesting application no longer has the required document access.");
            }
        }
        if !self.caller.still_alive()
            || identity(&self.descriptor.metadata()?)? != self.source_identity
            || identity(&fs::metadata(&self.source)?)? != self.source_identity
            || identity(&self.host_descriptor.metadata()?)? != self.host_identity
            || current_host_identity(
                self.document.as_ref(),
                &self.path,
                self.host_identity.directory,
            )? != self.host_identity
        {
            bail!("The file or the application changed before it could be opened.");
        }
        Ok(())
    }
}

pub fn resolve(
    endpoint: Option<&DocumentEndpoint>,
    pid: u32,
    descriptor: OwnedFd,
    writable: bool,
) -> Result<OpenResource> {
    let caller = classify_caller(pid)?;
    // SAFETY: ownership moves once from the received descriptor into File.
    let descriptor = unsafe { fs::File::from_raw_fd(descriptor.into_raw_fd()) };
    let source_identity = identity(&descriptor.metadata()?)?;
    // SAFETY: F_GETFL only inspects the live descriptor.
    let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error()).context("inspect the file access mode");
    }
    if flags & libc::O_PATH == 0 && flags & libc::O_ACCMODE == libc::O_WRONLY {
        bail!("This file descriptor does not grant read access.");
    }
    if writable
        && (source_identity.directory
            || flags & libc::O_PATH != 0
            || flags & libc::O_ACCMODE == libc::O_RDONLY)
    {
        bail!("This file descriptor does not grant write access.");
    }
    // descriptor-path: in-process this process reads the name of the descriptor it received
    let named = fs::read_link(format!("/proc/self/fd/{}", descriptor.as_raw_fd()))?;
    let raw = named.as_os_str().as_bytes();
    if !seeddesk_core::resource_choice::valid_path(raw) {
        bail!("The file has no usable local name.");
    }
    // The caller's own view: for a sandboxed application, whose call arrives
    // through its bus proxy, that of its sandbox rather than the proxy's.
    let view = caller_view(&caller)?;
    let source = PathBuf::from(format!("/proc/{view}/root")).join(named.strip_prefix("/")?);
    if identity(&fs::metadata(&source)?)? != source_identity {
        bail!("The file does not match the caller's filesystem view.");
    }
    let document = endpoint
        .map(|endpoint| resolve_document_location(endpoint, &caller, raw))
        .transpose()?
        .flatten();
    let mediated = document.is_some();
    let source_document = if mediated {
        if let CallerAccess::Flatpak { application_id, .. } = &caller {
            let endpoint = endpoint.expect("a mediated document has an endpoint");
            let prefixes = [
                PathBuf::from("/run/flatpak/doc"),
                PathBuf::from(format!("/run/user/{}/doc", endpoint.uid)),
            ];
            let document_id = prefixes
                .iter()
                .find_map(|prefix| named.strip_prefix(prefix).ok())
                .and_then(|relative| relative.components().next())
                .and_then(|component| match component {
                    Component::Normal(id) => id.to_str(),
                    _ => None,
                })
                .filter(|id| valid_document_id(id))
                .context("The incoming document has no verifiable identity.")?;
            Some(SourceDocument {
                endpoint: endpoint.clone(),
                document_id: document_id.to_owned(),
                application_id: application_id.clone(),
                writable,
            })
        } else {
            None
        }
    } else {
        None
    };
    let path = document.as_ref().map_or(named, DocumentLocation::joined);
    if path.starts_with("/proc") || path.starts_with("/sys") || path.starts_with("/dev") {
        bail!("That object has no supported persistent local path.");
    }
    // Mediated paths forbid escaping symlinks; caller-view paths keep ordinary open so linked paths
    // (e.g. a linked home folder) work, relying on the identity check below to prove ownership.
    let host_descriptor = fs::File::from(
        match &document {
            Some(document) => open_document_object(document, source_identity.directory),
            None => open_path(&path, source_identity.directory),
        }
        .context("The file cannot be reached outside the application's sandbox.")?,
    );
    let host_identity = identity(&host_descriptor.metadata()?)?;
    if !mediated && host_identity != source_identity {
        bail!("The local name resolves to a different file outside the application.");
    }
    let resource = OpenResource {
        descriptor,
        caller,
        source,
        source_identity,
        path,
        document,
        host_descriptor,
        host_identity,
        source_document,
        writable,
    };
    resource.revalidate()?;
    Ok(resource)
}

/// Export exactly the selected existing object, never its containing directory
/// as a save grant. The rollback remains provisional until the launch handoff.
pub fn grant(
    endpoint: &DocumentEndpoint,
    resource: &OpenResource,
    application_id: &str,
) -> Result<PreparedSelection> {
    resource.revalidate()?;
    if !valid_application_id(application_id) {
        bail!("The selected sandbox has no valid identity.");
    }
    require_documents_version(endpoint)?;
    let raw = resource.path.as_os_str().as_bytes();
    let prior = lookup_document(endpoint, raw)?;
    let prior_permissions = if prior.is_empty() {
        BTreeSet::new()
    } else {
        document_info(endpoint, &prior)?
            .1
            .remove(application_id)
            .unwrap_or_default()
    };
    let permissions: &[&str] = if resource.writable {
        &["read", "write"]
    } else {
        &["read"]
    };
    let flags = DOCUMENT_FLAG_REUSE_EXISTING
        | DOCUMENT_FLAG_PERSISTENT
        | if resource.directory() {
            DOCUMENT_FLAG_DIRECTORY
        } else {
            0
        };
    let (id, mount) = add_full_descriptor(
        endpoint,
        resource.host_descriptor.try_clone()?.into(),
        flags,
        application_id,
        permissions,
    )?;
    if !valid_document_id(&id) {
        bail!("The document service did not export the selected object.");
    }
    let mut prepared = PreparedSelection {
        uris: Vec::new(),
        rollback: Some(Rollback {
            endpoint: endpoint.clone(),
            actions: Vec::new(),
        }),
        // The OpenURI worker retains this OpenResource through handoff.
        _opened: Vec::new(),
    };
    let missing = permissions
        .iter()
        .filter(|permission| prior != id || !prior_permissions.contains(**permission))
        .map(|s| (*s).to_owned())
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        prepared
            .rollback
            .as_mut()
            .unwrap()
            .actions
            .push(Undo::Revoke {
                document_id: id.clone(),
                application_id: application_id.to_owned(),
                permissions: missing,
            });
    }
    let mount = mount.unwrap_or(documents_mountpoint(endpoint)?);
    let basename = resource
        .path
        .file_name()
        .context("The file has no exportable name.")?;
    prepared.uris.push(file_uri(&mount.join(id).join(basename)));
    resource.revalidate()?;
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incoming_descriptor_keeps_exact_object_and_rejects_replacement_and_deletion() {
        use std::io::Read;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("name with spaces (deleted)");
        seeddesk_atomic_file::write(&path, b"first").unwrap();
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let resource = resolve(None, std::process::id(), file.into(), true).unwrap();
        assert_eq!(resource.path, path);
        assert!(!resource.directory());
        fs::rename(&path, directory.path().join("moved")).unwrap();
        seeddesk_atomic_file::write(&path, b"second").unwrap();
        assert!(resource.revalidate().is_err());
        let export = grant(
            &DocumentEndpoint::new(Path::new("/not-used"), 1000),
            &resource,
            "org.example.Viewer",
        );
        assert!(export
            .err()
            .unwrap()
            .to_string()
            .contains("changed before it could be opened"));
        let mut pinned = Vec::new();
        resource
            .host_descriptor
            .try_clone()
            .unwrap()
            .read_to_end(&mut pinned)
            .unwrap();
        assert_eq!(
            pinned, b"first",
            "document export keeps the proven object pinned"
        );
        let deleted = fs::File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(resolve(None, std::process::id(), deleted.into(), false).is_err());
    }
    #[test]
    fn readonly_descriptor_cannot_be_upgraded_to_write_access() {
        use std::os::unix::fs::OpenOptionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        seeddesk_atomic_file::write(&path, b"data").unwrap();
        assert!(resolve(
            None,
            std::process::id(),
            fs::File::open(&path).unwrap().into(),
            true
        )
        .is_err());
        assert!(resolve(
            None,
            std::process::id(),
            fs::File::open(&path).unwrap().into(),
            false
        )
        .is_ok());
        assert!(resolve(
            None,
            std::process::id(),
            fs::File::open(directory.path()).unwrap().into(),
            false
        )
        .unwrap()
        .directory());
        for writable in [false, true] {
            let write_only = fs::OpenOptions::new().write(true).open(&path).unwrap();
            assert!(resolve(None, std::process::id(), write_only.into(), writable).is_err());
            let name_only = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH)
                .open(&path)
                .unwrap();
            assert_eq!(
                resolve(None, std::process::id(), name_only.into(), writable).is_ok(),
                !writable,
                "O_PATH proves a named object but never grants write access"
            );
        }
    }
    #[test]
    fn document_access_requires_read_and_never_upgrades_a_source_write_only_grant() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        seeddesk_atomic_file::write(&path, b"data").unwrap();
        let descriptor = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut resource = resolve(None, std::process::id(), descriptor.into(), true).unwrap();
        let (pid, start_ticks) = resource.caller.process();
        resource.caller = CallerAccess::Flatpak {
            pid,
            start_ticks,
            application_id: "org.example.Caller".into(),
        };
        resource.source_document = Some(SourceDocument {
            endpoint: DocumentEndpoint::new(Path::new("/not-used"), 1000),
            document_id: "abcd".into(),
            application_id: "org.example.Caller".into(),
            writable: false,
        });
        let read = BTreeSet::from(["read".to_owned()]);
        let write = BTreeSet::from(["write".to_owned()]);
        let both = BTreeSet::from(["read".to_owned(), "write".to_owned()]);
        for (granted, writable, allowed) in [
            (None, false, false),
            (Some(&read), false, true),
            (Some(&read), true, false),
            (Some(&write), false, false),
            (Some(&write), true, false),
            (Some(&both), true, true),
        ] {
            resource.writable = writable;
            resource.source_document.as_mut().unwrap().writable = writable;
            let queried = std::cell::Cell::new(false);
            let result = resource.revalidate_with(|_, id| {
                assert_eq!(id, "abcd");
                queried.set(true);
                let permissions = granted
                    .map(|set| BTreeMap::from([("org.example.Caller".into(), set.clone())]))
                    .unwrap_or_default();
                Ok((path.as_os_str().as_bytes().to_vec(), permissions))
            });
            assert!(
                queried.get(),
                "the real transfer revalidation reads current source authority"
            );
            assert_eq!(result.is_ok(), allowed, "{granted:?}, writable={writable}");
        }
    }
    #[test]
    fn a_link_in_a_shared_folder_is_followed_only_while_it_stays_inside() {
        use std::os::unix::fs::symlink;
        let directory =
            tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let shared = directory.path().join("shared");
        let outside = directory.path().join("outside");
        fs::create_dir_all(shared.join("inner")).unwrap();
        fs::create_dir(&outside).unwrap();
        seeddesk_atomic_file::write(shared.join("inner/file"), b"inside").unwrap();
        seeddesk_atomic_file::write(outside.join("file"), b"outside").unwrap();
        symlink("inner", shared.join("staying")).unwrap();
        symlink(&outside, shared.join("leaving")).unwrap();
        symlink("../outside", shared.join("climbing")).unwrap();
        let location = |suffix: &str| DocumentLocation {
            host: shared.clone(),
            suffix: PathBuf::from(suffix),
        };
        let inside = fs::metadata(shared.join("inner/file")).unwrap();
        let opened =
            fs::File::from(open_document_object(&location("staying/file"), false).unwrap());
        assert_eq!(
            (
                opened.metadata().unwrap().dev(),
                opened.metadata().unwrap().ino()
            ),
            (inside.dev(), inside.ino())
        );
        assert!(open_document_object(&location("staying"), true).is_ok());
        for leaving in ["leaving/file", "climbing/file", "leaving"] {
            assert!(
                open_document_object(&location(leaving), leaving.ends_with("leaving")).is_err(),
                "{leaving}"
            );
        }
        assert!(open_document_object(&location(""), true).is_ok());
        let linked_document = DocumentLocation {
            host: directory.path().join("linked-shared"),
            suffix: PathBuf::from("inner/file"),
        };
        symlink(&shared, &linked_document.host).unwrap();
        assert!(open_document_object(&linked_document, false).is_err());
    }
    #[test]
    fn sockets_are_not_named_file_capabilities() {
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(resolve(None, std::process::id(), socket.into(), false).is_err());
    }
}
