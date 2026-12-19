use super::super::{
    portal_test_support::{
        copy_native, exec_lease, exec_request, installed_launcher_facts, prepared_receipt,
        publish_catalog, registered_launcher_facts, write_desktop_entry,
    },
    tests::{catalog_app, hold_catalog},
};
use super::*;
use seeddesk_core::desktop_protocol::PreparedExecutableState;
use std::fs;

const NOW: u64 = 100;

fn expected(receipt: PreparedExecutable) -> ExpectedReceipt {
    ExpectedReceipt {
        receipt,
        request: exec_request('1'),
        reference: exec_lease('1', 1),
    }
}
fn reg_facts(app: &RepositoryApplication, path: &std::path::Path) -> RequestFacts {
    registered_launcher_facts(app, path).1
}
fn inst_facts(id: &str) -> RequestFacts {
    installed_launcher_facts(id).1
}

#[test]
fn registered_source_selection_preparation_and_usability() {
    let app = catalog_app("reader", 640, 480);
    let root = tempfile::tempdir().unwrap();
    let path = copy_native(root.path(), "native");
    let facts = reg_facts(&app, &path);
    let rec = prepared_receipt(
        &path,
        exec_request('1'),
        exec_lease('1', 1),
        "reader",
        NOW + 1000,
    );
    let req = Some(exec_request('1'));

    let catalog = hold_catalog(vec![app.clone()]);
    let snap = SourceSnapshot::select(&facts).unwrap();
    let prep = snap
        .clone()
        .prepare(Some(expected(rec.clone())), NOW)
        .unwrap();
    assert!(
        snap.registered()
            && snap.label() == "reader"
            && prep.native().is_none()
            && prep.receipt() == Some(&rec)
            && SourceSnapshot::for_owner(prep.current_source().owner()).as_ref()
                == Some(prep.snapshot())
            && prep.usable(&facts, std::slice::from_ref(&rec), req, NOW)
            && facts.admit(&prep, 1, "epoch-a", ":1.2").is_some()
    );

    let (mut wrong_build, mut dispatched) = (rec.clone(), rec.clone());
    wrong_build.source.build_id = "other".into();
    dispatched.result = PreparedExecutableState::Dispatched;
    for (recs, r, at) in [
        (vec![], req, NOW),
        (vec![rec.clone()], None, NOW),
        (vec![rec.clone()], req, rec.expires_monotonic_micros),
        (vec![wrong_build], req, NOW),
        (vec![dispatched], req, NOW),
    ] {
        assert!(!prep.usable(&facts, &recs, r, at));
    }

    drop(catalog);
    assert!(!prep.usable(&facts, std::slice::from_ref(&rec), req, NOW));
    for dim in 0..2 {
        let mut changed = app.clone();
        if dim == 0 {
            changed.repository = Some("slot2".into());
        } else {
            changed.xwayland = !changed.xwayland;
        }
        let _c = hold_catalog(vec![changed]);
        assert!(
            !snap.current(&facts) && !prep.usable(&facts, std::slice::from_ref(&rec), req, NOW)
        );
    }
    let _catalog = hold_catalog(vec![app]);
    assert!(snap.current(&facts) && prep.usable(&facts, std::slice::from_ref(&rec), req, NOW));

    let mut wrong_lease = expected(rec.clone());
    wrong_lease.reference.serial += 1;
    assert!(snap.clone().prepare(Some(wrong_lease), NOW).is_err());
    fs::remove_file(path).unwrap();
    assert!(
        SourceSnapshot::select(&facts).is_some() && snap.prepare(Some(expected(rec)), NOW).is_err()
    );
    let (mut no_img, mut no_relay) = (facts.clone(), facts);
    (no_img.image, no_relay.relay) = (None, false);
    assert!(
        SourceSnapshot::select(&no_img).is_none() && SourceSnapshot::select(&no_relay).is_none()
    );
}

#[test]
fn installed_source_selection_preparation_and_unsupported_contracts() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    write_desktop_entry(root.path(), "Org.Reader", "Reader", "/usr/bin/true", "");
    catalog.publish(root.path());
    assert!(
        program::cached_entry_source("Org.Reader").is_none() && !program::poll_catalog_prefetch()
    );

    let facts = inst_facts("Org.Reader");
    let prep = SourceSnapshot::select(&facts)
        .unwrap()
        .prepare(None, NOW)
        .unwrap();
    let admitted = facts.admit(&prep, 1, "epoch-a", ":1.2").unwrap();
    let owner = &admitted.caller.runtime.owner;
    let mut foreign = owner.clone();
    foreign.principal_key.push_str("-x");
    assert!(
        !prep.snapshot().registered()
            && prep.snapshot().label() == "Reader"
            && prep.native().is_some()
            && prep.receipt().is_none()
            && prep.usable(&facts, &[], None, NOW)
            && !prep.usable(&facts, &[], Some(exec_request('1')), NOW)
            && owner.namespace == "Org.Reader"
            && SourceSnapshot::for_owner(owner).as_ref() == Some(prep.snapshot())
            && prep.snapshot().current_owner(owner)
            && SourceSnapshot::for_owner(&foreign).is_none()
    );

    // Republish invalidates old preparation; unlinked file fails worker prepare.
    write_desktop_entry(
        root.path(),
        "Org.Reader",
        "Reader",
        "/usr/bin/true",
        "Comment=Changed\n",
    );
    catalog.publish(root.path());
    assert!(
        !prep.usable(&facts, &[], None, NOW)
            && SourceSnapshot::for_owner(owner).is_none()
            && !program::poll_catalog_prefetch()
            && !prep.snapshot().current_owner(owner)
            && SourceSnapshot::for_owner(owner).is_some()
    );
    let cur = inst_facts("Org.Reader");
    let cur_snap = SourceSnapshot::select(&cur).unwrap();
    fs::remove_file(root.path().join("Org.Reader.desktop")).unwrap();
    assert!(SourceSnapshot::select(&cur).is_some() && cur_snap.prepare(None, NOW).is_err());

    // Unsupported desktop entry contracts and Flatpak principals fail closed.
    for extra in [
        "Terminal=true\n",
        "DBusActivatable=true\n",
        "X-Flatpak=org.example.Reader\n",
        "Path=/tmp\n",
    ] {
        write_desktop_entry(root.path(), "Org.Reader", "Reader", "/usr/bin/true", extra);
        publish_catalog(&catalog, root.path());
        assert!(
            SourceSnapshot::select(&inst_facts("Org.Reader")).is_none(),
            "{extra}"
        );
    }
    write_desktop_entry(root.path(), "Org.Reader", "Reader", "/usr/bin/true", "");
    publish_catalog(&catalog, root.path());
    let mut flatpak = inst_facts("Org.Reader");
    flatpak.principal = Some(DesktopServicePrincipal::Flatpak {
        application_id: "org.example.Reader".into(),
    });
    assert!(SourceSnapshot::select(&flatpak).is_none());
}
