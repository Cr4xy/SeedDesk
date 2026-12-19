//! Translate one explicit file-transfer delivery between two private helper
//! domains. No file contents are copied and no writable authority is inferred.
//! The destination helper grants access when the real recipient retrieves it.
use super::*;
use crate::dbus::{MessageKind, PrivateMessage, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use crate::dbus_endpoint::dictionary;
use seeddesk_core::protected_places::{ProtectedPlaces, Standing};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

pub const MIME_TYPE: &str = "application/vnd.portal.filetransfer";
const INTERFACE: &str = "org.freedesktop.portal.FileTransfer";
const FDS_PER_MESSAGE: usize = 16; // the existing D-Bus transport's FD limit
const MAX_KEY_BYTES: usize = 4096;

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_BYTES && !key.chars().any(char::is_control)
}
fn transfer_call(
    connection: &mut DocumentsConnection,
    member: &str,
    body: Vec<Value>,
) -> Result<PrivateMessage> {
    private_call(
        connection,
        Message::call(DOCUMENTS_NAME, DOCUMENTS_PATH, INTERFACE, member).with_body(body),
    )
}
fn private_call(connection: &mut DocumentsConnection, message: Message) -> Result<PrivateMessage> {
    let mut message = PrivateMessage::new(message);
    message.destination = Some(connection.destination.clone());
    connection.revalidate()?;
    let serial = connection.connection.send_private(message)?;
    let reply = connection.connection.await_private_reply(serial)?;
    connection.revalidate()?;
    Ok(reply)
}

#[derive(Clone, Copy)]
struct Helper {
    pid: u32,
    start: u64,
}
impl Helper {
    fn identify(connection: &mut DocumentsConnection) -> Result<Self> {
        let pid = crate::dbus_endpoint::query_sender_pid(
            &mut connection.connection,
            &connection.destination,
        )
        .context("the transfer helper has no process identity")?;
        let start = process_start_ticks(&fs::read_to_string(format!("/proc/{pid}/stat"))?)?;
        Ok(Self { pid, start })
    }
    fn validate(self, target: &SelectedOpen) -> Result<()> {
        if fs::read_to_string(format!("/proc/{}/stat", self.pid))
            .ok()
            .and_then(|stat| process_start_ticks(&stat).ok())
            != Some(self.start)
        {
            bail!("the transfer helper ended before delivery");
        }
        let viewed =
            PathBuf::from(format!("/proc/{}/root", self.pid)).join(target.path.strip_prefix("/")?);
        if !target.matches_path(&viewed)? {
            bail!("the transfer file is not the same object in the receiving namespace");
        }
        Ok(())
    }
}

/// Kept provisionally by the byte-delivery worker. Dropping on any failure or
/// cancellation ends the exact token-creator connection and releases all pins.
pub struct PreparedTransfer {
    lease: TransferLease,
}
impl PreparedTransfer {
    pub fn key(&self) -> &str {
        &self.lease.key
    }
    pub fn into_lease(self) -> TransferLease {
        self.lease
    }
}

/// Keep this only while this delivery is live. Its creator's unique bus name
/// owns the token; socket shutdown retires it even across a concurrent fork.
pub struct TransferLease {
    connection: DocumentsConnection,
    source: Option<DocumentsConnection>,
    key: String,
    pins: Vec<SelectedOpen>,
    closed: bool,
}
impl TransferLease {
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn destination_owner(&self) -> &str {
        &self.connection.destination
    }
    pub fn creator(&self) -> &str {
        self.connection.connection.unique_name()
    }
    pub fn wait_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        // SAFETY: the connection owns this socket for the returned borrow.
        unsafe { std::os::fd::BorrowedFd::borrow_raw(self.connection.connection.fd()) }
    }
    pub fn wait_fds(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
        let mut descriptors = vec![self.wait_fd()];
        if let Some(source) = &self.source {
            // SAFETY: the retained connection owns its socket for this borrow.
            descriptors
                .push(unsafe { std::os::fd::BorrowedFd::borrow_raw(source.connection.fd()) });
        }
        descriptors
    }
    pub fn is_closed(&mut self) -> Result<bool> {
        if self.closed {
            return Ok(true);
        }
        self.connection.revalidate()?;
        if let Some(source) = &mut self.source {
            source.revalidate()?;
            for message in source.connection.receive_private()? {
                self.closed |= helper_disappeared(&message, &source.destination);
            }
            self.closed |= source.connection.is_closed();
        }
        for message in self.connection.connection.receive_private()? {
            if closed_signal(
                &message,
                self.destination_owner(),
                self.key(),
                self.creator(),
            ) || helper_disappeared(&message, &self.connection.destination)
            {
                self.closed = true;
            }
        }
        self.closed |= self.connection.connection.is_closed();
        if self.closed {
            self.pins.clear();
            seeddesk_core::socket_end::end_socket(&self.connection.connection);
        }
        Ok(self.closed)
    }
    pub fn stop(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        let result = transfer_call(
            &mut self.connection,
            "StopTransfer",
            vec![Value::Str(self.key.clone())],
        );
        self.closed = true;
        self.pins.clear();
        seeddesk_core::socket_end::end_socket(&self.connection.connection);
        result.map(|_| ())
    }
}

impl Drop for TransferLease {
    fn drop(&mut self) {
        seeddesk_core::authentication::wipe(&mut self.key);
        seeddesk_core::socket_end::end_socket(&self.connection.connection);
    }
}

fn closed_signal(message: &Message, owner: &str, key: &str, recipient: &str) -> bool {
    message.kind == MessageKind::Signal
        && message.sender.as_deref() == Some(owner)
        && message.path.as_deref() == Some(DOCUMENTS_PATH)
        && message.destination.as_deref() == Some(recipient)
        && message.is(INTERFACE, "TransferClosed")
        && matches!(message.body.as_slice(), [Value::Str(received)] if received == key)
}

fn helper_disappeared(message: &Message, owner: &str) -> bool {
    message.kind == MessageKind::Signal
        && message.sender.as_deref() == Some(BUS_SERVICE)
        && message.path.as_deref() == Some(BUS_PATH)
        && message.is(BUS_INTERFACE, "NameOwnerChanged")
        && matches!(message.body.as_slice(), [Value::Str(name), Value::Str(old), Value::Str(new)] if name == owner && old == owner && new.is_empty())
}

fn watch_helper(connection: &mut DocumentsConnection) -> Result<()> {
    let rule = format!(
        "type='signal',sender='{BUS_SERVICE}',interface='{BUS_INTERFACE}',member='NameOwnerChanged',arg0='{}'",
        connection.destination
    );
    let serial = connection.connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
            .with_body(vec![Value::Str(rule)]),
    )?;
    connection.connection.await_reply(serial)?;
    Ok(())
}

fn paths(reply: &Message) -> Result<Vec<PathBuf>> {
    let [Value::Array { element, items }] = reply.body.as_slice() else {
        bail!("the source helper returned an invalid file list");
    };
    if element != "s" || items.is_empty() {
        bail!("the source helper returned no transferable files");
    }
    items
        .iter()
        .map(|item| {
            path_from_bytes(
                item.as_str()
                    .context("a transfer file name is not text")?
                    .as_bytes(),
            )
        })
        .collect()
}

/// Source files pinned and checked for SeedDesk's own places, before the
/// destination helper is contacted or given any descriptor.
pub struct PinnedTransfer {
    source: Option<DocumentsConnection>,
    source_helper: Helper,
    pins: Vec<SelectedOpen>,
    protected: Vec<(PathBuf, Standing)>,
}

impl PinnedTransfer {
    /// Every transferred path that is, lies in, or holds one of SeedDesk's own
    /// places, in the order the source named it.
    pub fn protected_places(&self) -> &[(PathBuf, Standing)] {
        &self.protected
    }

    pub fn source_wait_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        let source = self.source.as_ref().expect("pinned transfer holds source");
        // SAFETY: the retained source connection owns its socket for this borrow.
        unsafe { std::os::fd::BorrowedFd::borrow_raw(source.connection.fd()) }
    }

    pub fn source_is_closed(&mut self) -> Result<bool> {
        let Some(source) = self.source.as_mut() else {
            return Ok(true);
        };
        source.revalidate()?;
        let mut closed = false;
        for message in source.connection.receive_private()? {
            closed |= helper_disappeared(&message, &source.destination);
        }
        Ok(closed || source.connection.is_closed())
    }

    /// Hands the already-pinned source files over to `destination`, starting a
    /// read-only transfer there and adding their descriptors.
    pub fn deliver_to(
        mut self,
        destination: &DocumentEndpoint,
        cancelled: &AtomicBool,
    ) -> Result<PreparedTransfer> {
        if destination.binding.is_none() {
            bail!("the file transfer has no registered endpoint authority");
        }
        let check = || -> Result<()> {
            if cancelled.load(Ordering::Acquire) {
                bail!("the file transfer was cancelled");
            }
            Ok(())
        };
        check()?;
        let source = self
            .source
            .take()
            .context("the file transfer source already ended")?;
        let source_helper = self.source_helper;
        let pins = std::mem::take(&mut self.pins);
        let mut destination = destination.connect()?;
        let destination_helper = Helper::identify(&mut destination)?;
        watch_helper(&mut destination)?;
        for pin in &pins {
            source_helper.validate(pin)?;
            destination_helper.validate(pin)?;
        }
        check()?;
        let reply = transfer_call(
            &mut destination,
            "StartTransfer",
            vec![dictionary(vec![
                ("writable", Value::Bool(false)),
                ("autostop", Value::Bool(true)),
            ])],
        )?;
        let [Value::Str(key)] = reply.body.as_slice() else {
            bail!("the destination helper returned no transfer key");
        };
        if !valid_key(key) {
            bail!("the destination helper returned an invalid transfer key");
        }
        let mut lease = TransferLease {
            connection: destination,
            source: Some(source),
            key: key.clone(),
            pins,
            closed: false,
        };
        let prepared = (|| -> Result<()> {
            for targets in lease.pins.chunks(FDS_PER_MESSAGE) {
                check()?;
                for target in targets {
                    source_helper.validate(target)?;
                    destination_helper.validate(target)?;
                }
                private_call(
                    &mut lease.connection,
                    add_files_message(&lease.key, targets)?,
                )?;
            }
            check()
        })();
        if let Err(error) = prepared {
            let _ = lease.stop();
            return Err(error);
        }
        Ok(PreparedTransfer { lease })
    }
}

impl Drop for PinnedTransfer {
    fn drop(&mut self) {
        if let Some(source) = &self.source {
            seeddesk_core::socket_end::end_socket(&source.connection);
        }
    }
}

/// Pins one file the source helper named, opened read-only with no link
/// anywhere in its name, and determines how it stands with respect to
/// SeedDesk's own places. The document portal names each file it holds by the
/// name the kernel gives its descriptor, which contains no link, so a name
/// with one is not a file of this transfer and ends it.
fn pin_transfer_file(path: &Path, places: &ProtectedPlaces) -> Result<(SelectedOpen, Standing)> {
    let descriptor = seeddesk_core::link_free::open_link_free(
        path,
        seeddesk_core::link_free::ObjectKind::Either,
        false,
    )
    .context("open a transfer file without following a link")?;
    let pin = SelectedOpen::from_descriptor(descriptor, path, false)?;
    let mut passed = BTreeSet::new();
    let walk = seeddesk_core::link_free::walk_links_recording(path, |_, _| false, &mut passed)
        .context("walk a transfer file without following a link")?;
    if walk.unplaced.is_some() || (walk.device, walk.inode) != pin.identity_pair() {
        bail!("the transfer file changed while checking it");
    }
    let (standing, error) = places.standing(&walk);
    if let Some(error) = error {
        eprintln!(
            "portal-documents: could not read one location record while checking {}: {error:#}",
            walk.walked.display()
        );
    }
    Ok((pin, standing))
}

fn add_files_message(key: &str, targets: &[SelectedOpen]) -> Result<Message> {
    let mut message = Message::call(DOCUMENTS_NAME, DOCUMENTS_PATH, INTERFACE, "AddFiles");
    let handles = targets
        .iter()
        .map(|target| message.attach_unix_fd(target.descriptor()?))
        .collect::<Result<Vec<_>>>()?;
    message.body = vec![
        Value::Str(key.to_owned()),
        Value::Array {
            element: "h".into(),
            items: handles,
        },
        dictionary(vec![]),
    ];
    Ok(message)
}

/// Retrieves and pins the source files and checks their standing against
/// `places`, without contacting `destination` or handing it any descriptor.
pub fn pin_source(
    source: &DocumentEndpoint,
    destination: &DocumentEndpoint,
    key: &str,
    cancelled: &AtomicBool,
    places: &ProtectedPlaces,
) -> Result<PinnedTransfer> {
    if source.binding.is_none() || destination.binding.is_none() {
        bail!("the file transfer has no registered endpoint authority");
    }
    if !valid_key(key) {
        bail!("the source file transfer key is invalid");
    }
    let check = || -> Result<()> {
        if cancelled.load(Ordering::Acquire) {
            bail!("the file transfer was cancelled");
        }
        Ok(())
    };
    check()?;
    let mut source = source.connect()?;
    let source_helper = Helper::identify(&mut source)?;
    watch_helper(&mut source)?;
    let reply = transfer_call(
        &mut source,
        "RetrieveFiles",
        vec![Value::Str(key.to_owned()), dictionary(vec![])],
    )?;
    check()?;
    let paths = paths(&reply)?;
    let mut pins = Vec::with_capacity(paths.len());
    let mut protected = Vec::new();
    let mut seen_protected = BTreeSet::new();
    for path in paths {
        check()?;
        let (pin, standing) = pin_transfer_file(&path, places)?;
        source_helper.validate(&pin)?;
        if !standing.is_free() && seen_protected.insert(pin.path.clone()) {
            protected.push((pin.path.clone(), standing));
        }
        pins.push(pin);
    }
    Ok(PinnedTransfer {
        source: Some(source),
        source_helper,
        pins,
        protected,
    })
}

pub fn prepare(
    source: &DocumentEndpoint,
    destination: &DocumentEndpoint,
    key: &str,
    cancelled: &AtomicBool,
    places: &ProtectedPlaces,
) -> Result<PreparedTransfer> {
    pin_source(source, destination, key, cancelled, places)?.deliver_to(destination, cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        os::{fd::AsRawFd, unix::net::UnixStream},
    };
    #[test]
    fn transfer_preparation_refuses_unregistered_endpoints_before_connecting() {
        let source = DocumentEndpoint::new(Path::new("/fixture/never-connect-source"), 1000);
        let destination =
            DocumentEndpoint::new(Path::new("/fixture/never-connect-recipient"), 1000);
        let error = prepare(
            &source,
            &destination,
            "key",
            &AtomicBool::new(false),
            &ProtectedPlaces::default(),
        )
        .err()
        .unwrap();
        assert_eq!(
            error.to_string(),
            "the file transfer has no registered endpoint authority"
        );
    }
    #[test]
    fn transfer_closure_requires_exact_helper_resource_and_key() {
        let mut signal = Message::signal(DOCUMENTS_PATH, INTERFACE, "TransferClosed")
            .with_body(vec![Value::Str("key".into())]);
        signal.sender = Some(":1.7".into());
        signal.destination = Some(":1.20".into());
        assert!(closed_signal(&signal, ":1.7", "key", ":1.20"));
        assert!(!closed_signal(&signal, ":1.8", "key", ":1.20"));
        assert!(!closed_signal(&signal, ":1.7", "other", ":1.20"));
        assert!(!closed_signal(&signal, ":1.7", "key", ":1.21"));
        signal.path = Some("/other".into());
        assert!(!closed_signal(&signal, ":1.7", "key", ":1.20"));
        let mut vanished =
            Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
                Value::Str(":1.7".into()),
                Value::Str(":1.7".into()),
                Value::Str(String::new()),
            ]);
        vanished.sender = Some(BUS_SERVICE.into());
        assert!(helper_disappeared(&vanished, ":1.7"));
        assert!(!helper_disappeared(&vanished, ":1.8"));
        vanished.sender = Some(":1.9".into());
        assert!(!helper_disappeared(&vanished, ":1.7"));
    }
    #[test]
    fn transfer_lease_ends_the_socket_even_when_another_descriptor_is_retained() {
        let (client, mut peer) = UnixStream::pair().unwrap();
        let retained = client.try_clone().unwrap();
        let lease = TransferLease {
            connection: DocumentsConnection {
                connection: Connection::from_peer(client).unwrap(),
                destination: ":1.7".into(),
                bus: None,
            },
            source: None,
            key: "key".into(),
            pins: Vec::new(),
            closed: false,
        };
        drop(lease);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        assert!(retained.as_raw_fd() >= 0);
    }
    #[test]
    fn transfer_file_batches_keep_order_and_read_only_descriptor_authority() {
        let directory = tempfile::tempdir().unwrap();
        let mut targets = Vec::new();
        for index in 0..33 {
            let path = directory.path().join(format!("file-{index}"));
            seeddesk_atomic_file::write(&path, [index as u8]).unwrap();
            targets.push(SelectedOpen::resolve(&path, false, false).unwrap());
        }
        let mut bytes = Vec::new();
        for batch in targets.chunks(FDS_PER_MESSAGE) {
            let message = add_files_message("key", batch).unwrap();
            assert!(message.unix_fd_count() <= FDS_PER_MESSAGE);
            for index in 0..message.unix_fd_count() {
                let descriptor = message.unix_fd(index as u32).unwrap();
                // SAFETY: F_GETFL only inspects a live descriptor.
                assert_eq!(
                    unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) } & libc::O_ACCMODE,
                    libc::O_RDONLY
                );
                let mut file = fs::File::from(descriptor);
                file.read_to_end(&mut bytes).unwrap();
            }
        }
        assert_eq!(bytes, (0..33).collect::<Vec<u8>>());
    }
    #[test]
    fn a_transfer_file_named_through_a_link_ends_the_transfer() {
        use std::os::unix::fs::symlink;
        let directory =
            tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let folder = directory.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("file");
        seeddesk_atomic_file::write(&file, b"chosen").unwrap();
        let (pinned, standing) = pin_transfer_file(&file, &ProtectedPlaces::default()).unwrap();
        assert_eq!(pinned.path, file);
        assert_eq!(standing, Standing::Free);
        assert!(pin_transfer_file(&folder, &ProtectedPlaces::default()).is_ok());
        let linked_file = directory.path().join("linked-file");
        symlink(&file, &linked_file).unwrap();
        assert!(pin_transfer_file(&linked_file, &ProtectedPlaces::default()).is_err());
        let linked_folder = directory.path().join("linked-folder");
        symlink(&folder, &linked_folder).unwrap();
        assert!(
            pin_transfer_file(&linked_folder.join("file"), &ProtectedPlaces::default()).is_err()
        );
    }

    #[test]
    fn transfer_files_report_standing_for_seeddesk_places() {
        let temp = tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let store = home.join(".local/share/seeddesk");
        let store_file = store.join("state.json");
        let checkout = root.join("projects/SeedDesk");
        let checkout_file = checkout.join("src/lib.rs");
        let docs = home.join("Documents");
        let docs_file = docs.join("notes.txt");
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(checkout.join("src")).unwrap();
        fs::create_dir_all(&docs).unwrap();
        seeddesk_atomic_file::write(&store_file, b"{}").unwrap();
        seeddesk_atomic_file::write(&checkout_file, b"").unwrap();
        seeddesk_atomic_file::write(&docs_file, b"hi").unwrap();

        let (places, errors) = ProtectedPlaces::new(&home, &[], Some(&checkout));
        assert!(errors.is_empty(), "{errors:?}");

        let (_, home_standing) = pin_transfer_file(&home, &places).unwrap();
        assert!(matches!(home_standing, Standing::HoldsStore(_)));

        let (_, store_standing) = pin_transfer_file(&store_file, &places).unwrap();
        assert!(matches!(store_standing, Standing::Store(_)));

        let (_, checkout_standing) = pin_transfer_file(&checkout_file, &places).unwrap();
        assert_eq!(checkout_standing, Standing::Checkout);

        let (_, docs_standing) = pin_transfer_file(&docs, &places).unwrap();
        assert_eq!(docs_standing, Standing::Free);
        let (_, docs_file_standing) = pin_transfer_file(&docs_file, &places).unwrap();
        assert_eq!(docs_file_standing, Standing::Free);
    }
    #[test]
    fn transfer_helper_views_must_name_the_same_object_and_replacements_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let destination = directory.path().join("destination");
        seeddesk_atomic_file::write(&source, b"chosen").unwrap();
        seeddesk_atomic_file::write(&destination, b"same name, different namespace object")
            .unwrap();
        let pin = SelectedOpen::resolve(&source, false, false).unwrap();
        assert!(!pin.matches_path(&destination).unwrap());
        fs::remove_file(&destination).unwrap();
        fs::hard_link(&source, &destination).unwrap();
        assert!(pin.matches_path(&destination).unwrap());
        fs::rename(&source, directory.path().join("retired")).unwrap();
        seeddesk_atomic_file::write(&source, b"replacement").unwrap();
        assert!(pin.descriptor().is_err());
        let empty = Message::signal("/fixture", "fixture", "fixture")
            .with_body(vec![Value::strings(Vec::<String>::new())]);
        assert!(paths(&empty).is_err());
        let relative = Message::signal("/fixture", "fixture", "fixture")
            .with_body(vec![Value::strings(["relative".to_owned()])]);
        assert!(paths(&relative).is_err());
    }
}
