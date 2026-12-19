//! Controlled protocol peer: no installed mail program or live desktop socket.
use super::super::{
    custody::{Binding, Receipt},
    Fields,
};
use super::*;
use std::{
    cell::{Cell, RefCell},
    fs::{self, File},
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Acknowledge,
    LostPublish,
    UnknownReceipt,
    Refuse,
    Cancel,
    CloseAfterPublish,
    LostBegin,
}
struct ControlledPeer {
    mode: Mode,
    root: tempfile::TempDir,
    fence: Fence,
    operations: RefCell<Vec<Operation>>,
    paths: RefCell<Vec<std::path::PathBuf>>,
    saves: Cell<usize>,
    publishes: Cell<usize>,
    persist: bool,
}
impl ControlledPeer {
    fn new(mode: Mode, persist: bool) -> Self {
        Self {
            mode,
            root: tempfile::tempdir().unwrap(),
            fence: Fence::default(),
            operations: RefCell::new(Vec::new()),
            paths: RefCell::new(Vec::new()),
            saves: Cell::new(0),
            publishes: Cell::new(0),
            persist,
        }
    }
    fn owner(&self) -> Owner {
        let own = seeddesk_core::process_facts::reference(
            std::path::Path::new("/proc/self"),
            std::process::id(),
        )
        .unwrap()
        .unwrap();
        Owner::fixture(
            ":1.9",
            DelegatedProcessIdentity {
                pid: own.pid,
                start_ticks: own.start_ticks,
            },
        )
    }
    fn binding(&self) -> Binding {
        Binding {
            operation: [7; 16],
            context: [8; 32],
        }
    }
}
impl Peer for ControlledPeer {
    fn registered(&self) -> bool {
        true
    }
    fn association(&self) -> Option<String> {
        Some("Org.ControlledComposer.desktop".into())
    }
    fn temporary(&self) -> Result<SessionTemporary, Notice> {
        Ok(SessionTemporary::for_fixture(self.root.path()).unwrap())
    }
    fn save(&self, _: &Handler) -> bool {
        self.saves.set(self.saves.get() + 1);
        true
    }
    fn open_link(
        &self,
        _: Vec<u8>,
        _: Option<String>,
        _: &AtomicBool,
    ) -> Result<open_uri::Outcome, String> {
        panic!("a draft with attachments never becomes a plain link")
    }
    fn request(
        &self,
        operation: Operation,
        _timeout: Duration,
        _cancel: Option<&AtomicBool>,
        delegated: bool,
    ) -> Result<Vec<u8>, Notice> {
        self.operations.borrow_mut().push(operation.clone());
        let reply = match operation {
            Operation::Begin {
                fields,
                attachments,
                parent,
                activation_token,
                association_hint,
            } => {
                assert!(fields == fields_fixture());
                assert_eq!(attachments, 2);
                assert_eq!(parent, "wayland:opaque-parent");
                assert_eq!(activation_token.as_deref(), Some("opaque-bearer-token"));
                assert_eq!(
                    association_hint.as_deref(),
                    Some("Org.ControlledComposer.desktop")
                );
                if self.mode == Mode::LostBegin {
                    return Err(Notice::Unavailable);
                }
                Reply::Begun {
                    id: [7; 16],
                    principal: None,
                }
            }
            Operation::Choose { id } => {
                assert_eq!(id, [7; 16]);
                return Ok(wire::encode(&PortalReply::Selected {
                    handler: Handler {
                        kind: seeddesk_core::resource_choice::ProgramKind::Entry,
                        program: "Org.ControlledComposer".into(),
                        name: "Controlled Composer".into(),
                        detail: String::new(),
                        claims: true,
                        default: false,
                        sandbox: None,
                    },
                    persist: self.persist,
                })
                .unwrap());
            }
            Operation::Prepare { id, staged } => {
                assert_eq!(id, [7; 16]);
                let manifest = staged.expect("attachments must not disappear");
                assert_eq!(manifest.bytes().unwrap(), 24);
                let paths = manifest.paths();
                assert_eq!(paths.len(), 2);
                assert_eq!(paths[0].file_name().unwrap().as_bytes(), b"raw-\xff");
                for path in &paths {
                    assert_eq!(fs::read(path).unwrap(), b"opaque bytes");
                }
                *self.paths.borrow_mut() = paths;
                Reply::Prepared {
                    binding: self.binding(),
                }
            }
            Operation::Publish { id, custody } => {
                assert_eq!(id, [7; 16]);
                self.publishes.set(self.publishes.get() + 1);
                let receipt: Receipt = custody.expect("attachment custody missing");
                assert_eq!(receipt.binding(), self.binding());
                let paths = self.temporary().unwrap().verify(&receipt).unwrap();
                assert!(paths == *self.paths.borrow());
                if self.mode == Mode::LostPublish {
                    return Err(Notice::Unavailable);
                }
                if self.mode == Mode::Refuse {
                    return Ok(wire::encode(&Reply::Unavailable {
                        notice: Notice::HandoffFailed,
                    })
                    .unwrap());
                }
                if self.mode == Mode::Cancel {
                    return Ok(wire::encode(&Reply::Unavailable {
                        notice: Notice::Cancelled,
                    })
                    .unwrap());
                }
                if self.mode == Mode::CloseAfterPublish {
                    self.fence.close();
                }
                Reply::Dispatched
            }
            Operation::Receipt { id } => {
                assert_eq!(id, [7; 16]);
                Reply::Status {
                    cancelled: false,
                    outcome: None,
                }
            }
            Operation::WaitReceipt { id } => {
                assert_eq!(id, [7; 16]);
                if matches!(self.mode, Mode::UnknownReceipt | Mode::CloseAfterPublish) {
                    return Err(Notice::Unavailable);
                }
                Reply::Status {
                    cancelled: false,
                    outcome: Some(wire::Outcome::Acknowledged),
                }
            }
            Operation::SaveDefault { id } => {
                assert_eq!(id, [7; 16]);
                Reply::SaveAllowed
            }
            Operation::Complete { id, saved, .. } => {
                assert_eq!(id, [7; 16]);
                assert_eq!(saved, self.saves.get() != 0);
                Reply::Completed
            }
            Operation::Finished { id } => {
                assert_eq!(id, [7; 16]);
                assert!(!delegated);
                Reply::Completed
            }
            Operation::Abandon => {
                assert!(!delegated);
                Reply::Completed
            }
            Operation::Cancel { .. } => {
                panic!("no extra publication or cancellation protocol is needed")
            }
        };
        Ok(wire::encode(&reply).unwrap())
    }
}
fn fields_fixture() -> Fields {
    Fields {
        address: Some("legacy@example.test".into()),
        addresses: vec!["first@example.test".into(), "second@example.test".into()],
        cc: vec!["copy@example.test".into()],
        bcc: vec!["private@example.test".into()],
        subject: Some("Opaque {subject} & %".into()),
        body: Some("Body Grüße\r\n$(literal) & ? # %".into()),
    }
}
fn input_fixture() -> (tempfile::TempDir, Input) {
    use std::os::unix::ffi::OsStringExt;
    let source = tempfile::tempdir().unwrap();
    let path = source
        .path()
        .join(std::ffi::OsString::from_vec(b"raw-\xff".to_vec()));
    seeddesk_atomic_file::write(&path, b"opaque bytes").unwrap();
    let first = File::open(&path).unwrap();
    let second = File::open(&path).unwrap();
    (
        source,
        Input {
            handle_token: "opaque".into(),
            parent: "wayland:opaque-parent".into(),
            fields: fields_fixture(),
            activation_token: Some("opaque-bearer-token".into()),
            attachments: vec![first.into(), second.into()],
        },
    )
}
#[test]
fn native_composition_peer_observes_exact_fields_bytes_and_session_custody_after_ack_or_uncertainty(
) {
    for mode in [
        Mode::Acknowledge,
        Mode::LostPublish,
        Mode::UnknownReceipt,
        Mode::CloseAfterPublish,
    ] {
        let peer = ControlledPeer::new(mode, true);
        let (_source, input) = input_fixture();
        let notice = run(&peer, None, input, &peer.owner(), &peer.fence);
        assert!(notice == Notice::HandoffRequested || notice == Notice::HandoffUnconfirmed);
        assert_eq!(peer.publishes.get(), 1);
        assert_eq!(peer.saves.get(), usize::from(mode == Mode::Acknowledge));
        assert!(peer
            .operations
            .borrow()
            .iter()
            .any(|op| matches!(op, Operation::Finished { .. })));
        for path in peer.paths.borrow().iter() {
            assert_eq!(fs::read(path).unwrap(), b"opaque bytes");
        }
        if mode == Mode::CloseAfterPublish {
            assert_eq!(peer.fence.take_response(), None);
        } else {
            assert_eq!(
                peer.fence.take_response(),
                Some(if mode == Mode::UnknownReceipt { 2 } else { 0 })
            );
        }
    }
}
#[test]
fn native_composition_definite_refusal_retires_only_its_copies_and_lost_begin_is_abandoned() {
    for mode in [Mode::Refuse, Mode::Cancel, Mode::LostBegin] {
        let peer = ControlledPeer::new(mode, true);
        let (source, input) = input_fixture();
        let notice = run(&peer, None, input, &peer.owner(), &peer.fence);
        assert!(matches!(
            notice,
            Notice::HandoffFailed | Notice::Cancelled | Notice::Unavailable
        ));
        assert_eq!(peer.saves.get(), 0);
        assert!(fs::read_dir(peer.root.path()).unwrap().next().is_none());
        assert_eq!(fs::read_dir(source.path()).unwrap().count(), 1);
        if mode == Mode::LostBegin {
            assert_eq!(peer.publishes.get(), 0);
            assert!(matches!(
                peer.operations.borrow().last(),
                Some(Operation::Abandon)
            ));
        } else {
            assert_eq!(peer.publishes.get(), 1);
            assert_eq!(
                peer.fence.take_response(),
                Some(if mode == Mode::Cancel { 1 } else { 2 })
            );
        }
    }
}

struct LinkPeer {
    outcome: fn() -> Result<open_uri::Outcome, String>,
    fence: Fence,
    links: RefCell<Vec<(Vec<u8>, Option<String>)>>,
    operations: RefCell<Vec<Operation>>,
}
impl LinkPeer {
    fn new(outcome: fn() -> Result<open_uri::Outcome, String>) -> Self {
        Self {
            outcome,
            fence: Fence::default(),
            links: RefCell::new(Vec::new()),
            operations: RefCell::new(Vec::new()),
        }
    }
}
impl Peer for LinkPeer {
    fn registered(&self) -> bool {
        true
    }
    fn association(&self) -> Option<String> {
        None
    }
    fn temporary(&self) -> Result<SessionTemporary, Notice> {
        panic!("an attachment-free draft stages no files")
    }
    fn save(&self, _: &Handler) -> bool {
        panic!("the link opener keeps the person's Always itself")
    }
    fn open_link(
        &self,
        uri: Vec<u8>,
        activation_token: Option<String>,
        cancel: &AtomicBool,
    ) -> Result<open_uri::Outcome, String> {
        assert!(std::ptr::eq(cancel, self.fence.cancellation()));
        self.links.borrow_mut().push((uri, activation_token));
        (self.outcome)()
    }
    fn request(
        &self,
        operation: Operation,
        _timeout: Duration,
        _cancel: Option<&AtomicBool>,
        _delegated: bool,
    ) -> Result<Vec<u8>, Notice> {
        self.operations.borrow_mut().push(operation.clone());
        let reply = match operation {
            Operation::Begin { attachments, .. } => {
                assert_eq!(attachments, 0);
                Reply::Unavailable {
                    notice: Notice::NoCapableHandler,
                }
            }
            Operation::Abandon => Reply::Completed,
            _ => panic!("no composition was begun"),
        };
        Ok(wire::encode(&reply).unwrap())
    }
}
fn attachment_free(body: String) -> Input {
    Input {
        handle_token: "opaque".into(),
        parent: "wayland:opaque-parent".into(),
        fields: Fields {
            body: Some(body),
            ..fields_fixture()
        },
        activation_token: Some("opaque-bearer-token".into()),
        attachments: Vec::new(),
    }
}
#[test]
fn attachment_free_draft_opens_as_one_mailto_link_with_the_default_program_and_answers_by_outcome()
{
    let owner = ControlledPeer::new(Mode::Acknowledge, false).owner();
    let opened = || Ok(open_uri::Outcome::Opened);
    let cancelled = || Ok(open_uri::Outcome::Cancelled);
    let unconfirmed = || Ok(open_uri::Outcome::Unconfirmed);
    let refused = || Err("No installed program says it can open this.".to_owned());
    let cases: [(fn() -> _, Notice, u32); 4] = [
        (opened, Notice::HandoffRequested, 0),
        (cancelled, Notice::Cancelled, 1),
        (unconfirmed, Notice::HandoffUnconfirmed, 2),
        (refused, Notice::HandoffFailed, 2),
    ];
    for (outcome, notice, code) in cases {
        let peer = LinkPeer::new(outcome);
        let input = attachment_free("Body Grüße\r\n$(literal) & ? # %".into());
        let expected = input.fields.mailto(&[]).unwrap();
        assert_eq!(run(&peer, None, input, &owner, &peer.fence), notice);
        assert!(peer.operations.borrow().is_empty());
        assert_eq!(
            *peer.links.borrow(),
            vec![(
                expected.into_bytes(),
                Some("opaque-bearer-token".to_owned())
            )]
        );
        assert_eq!(peer.fence.take_response(), Some(code));
    }
}
#[test]
fn attachment_free_draft_too_long_for_a_link_keeps_the_declared_path() {
    let owner = ControlledPeer::new(Mode::Acknowledge, false).owner();
    let peer = LinkPeer::new(|| panic!("a draft too long for a link is not opened as one"));
    let input = attachment_free("x".repeat(seeddesk_core::resource_choice::MAX_URI));
    assert_eq!(
        run(&peer, None, input, &owner, &peer.fence),
        Notice::NoCapableHandler
    );
    assert!(peer.links.borrow().is_empty());
    assert!(matches!(
        peer.operations.borrow().as_slice(),
        [Operation::Begin { .. }, Operation::Abandon]
    ));
}
