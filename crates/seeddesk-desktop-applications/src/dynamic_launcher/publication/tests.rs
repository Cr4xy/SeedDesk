use super::*;
use crate::dynamic_launcher::{
    authority::{Authority, Limits, OpaqueTicket, OpaqueToken, PrepareRequest, RuntimeOwner},
    store::{Durability, Phase, ReceiptIssue},
};
use std::fs;

const ID: &str = "org.example.App.shortcut.desktop";
const ENTRY: &[u8] = b"[Desktop Entry]\nType=Application\nName=Unapproved\nName[de]=Falsch\nIcon=/untrusted.png\nIcon[de]=untrusted-themed\nExec=example-app --shortcut %u\nTryExec=example-app\n";
const EXECUTABLE: &str = "/frozen/application/bin/example-app";

macro_rules! assert_err {
    ($expr:expr, $pat:pat) => {
        match $expr {
            Err($pat) => {}
            Err(other) => panic!("expected Err({}), got Err({other:?})", stringify!($pat)),
            Ok(_) => panic!("expected Err({}), got Ok", stringify!($pat)),
        }
    };
    ($expr:expr, $pat:pat, $($arg:tt)+) => {
        match $expr {
            Err($pat) => {}
            Err(other) => panic!(
                "expected Err({}), got Err({other:?}): {}",
                stringify!($pat),
                format_args!($($arg)+)
            ),
            Ok(_) => panic!(
                "expected Err({}), got Ok: {}",
                stringify!($pat),
                format_args!($($arg)+)
            ),
        }
    };
}

fn caller() -> AuthenticatedCaller {
    AuthenticatedCaller::new(
        RuntimeOwner::new(
            OwnerKey::new("principal-1".into(), "org.example.App".into()).unwrap(),
            "bus-1".into(),
            ":1.42".into(),
            None,
            None,
        )
        .unwrap(),
        SourceBinding::new("installation-1".into(), "revision-1".into(), "a".repeat(64)).unwrap(),
    )
    .unwrap()
}

struct Fixture {
    store: OwnedStore,
    receipt: IconReceipt,
    presentation: Presentation,
    caller: AuthenticatedCaller,
    root: tempfile::TempDir,
}

impl Fixture {
    #[track_caller]
    fn new() -> Self {
        // Synthetic MIT PNG produced by SeedDesk; no external sample or fixture.
        let root = tempfile::tempdir().unwrap();
        let store = OwnedStore::open(root.path()).unwrap();
        let bytes = seeddesk_core::png::encode_rgba(2, 2, &[37; 16]).unwrap();
        let receipt = store.stage_icon(&bytes).unwrap();
        let presentation = Presentation {
            name: "Approved shortcut".into(),
            icon: IconRef::new(
                receipt.id().into(),
                hex(receipt.digest()),
                receipt.encoded_length(),
                2,
                "image/png".into(),
            )
            .unwrap(),
        };
        Self {
            store,
            receipt,
            presentation,
            caller: caller(),
            root,
        }
    }

    #[track_caller]
    fn publish_default(&self, expected: Option<&Revision>) -> Result<MutationReceipt> {
        self.publish_receipt(&self.receipt, expected)
    }

    #[track_caller]
    fn publish_receipt(
        &self,
        receipt: &IconReceipt,
        expected: Option<&Revision>,
    ) -> Result<MutationReceipt> {
        publish(
            &self.store,
            PublishRequest {
                caller: &self.caller,
                approval: approval(&self.caller, &self.presentation),
                desktop_file_id: ID,
                desktop_entry: ENTRY,
                icon_receipt: receipt,
                expected_revision: expected,
            },
            bind,
        )
    }

    fn publish_with<F>(
        &self,
        approval: AuthorizedInstall,
        entry: &[u8],
        policy: F,
    ) -> Result<MutationReceipt>
    where
        F: FnMut(
            &ValidatedEntry,
            &AuthorizedInstall,
        ) -> std::result::Result<ValidatedEntry, PolicyRefusal>,
    {
        publish(
            &self.store,
            PublishRequest {
                caller: &self.caller,
                approval,
                desktop_file_id: ID,
                desktop_entry: entry,
                icon_receipt: &self.receipt,
                expected_revision: None,
            },
            policy,
        )
    }

    fn read(&self) -> Result<OwnedLauncher> {
        read_owned(&self.store, &self.caller, ID)
    }

    #[track_caller]
    fn metadata(&self) -> CommittedMetadata {
        CommittedMetadata::from_approval(&approval(&self.caller, &self.presentation), ID).unwrap()
    }

    #[track_caller]
    fn raw_install(&self, metadata: &[u8], render: impl FnOnce(&Path) -> String) {
        let identity = StoreIdentity::new(&self.caller, ID).unwrap();
        let png = self.store.read_icon(&self.receipt).unwrap();
        self.store
            .install(
                InstallRequest {
                    id: identity.as_id(),
                    metadata,
                    png: &png,
                    expected_revision: None,
                },
                |path| Ok::<_, EntryError>(render(path)),
            )
            .unwrap();
    }
}

#[track_caller]
fn approval(caller: &AuthenticatedCaller, presentation: &Presentation) -> AuthorizedInstall {
    let mut authority = Authority::new("clock-1".into(), Limits::default()).unwrap();
    consume(&mut authority, caller, presentation).0
}

#[track_caller]
fn consume(
    authority: &mut Authority,
    caller: &AuthenticatedCaller,
    presentation: &Presentation,
) -> (AuthorizedInstall, String) {
    consume_request(
        authority,
        caller,
        PrepareRequest {
            presentation: presentation.clone(),
            launcher_type: LauncherType::Application,
            target: None,
            editable_name: false,
            editable_icon: false,
        },
    )
}

#[track_caller]
fn consume_request(
    authority: &mut Authority,
    caller: &AuthenticatedCaller,
    request: PrepareRequest,
) -> (AuthorizedInstall, String) {
    let prompt = authority
        .prepare(
            0,
            caller,
            OpaqueTicket::new("ticket-0000000000000001".into()).unwrap(),
            request,
            1000,
        )
        .unwrap();
    let grant = authority
        .approve(
            0,
            caller,
            &prompt.id,
            prompt.request.presentation.clone(),
            OpaqueToken::new("entropy-0000000000000001".into()).unwrap(),
            1000,
        )
        .unwrap();
    let token = grant.token.as_str().to_owned();
    (authority.consume_install(0, caller, &token).unwrap(), token)
}

fn bind(
    entry: &ValidatedEntry,
    _approval: &AuthorizedInstall,
) -> std::result::Result<ValidatedEntry, PolicyRefusal> {
    // Fixture policy stands for the parent's trusted recipe verifier, which
    // must validate the original argv and actual source before normalization.
    entry
        .with_executable(Path::new(EXECUTABLE))
        .map_err(|_| PolicyRefusal::RecipeMismatch)
}

#[test]
fn publication_uses_selected_presentation_and_normalized_command() {
    let f = Fixture::new();
    let published = f
        .publish_with(
            approval(&f.caller, &f.presentation),
            ENTRY,
            |entry, auth| {
                assert_eq!(entry.exec().executable(), "example-app");
                assert_eq!(entry.try_exec(), Some("example-app"));
                assert_eq!(auth.presentation, f.presentation);
                assert_err!(
                    f.store
                        .read(StoreIdentity::new(&f.caller, ID).unwrap().as_id()),
                    StoreError::NotFound
                );
                bind(entry, auth)
            },
        )
        .unwrap();
    assert_eq!(published.phase, Phase::Published);
    assert_eq!(published.durability, Durability::Synced);
    let owned = f.read().unwrap();
    assert_eq!(owned.bundle.revision, published.revision);
    assert_eq!(owned.metadata.presentation, f.presentation);
    let text = &owned.bundle.entry;
    assert!(text.contains("Name=Approved\\sshortcut\n"));
    assert!(text.contains(&format!("Icon={}\n", owned.bundle.icon_path.display())));
    let parsed = entry::parse(text.as_bytes()).unwrap();
    assert_eq!(parsed.exec().executable(), EXECUTABLE);
    assert_eq!(
        parsed
            .exec()
            .expand(entry::Expansion {
                name: &f.presentation.name,
                icon_path: &owned.bundle.icon_path,
                desktop_file: None,
                files: &[],
                uris: &["https://example.test/exact%20value"],
            })
            .unwrap(),
        [
            EXECUTABLE,
            "--shortcut",
            "https://example.test/exact%20value"
        ],
    );
    assert!(text.contains(&format!("TryExec={EXECUTABLE}\n")));
    for forbidden in ["Unapproved", "[de]", "untrusted"] {
        assert!(!text.contains(forbidden));
    }
    let identity = StoreIdentity::new(&f.caller, ID).unwrap();
    assert_eq!(identity.as_id().app_id, f.caller.runtime.owner.namespace);
    assert_eq!(
        identity.as_id().installation_key,
        f.caller.source.installation_key
    );
    assert_eq!(identity.owner.len(), 64);
    assert_ne!(
        identity.owner,
        hex(sha256(f.caller.runtime.owner.principal_key.as_bytes()))
    );
    let mut changed = f.caller.runtime.owner.clone();
    changed.namespace = "org.example.Other".into();
    assert_ne!(stable_owner_key(&changed).unwrap(), identity.owner);
}

#[test]
fn desktop_ids_require_exact_namespace_and_bounded_safe_suffix() {
    let owner = caller().runtime.owner;
    for id in [
        "org.example.Other.shortcut.desktop",
        "org.example.App.desktop",
        "org.example.App..desktop",
        "org.example.App.shortcut.desktop/another",
        "../org.example.App.shortcut.desktop",
        "org.example.App.shortcut/child.desktop",
        "org.example.App.shortcut:child.desktop",
        "org.example.App.shortcüt.desktop",
        "org.example.App.shortcut.DESKTOP",
    ] {
        assert_err!(
            validate_desktop_id(&owner, id),
            Failure::InvalidDesktopId,
            "{id}"
        );
    }
    let prefix = format!("{}.", owner.namespace);
    let id = format!("{prefix}{}.desktop", "x".repeat(255 - prefix.len() - 8));
    assert_eq!(id.len(), 255);
    validate_desktop_id(&owner, &id).unwrap();
    assert_err!(
        validate_desktop_id(&owner, &format!("{prefix}x{id}")),
        Failure::InvalidDesktopId
    );
    validate_desktop_id(&owner, ID).unwrap();
}

#[test]
fn publish_rejects_foreign_namespace_changed_caller_and_stale_source() {
    let f = Fixture::new();
    let mut changed_runtime = f.caller.clone();
    changed_runtime.runtime.unique_sender = ":1.43".into();
    let mut changed_revision = f.caller.clone();
    changed_revision.source.source_revision = "revision-2".into();
    let mut changed_recipe = f.caller.clone();
    changed_recipe.source.recipe_digest = "b".repeat(64);
    for (current, id, expected_stale) in [
        (&f.caller, "org.example.Other.shortcut.desktop", false),
        (&changed_runtime, ID, false),
        (&changed_revision, ID, true),
        (&changed_recipe, ID, true),
    ] {
        let result = publish(
            &f.store,
            PublishRequest {
                caller: current,
                approval: approval(&f.caller, &f.presentation),
                desktop_file_id: id,
                desktop_entry: ENTRY,
                icon_receipt: &f.receipt,
                expected_revision: None,
            },
            |_, _| panic!("invalid owner/source must not reach recipe policy"),
        );
        assert!(result.is_err());
        if expected_stale {
            assert_err!(result, Failure::StaleSource);
        }
    }
    assert_err!(f.read(), Failure::Store(StoreError::NotFound));
}

#[test]
fn icon_receipt_and_approved_reference_must_match_exactly() {
    let f = Fixture::new();
    for case in 0..6 {
        let mut changed = f.presentation.clone();
        match case {
            0 => changed.icon.id = "another-receipt".into(),
            1 => changed.icon.content_digest = "c".repeat(64),
            2 => changed.icon.encoded_bytes += 1,
            3 => changed.icon.pixel_size += 1,
            4 => changed.icon.media_type = "image/svg+xml".into(),
            5 => changed.icon.content_digest = "c".repeat(63),
            _ => unreachable!(),
        }
        // An already-consumed value may be malformed only through a faulty
        // trusted integration. The leaf still fails closed on its shape/data.
        let mut authorization = approval(&f.caller, &f.presentation);
        authorization.presentation = changed;
        assert!(f
            .publish_with(authorization, ENTRY, |_, _| {
                panic!("icon mismatch must precede recipe policy")
            })
            .is_err());
    }
    let other = f
        .store
        .stage_icon(&f.store.read_icon(&f.receipt).unwrap())
        .unwrap();
    assert_err!(f.publish_receipt(&other, None), Failure::IconMismatch);
    assert_err!(f.read(), Failure::Store(StoreError::NotFound));
}

#[test]
fn staged_and_committed_icon_tampering_is_rejected() {
    let f = Fixture::new();
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt deliberate in-place tampering of the staged icon inode.
    seeddesk_atomic_file::write(
        f.root
            .path()
            .join("seeddesk-dynamic-launchers/icons")
            .join(f.receipt.id()),
        seeddesk_core::png::encode_rgba(2, 2, &[11; 16]).unwrap(),
    )
    .unwrap();
    assert_err!(
        f.publish_default(None),
        Failure::Store(StoreError::Conflict)
    );
    let f = Fixture::new();
    f.publish_default(None).unwrap();
    let owned = f.read().unwrap();
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt deliberate in-place tampering of the committed icon inode.
    seeddesk_atomic_file::write(&owned.bundle.icon_path, b"replaced bytes").unwrap();
    assert_err!(f.read(), Failure::Store(StoreError::Conflict));
}

#[test]
fn policy_refusal_and_unbound_command_never_publish_or_restore_token() {
    let f = Fixture::new();
    let mut authority = Authority::new("clock-1".into(), Limits::default()).unwrap();
    let (authorization, token) = consume(&mut authority, &f.caller, &f.presentation);
    assert_err!(
        f.publish_with(authorization, ENTRY, |_, _| Err(
            PolicyRefusal::RecipeMismatch
        )),
        Failure::Policy(PolicyRefusal::RecipeMismatch)
    );
    assert!(authority.consume_install(0, &f.caller, &token).is_err());
    let (authorization, token) = consume(&mut authority, &f.caller, &f.presentation);
    assert_err!(
        f.publish_with(authorization, b"not a desktop entry", |_, _| {
            panic!("invalid syntax must not reach recipe policy")
        }),
        Failure::Entry(_)
    );
    assert!(authority.consume_install(0, &f.caller, &token).is_err());
    assert_err!(
        f.publish_with(approval(&f.caller, &f.presentation), ENTRY, |parsed, _| {
            Ok(parsed.clone())
        }),
        Failure::Policy(PolicyRefusal::UnboundCommand)
    );
    for dir in ["applications", "seeddesk-dynamic-launchers/installations"] {
        assert_eq!(fs::read_dir(f.root.path().join(dir)).unwrap().count(), 0);
    }
}

#[test]
fn owned_replacement_requires_exact_expected_revision() {
    let mut f = Fixture::new();
    let first = f.publish_default(None).unwrap();
    f.presentation.name = "Replacement".into();
    assert_err!(
        f.publish_default(None),
        Failure::Store(StoreError::Conflict)
    );
    let second = f.publish_default(Some(&first.revision)).unwrap();
    assert_eq!(second.phase, Phase::Published);
    assert_ne!(second.revision, first.revision);
    assert_err!(
        f.publish_default(Some(&first.revision)),
        Failure::Store(StoreError::Conflict)
    );
    assert_err!(
        remove_owned(&f.store, &f.caller, ID, &first.revision),
        Failure::Store(StoreError::Conflict)
    );
    let owned = f.read().unwrap();
    assert_eq!(owned.bundle.revision, second.revision);
    assert_eq!(owned.metadata.presentation.name, "Replacement");
}

#[test]
fn owned_read_and_removal_isolate_stable_owner_and_installation() {
    let f = Fixture::new();
    let published = f.publish_default(None).unwrap();
    let mut another_owner = f.caller.clone();
    another_owner.runtime.owner.principal_key = "principal-2".into();
    let mut another_installation = f.caller.clone();
    another_installation.source.installation_key = "installation-2".into();
    for foreign in [&another_owner, &another_installation] {
        assert!(read_owned(&f.store, foreign, ID).is_err());
        assert!(remove_owned(&f.store, foreign, ID, &published.revision).is_err());
        assert!(finish_removal(&f.store, foreign, ID, &published.revision).is_err());
    }
    // Runtime session identity is intentionally absent from durable ownership.
    let mut next_runtime = f.caller.clone();
    next_runtime.runtime.bus_epoch = "bus-2".into();
    next_runtime.runtime.unique_sender = ":1.99".into();
    read_owned(&f.store, &next_runtime, ID).unwrap();
    assert_eq!(
        remove_owned(&f.store, &next_runtime, ID, &published.revision)
            .unwrap()
            .phase,
        Phase::Removed
    );
}

#[test]
fn getters_and_recovery_reject_stale_source_while_removal_keeps_identity() {
    for recipe_changed in [false, true] {
        let f = Fixture::new();
        let published = f.publish_default(None).unwrap();
        let mut current = f.caller.clone();
        if recipe_changed {
            current.source.recipe_digest = "b".repeat(64);
        } else {
            current.source.source_revision = "revision-2".into();
        }
        assert_err!(read_owned(&f.store, &current, ID), Failure::StaleSource);
        assert_err!(
            recover_owned(&f.store, &current, ID, &published.revision, |_, _, _| {
                panic!("stale source cannot reach recovery policy")
            }),
            Failure::StaleSource
        );
        assert_eq!(
            remove_owned(&f.store, &current, ID, &published.revision)
                .unwrap()
                .phase,
            Phase::Removed
        );
    }
}

#[test]
fn recovery_requires_current_recipe_and_preserves_prepared_receipt() {
    let f = Fixture::new();
    let published = f.publish_default(None).unwrap();
    let wrong: Revision = serde_json::from_value(format!("r-{}", "0".repeat(32)).into()).unwrap();
    assert_err!(
        recover_owned(&f.store, &f.caller, ID, &wrong, |_, _, _| {
            panic!("wrong revision must not reach recovery policy")
        }),
        Failure::Store(StoreError::Conflict)
    );
    assert_err!(
        recover_owned(&f.store, &f.caller, ID, &published.revision, |_, _, _| {
            Err(PolicyRefusal::ExecutableChanged)
        }),
        Failure::Policy(PolicyRefusal::ExecutableChanged)
    );
    let recovered = recover_owned(
        &f.store,
        &f.caller,
        ID,
        &published.revision,
        |parsed, metadata, current| {
            assert_eq!(parsed.exec().executable(), EXECUTABLE);
            assert_eq!(metadata.source, current.source);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        (recovered.revision, recovered.phase),
        (published.revision.clone(), Phase::Published)
    );
    // A user removed the public export. The store cannot recreate its old
    // private anchor, so it reports Prepared/ExportUnavailable without lying
    // that no private publication point was ever crossed.
    fs::remove_file(f.root.path().join("applications").join(ID)).unwrap();
    let recovered = recover_owned(&f.store, &f.caller, ID, &published.revision, |_, _, _| {
        Ok(())
    })
    .unwrap();
    assert_eq!(
        (recovered.revision, recovered.phase, recovered.issue),
        (
            published.revision,
            Phase::Prepared,
            Some(ReceiptIssue::ExportUnavailable)
        )
    );
}

#[test]
fn committed_metadata_schema_is_strict_bounded_and_durable_only() {
    let f = Fixture::new();
    let metadata = f.metadata();
    let encoded = metadata.encode().unwrap();
    assert_eq!(CommittedMetadata::decode(&encoded).unwrap(), metadata);
    let json = serde_json::to_value(&metadata).unwrap();
    let encoded_text = String::from_utf8(encoded.clone()).unwrap();
    for field in [
        "runtime",
        "token",
        "authority",
        "bus_epoch",
        "unique_sender",
        "prompt_id",
    ] {
        assert!(!encoded_text.contains(field));
    }
    for mutation in 0..12 {
        let mut changed = json.clone();
        match mutation {
            0 => changed["schema"] = 2.into(),
            1 => changed["runtime"] = "transient-owner".into(),
            2 => changed["owner"]["surprise"] = true.into(),
            3 => changed["source"]["recipe_digest"] = "a".repeat(63).into(),
            4 => changed["source"]["source_revision"] = "r".repeat(257).into(),
            5 => changed["presentation"]["name"] = "n".repeat(257).into(),
            6 => changed["presentation"]["icon"]["pixel_size"] = 513.into(),
            7 => changed["target"] = "https://example.test/".into(),
            8 => changed["launcher_type"] = "unknown".into(),
            9 => {
                changed.as_object_mut().unwrap().remove("target");
            }
            10 => changed["desktop_file_id"] = "org.other.App.shortcut.desktop".into(),
            11 => changed["presentation"]["icon"]["id"] = "not-a-store-receipt".into(),
            _ => unreachable!(),
        }
        assert_err!(
            CommittedMetadata::decode(&serde_json::to_vec(&changed).unwrap()),
            Failure::InvalidMetadata,
            "mutation {mutation}"
        );
    }
    assert!(CommittedMetadata::decode(&vec![b' '; MAX_METADATA_BYTES + 1]).is_err());
    let duplicate = encoded_text.replacen("{", "{\"schema\":1,", 1);
    assert!(CommittedMetadata::decode(duplicate.as_bytes()).is_err());
    let mut web = metadata;
    web.launcher_type = LauncherType::WebApplication;
    web.target = Some("https://example.test/path?q=exact%20value#fragment".into());
    assert_eq!(
        CommittedMetadata::decode(&web.encode().unwrap())
            .unwrap()
            .target,
        web.target
    );
    for target in [
        "file:///etc/passwd",
        "https://user@example.test/",
        "https://exa%6dple.test/",
        "https://example.test/\n",
        "https:///path",
    ] {
        web.target = Some(target.into());
        assert!(web.encode().is_err());
    }
    web.target = Some(format!(
        "https://example.test/{}",
        "x".repeat(MAX_TARGET_BYTES)
    ));
    assert!(web.encode().is_err());
}

#[test]
fn web_publication_retains_exact_approved_target_and_requires_target_policy() {
    let f = Fixture::new();
    let target = "https://example.test/approved?q=1#fragment";
    for input_target in ["https://example.test/substituted", target] {
        let mut authority = Authority::new("clock-1".into(), Limits::default()).unwrap();
        let (authorization, _) = consume_request(
            &mut authority,
            &f.caller,
            PrepareRequest {
                presentation: f.presentation.clone(),
                launcher_type: LauncherType::WebApplication,
                target: Some(target.into()),
                editable_name: false,
                editable_icon: false,
            },
        );
        let input = format!(
            "[Desktop Entry]\nType=Application\nExec=example-app --web \"{input_target}\"\n"
        );
        let result = f.publish_with(authorization, input.as_bytes(), |entry, auth| {
            assert_eq!(auth.launcher_type, LauncherType::WebApplication);
            let approved_target = auth.target.as_deref().unwrap();
            if entry.exec().arguments()[2].parts
                != [entry::ExecPart::Literal(approved_target.into())]
            {
                return Err(PolicyRefusal::TargetMismatch);
            }
            bind(entry, auth)
        });
        if input_target != target {
            assert_err!(result, Failure::Policy(PolicyRefusal::TargetMismatch));
            assert!(f.read().is_err());
        } else {
            assert_eq!(result.unwrap().phase, Phase::Published);
            let owned = f.read().unwrap();
            assert_eq!(owned.metadata.launcher_type, LauncherType::WebApplication);
            assert_eq!(owned.metadata.target.as_deref(), Some(target));
        }
    }
}

#[test]
fn owned_read_checks_metadata_identity_icon_and_canonical_entry() {
    for mutation in 0..7 {
        let f = Fixture::new();
        let mut metadata = f.metadata();
        match mutation {
            0 => metadata.owner.principal_key = "principal-2".into(),
            1 => metadata.source.installation_key = "installation-2".into(),
            2 => metadata.presentation.icon.content_digest = "b".repeat(64),
            3 => metadata.presentation.icon.pixel_size = 3,
            _ => (),
        }
        let bytes = metadata.encode().unwrap();
        let bound = bind(
            &entry::parse(ENTRY).unwrap(),
            &approval(&f.caller, &f.presentation),
        )
        .unwrap();
        f.raw_install(&bytes, |path| match mutation {
            4 => bound.render("Unapproved", path).unwrap(),
            5 => bound
                .render(&f.presentation.name, Path::new("/foreign/icon.png"))
                .unwrap(),
            6 => format!(
                "{}Name[de]=Unapproved\n",
                bound.render(&f.presentation.name, path).unwrap()
            ),
            _ => bound.render(&f.presentation.name, path).unwrap(),
        });
        assert!(f.read().is_err(), "mutation {mutation}");
    }
}

#[test]
fn removal_and_finish_removal_preserve_separate_application_data() {
    let f = Fixture::new();
    let published = f.publish_default(None).unwrap();
    let profile = f.root.path().join("browser-profile");
    let application_data = f.root.path().join("application-data");
    for directory in [&profile, &application_data] {
        fs::create_dir(directory).unwrap();
        seeddesk_atomic_file::write(directory.join("keep"), b"user data").unwrap();
    }
    let owned = f.read().unwrap();
    let slot = owned.bundle.icon_path.parent().unwrap().parent().unwrap();
    let foreign = slot.join("unknown-user-file");
    seeddesk_atomic_file::write(&foreign, b"preserve until user removes").unwrap();
    let removed = remove_owned(&f.store, &f.caller, ID, &published.revision).unwrap();
    assert_eq!(
        (removed.phase, removed.issue),
        (Phase::Removed, Some(ReceiptIssue::CleanupPending))
    );
    let mut current = f.caller.clone();
    current.source.source_revision = "revision-2".into();
    current.source.recipe_digest = "b".repeat(64);
    assert_eq!(
        finish_removal(&f.store, &current, ID, &published.revision)
            .unwrap()
            .issue,
        Some(ReceiptIssue::CleanupPending)
    );
    assert_eq!(fs::read(&foreign).unwrap(), b"preserve until user removes");
    fs::remove_file(foreign).unwrap();
    let finished = finish_removal(&f.store, &current, ID, &published.revision).unwrap();
    assert_eq!((finished.phase, finished.issue), (Phase::Removed, None));
    for directory in [&profile, &application_data] {
        assert_eq!(fs::read(directory.join("keep")).unwrap(), b"user data");
    }
    assert!(!f.root.path().join("applications").join(ID).exists());
}

#[test]
fn selected_menu_reads_validate_owned_metadata_without_granting_mutation_or_launch() {
    let f = Fixture::new();
    f.publish_default(None).unwrap();
    let selector =
        crate::dynamic_launcher::invocation::Selector::for_caller(&f.caller, ID).unwrap();
    let read = read_selected(&f.store, &selector).unwrap();
    assert!(read.metadata.owner == f.caller.runtime.owner);
    assert!(read.metadata.source == f.caller.source);
    // The menu can read historical metadata to select current policy. It does
    // not authenticate a caller or make that source executable after an update.
    let mut updated = f.caller.clone();
    updated.source.source_revision = "new-revision".into();
    assert_err!(read_owned(&f.store, &updated, ID), Failure::StaleSource);
    assert!(read_selected(&f.store, &selector).is_ok());
    let mut foreign = f.caller.clone();
    foreign.runtime.owner.principal_key = "another-principal".into();
    let other = crate::dynamic_launcher::invocation::Selector::for_caller(&foreign, ID).unwrap();
    assert_err!(
        read_selected(&f.store, &other),
        Failure::Store(StoreError::NotFound)
    );
    // A valid store receipt with inconsistent opaque metadata still fails this
    // read, rather than letting the selector assign ownership to the contents.
    let other_fixture = Fixture::new();
    let mut contents = other_fixture.metadata();
    contents.owner = foreign.runtime.owner;
    other_fixture.raw_install(&contents.encode().unwrap(), |path| {
        entry::parse(ENTRY)
            .unwrap()
            .with_executable(Path::new(EXECUTABLE))
            .unwrap()
            .render(&other_fixture.presentation.name, path)
            .unwrap()
    });
    assert_err!(
        read_selected(&other_fixture.store, &selector),
        Failure::InvalidMetadata
    );
}

#[test]
fn owned_size_probe_checks_identity_source_and_metadata_but_never_authorizes_payload_bytes() {
    let f = Fixture::new();
    let published = f.publish_default(None).unwrap();
    let full = f.read().unwrap();
    let preview = inspect_owned(&f.store, &f.caller, ID).unwrap();
    assert_eq!(preview.metadata, full.metadata);
    assert_eq!(preview.description.revision, published.revision);
    assert_eq!(
        preview.description.entry_bytes as usize,
        full.bundle.entry.len()
    );
    assert_eq!(
        preview.description.icon_bytes as usize,
        full.bundle.png.len()
    );
    let mut changed = f.caller.clone();
    changed.source.source_revision = "new-current-source".into();
    assert_err!(inspect_owned(&f.store, &changed, ID), Failure::StaleSource);
    changed = f.caller.clone();
    changed.runtime.owner.principal_key = "another-principal".into();
    assert!(inspect_owned(&f.store, &changed, ID).is_err());
    seeddesk_atomic_file::write(&full.bundle.icon_path, b"untrusted new bytes").unwrap();
    assert!(
        inspect_owned(&f.store, &f.caller, ID).is_ok(),
        "receipt sizes are only reservation hints"
    );
    assert!(
        f.read().is_err(),
        "the later full read must verify exact bytes"
    );
}
