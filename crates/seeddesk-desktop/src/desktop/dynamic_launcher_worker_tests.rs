use super::super::{
    portal_test_support::{
        copy_native, exec_lease, exec_request, grant_launcher_approval, installed_launcher_facts,
        prepared_receipt, publish_catalog, registered_launcher_facts, sample_png,
        write_desktop_entry,
    },
    *,
};
use super::*;
use crate::dynamic_launcher::{
    authority::{AuthenticatedCaller, Authority, Limits},
    transfers::{SerialState, Transfers},
};
use std::fs;

const ID: &str = "Org.Reader.shortcut.desktop";
const NOW: u64 = 100;
fn now() -> Option<u64> {
    Some(NOW)
}
fn pool() -> Transfers {
    Transfers::new(SerialState::default(), 1000).unwrap()
}

struct Fix {
    root: tempfile::TempDir,
    worker: Worker,
    snapshot: SourceSnapshot,
    facts: RequestFacts,
    catalog: program::TestCatalog,
}

impl Fix {
    fn new() -> Self {
        let catalog = program::hold_test_catalog();
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            data: root.path().into(),
            account_launcher: "/usr/bin/true".into(),
            publication: "/run/user/1/seeddesk/accepted-services".into(),
        };
        let worker = Worker::open(paths).unwrap();
        let apps = root.path().join("applications");
        write_desktop_entry(
            &apps,
            "Org.Reader",
            "Verified Reader",
            "/usr/bin/true --window",
            "",
        );
        publish_catalog(&catalog, &apps);
        let (snapshot, facts) = installed_launcher_facts("Org.Reader");
        Self {
            root,
            worker,
            snapshot,
            facts,
            catalog,
        }
    }
    fn prep(&self, cancellation: Cancellation) -> Preparation {
        Preparation {
            snapshot: self.snapshot.clone(),
            receipt: None,
            facts: self.facts.clone(),
            request: 1,
            epoch: "epoch".into(),
            sender: ":1.2".into(),
            cancellation,
        }
    }
    fn prepare_now(&self) -> Prepared {
        prepare(self.prep(Cancellation::default()), &mut now).unwrap()
    }
    fn rescan(&self) {
        publish_catalog(&self.catalog, &self.root.path().join("applications"));
    }
    fn upload(
        &self,
        p: &mut Transfers,
        c: &AuthenticatedCaller,
        kind: BlobKind,
        bytes: &[u8],
        seq: usize,
    ) -> BlobLease {
        let uid = format!("00000000-0000-0000-0000-{seq:012x}");
        let id = p
            .begin_upload(0, &c.runtime, &uid, kind, bytes.len() as u32)
            .unwrap();
        p.upload(0, &c.runtime, id.as_str(), 0, bytes).unwrap();
        p.take_upload(0, &c.runtime, id.as_str(), kind).unwrap()
    }
    fn publish_work(
        &self,
        p: &mut Transfers,
        c: &AuthenticatedCaller,
        id: &str,
        cmd: &str,
        replace: bool,
    ) -> std::result::Result<MutationReceipt, Failure> {
        let blob = self.upload(p, c, BlobKind::Icon, &sample_png([37; 4]), 1);
        let staged = self.worker.stage(&blob, &Cancellation::default()).unwrap();
        let mut auth = Authority::new("epoch".into(), Limits::default()).unwrap();
        let grant = grant_launcher_approval(
            &mut auth,
            0,
            c,
            " Approved shortcut ",
            staged.reference,
            true,
            1000,
        );
        let approval = auth.consume_install(0, c, grant.token.as_str()).unwrap();
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Untrusted\nExec={cmd}\nIcon=/untrusted/icon\n"
        );
        let work = Publication {
            preparation: self.prep(Cancellation::default()),
            approval,
            desktop_file_id: id.into(),
            entry: self.upload(p, c, BlobKind::DesktopEntry, entry.as_bytes(), 2),
            icon: staged.receipt,
            namespace: NamespaceSnapshot::capture(
                self.root.path(),
                if id.is_empty() { ID } else { id },
                replace,
            )
            .unwrap(),
            expected_revision: None,
        };
        if replace {
            self.worker.install(work, &mut now)
        } else {
            self.worker.publish(work, &mut now)
        }
    }
    fn inspect(
        &self,
        prep: &Prepared,
        c: &AuthenticatedCaller,
        id: &str,
    ) -> Box<publication::OwnedPreview> {
        let op = OwnedOperation::Inspect {
            desktop_file_id: id.into(),
        };
        let OwnedAnswer::Preview(prev) = self
            .worker
            .owned(prep, c, op, &Cancellation::default(), &mut now)
            .unwrap()
        else {
            panic!()
        };
        prev
    }
    fn dl_writer(
        p: &mut Transfers,
        c: &AuthenticatedCaller,
        seq: usize,
        kind: BlobKind,
        bytes: u32,
    ) -> crate::dynamic_launcher::transfers::DownloadWriter {
        let uid = format!("00000000-0000-0000-0000-{seq:012x}");
        p.begin_download(0, &c.runtime, &uid, kind, bytes).unwrap()
    }
    fn dl(
        &self,
        (prep, c): (&Prepared, &AuthenticatedCaller),
        id: &str,
        prev: Box<publication::OwnedPreview>,
        writer: crate::dynamic_launcher::transfers::DownloadWriter,
        kind: BlobKind,
        ns: Option<Box<NamespaceSnapshot>>,
    ) -> std::result::Result<OwnedAnswer, Failure> {
        let op = OwnedOperation::Download {
            desktop_file_id: id.into(),
            preview: prev,
            writer,
            kind,
            recovery_namespace: ns,
        };
        self.worker
            .owned(prep, c, op, &Cancellation::default(), &mut now)
    }
    fn remove(
        &self,
        prep: &Prepared,
        c: &AuthenticatedCaller,
    ) -> std::result::Result<OwnedAnswer, Failure> {
        let op = OwnedOperation::Remove {
            desktop_file_id: ID.into(),
        };
        self.worker
            .owned(prep, c, op, &Cancellation::default(), &mut now)
    }
    fn act_prep(
        &self,
        sel: &Selector,
        cand: Option<ActivationCandidate>,
        deadline: u64,
    ) -> std::result::Result<PreparedActivation, Failure> {
        let snap = Box::new(
            super::super::dynamic_launcher_activation::Selection::capture(self.root.path(), ID)
                .unwrap(),
        );
        let cand = cand.unwrap_or_else(|| {
            self.worker
                .inspect_activation(sel, &snap, &Cancellation::default())
                .unwrap()
        });
        let p = ActivationPreparation {
            selector: sel.clone(),
            selection: snap,
            snapshot: SourceSnapshot::for_owner(&cand.metadata.owner).unwrap(),
            candidate: cand,
            receipt: None,
            cancellation: Cancellation::default(),
            deadline,
        };
        self.worker.prepare_activation(p, &mut now)
    }
}

#[test]
fn worker_prepare_publish_cancel_and_registered_expiry() {
    let f = Fix::new();
    let caller = f.prepare_now().admitted.caller;
    let mut p = pool();
    let err = f
        .publish_work(
            &mut p,
            &caller,
            ID,
            "/usr/bin/true --execute=arbitrary",
            false,
        )
        .unwrap_err();
    assert!(matches!(
        err,
        Failure::Publication(publication::Failure::Policy(
            publication::PolicyRefusal::RecipeMismatch
        ))
    ));
    assert!(!f.root.path().join("applications").join(ID).exists());

    let mut p = pool();
    let rec = f
        .publish_work(&mut p, &caller, ID, "/usr/bin/true --window", false)
        .unwrap();
    assert_eq!(rec.phase, Phase::Published);
    assert!(publication::read_owned(f.worker.store(), &caller, ID)
        .unwrap()
        .bundle
        .entry
        .contains("Name=\\sApproved\\sshortcut\\s\n"));
    f.rescan();
    assert_eq!(
        program::cached_entry_launch(ID).unwrap().name,
        " Approved shortcut "
    );

    // Mid-prepare cancellation fails closed.
    let mid = Cancellation::default();
    let obs = mid.clone();
    let mut calls = 0;
    let res = prepare(f.prep(mid), &mut || {
        calls += 1;
        if calls == 2 {
            obs.cancel();
        }
        Some(NOW)
    });
    assert!(matches!(res, Err(Failure::Cancelled)));

    // Registered preparation refuses receipt expiry after hashing.
    let root = tempfile::tempdir().unwrap();
    let path = copy_native(root.path(), "image");
    let app = super::super::tests::catalog_app("reader", 640, 480);
    let (spec, facts) = registered_launcher_facts(&app, &path);
    let (req, lease) = (exec_request('1'), exec_lease('1', 1));
    let receipt = prepared_receipt(&path, req, lease.clone(), &spec.id, 1000);
    let reg_prep = Preparation {
        snapshot: SourceSnapshot::Registered {
            spec: Box::new(spec),
            repository: app.repository,
            label: "Reader".into(),
        },
        receipt: Some(ExpectedReceipt {
            receipt,
            request: req,
            reference: lease,
        }),
        facts,
        request: 1,
        epoch: "epoch".into(),
        sender: ":1.2".into(),
        cancellation: Cancellation::default(),
    };
    let mut ticks = 0;
    let expired = prepare(reg_prep, &mut || {
        ticks += 1;
        Some(if ticks == 1 { 1 } else { 1000 })
    });
    assert!(matches!(expired, Err(Failure::SourceChanged)) && ticks == 2);
}

#[test]
fn worker_owned_download_removal_recovery_and_activation_fencing() {
    let f = Fix::new();
    let caller = f.prepare_now().admitted.caller;
    let mut p = pool();
    let rec = f
        .publish_work(&mut p, &caller, ID, "/usr/bin/true --window", false)
        .unwrap();
    let prep = f.prepare_now();

    let prev = f.inspect(&prep, &caller, ID);
    assert_eq!(prev.description.revision, rec.revision);
    let w1 = Fix::dl_writer(
        &mut p,
        &caller,
        3,
        BlobKind::Icon,
        prev.description.icon_bytes,
    );
    let OwnedAnswer::Download {
        mut writer,
        size: 2,
        recovered: None,
        ..
    } = f
        .dl((&prep, &caller), ID, prev, w1, BlobKind::Icon, None)
        .unwrap()
    else {
        panic!()
    };
    let id = p.finish_download(0, &caller.runtime, &mut writer).unwrap();
    assert!(p
        .read_blob(0, &caller.runtime, id.as_str(), 0)
        .unwrap()
        .done());

    let mut lost = pool();
    let prev_c = f.inspect(&prep, &caller, ID);
    let wc = Fix::dl_writer(
        &mut lost,
        &caller,
        5,
        BlobKind::Icon,
        prev_c.description.icon_bytes,
    );
    lost.owner_lost(0, &caller.runtime).unwrap();
    assert!(matches!(
        f.dl((&prep, &caller), ID, prev_c, wc, BlobKind::Icon, None),
        Err(Failure::Cancelled)
    ));

    assert!(matches!(
        f.publish_work(&mut p, &caller, "", "/usr/bin/true --window", true),
        Err(Failure::InvalidInput)
    ));
    let rec = f
        .publish_work(&mut p, &caller, ID, "/usr/bin/true --window", true)
        .unwrap();

    let rec_id = "Org.Reader.recover.desktop";
    let rec_dest = f.root.path().join("applications").join(rec_id);
    let orig = publication::read_owned(f.worker.store(), &caller, ID).unwrap();
    let parsed = crate::dynamic_launcher::entry::parse(orig.bundle.entry.as_bytes()).unwrap();
    assert!(dynamic_launcher_recipe::validate_owned(
        &prep.source,
        &orig.metadata,
        &parsed,
        &["/wrong".into()]
    )
    .is_err());
    let rec_sel = Selector::for_caller(&caller, rec_id).unwrap();
    let rec_cmd = crate::dynamic_launcher::invocation::command(
        &f.worker.paths.account_launcher,
        &f.worker.paths.publication,
        &rec_sel,
    )
    .unwrap();
    let rec_parsed = parsed.with_literal_command(&rec_cmd).unwrap();
    let mut rec_meta = orig.metadata;
    rec_meta.desktop_file_id = rec_id.into();
    let req_i = crate::dynamic_launcher::store::InstallRequest {
        id: rec_sel.as_id(),
        metadata: &serde_json::to_vec(&rec_meta).unwrap(),
        png: &orig.bundle.png,
        expected_revision: None,
    };
    let prep_rec = f
        .worker
        .store()
        .install(req_i, |path| {
            seeddesk_atomic_file::write(&rec_dest, "raced").unwrap();
            rec_parsed.render(&rec_meta.presentation.name, path)
        })
        .unwrap();
    assert_eq!(prep_rec.phase, Phase::Prepared);
    fs::remove_file(&rec_dest).unwrap();
    let prev_r = f.inspect(&prep, &caller, rec_id);
    let wr = Fix::dl_writer(
        &mut p,
        &caller,
        6,
        BlobKind::DesktopEntry,
        prev_r.description.entry_bytes,
    );
    let ns_r = Box::new(NamespaceSnapshot::capture(f.root.path(), rec_id, true).unwrap());
    let OwnedAnswer::Download {
        recovered: Some(done_r),
        ..
    } = f
        .dl(
            (&prep, &caller),
            rec_id,
            prev_r,
            wr,
            BlobKind::DesktopEntry,
            Some(ns_r),
        )
        .unwrap()
    else {
        panic!()
    };
    assert!(done_r.phase == Phase::Published && rec_dest.exists());

    f.rescan();
    let sel = Selector::for_caller(&caller, ID).unwrap();
    assert_eq!(
        f.act_prep(&sel, None, NOW + 1000).unwrap().metadata.owner,
        caller.runtime.owner
    );
    assert!(matches!(
        f.act_prep(&sel, None, NOW),
        Err(Failure::SourceChanged)
    ));
    let snap = Box::new(
        super::super::dynamic_launcher_activation::Selection::capture(f.root.path(), ID).unwrap(),
    );
    let mut bad_cand = f
        .worker
        .inspect_activation(&sel, &snap, &Cancellation::default())
        .unwrap();
    let orig_cand = f
        .worker
        .inspect_activation(&sel, &snap, &Cancellation::default())
        .unwrap();
    bad_cand.revision = prep_rec.revision;
    assert!(matches!(
        f.act_prep(&sel, Some(bad_cand), NOW + 1000),
        Err(Failure::SourceChanged)
    ));
    write_desktop_entry(
        &f.root.path().join("applications"),
        "Org.Reader",
        "Verified Reader",
        "/usr/bin/true --changed",
        "",
    );
    f.rescan();
    let ch_p = ActivationPreparation {
        selector: sel,
        selection: snap,
        snapshot: SourceSnapshot::for_owner(&orig_cand.metadata.owner).unwrap(),
        candidate: orig_cand,
        receipt: None,
        cancellation: Cancellation::default(),
        deadline: NOW + 1000,
    };
    assert!(matches!(
        f.worker.prepare_activation(ch_p, &mut now),
        Err(Failure::Publication(publication::Failure::Policy(
            publication::PolicyRefusal::SourceChanged
        )))
    ));

    // Remove refuses foreign file overwrite and succeeds once owned file is intact.
    let (dest, backup) = (
        f.root.path().join("applications").join(ID),
        f.root.path().join("backup.desktop"),
    );
    fs::rename(&dest, &backup).unwrap();
    seeddesk_atomic_file::write(&dest, "user file").unwrap();
    assert!(matches!(
        f.remove(&prep, &caller),
        Err(Failure::Publication(publication::Failure::Store(
            StoreError::Conflict
        )))
    ));
    fs::rename(&backup, &dest).unwrap();
    assert!(
        matches!(f.remove(&prep, &caller).unwrap(), OwnedAnswer::Removed(r) if r.revision == rec.revision && r.phase == Phase::Removed)
    );
}
