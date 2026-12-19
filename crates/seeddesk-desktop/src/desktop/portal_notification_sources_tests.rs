use super::super::portal_test_support::{
    auth_image, manifest_spec, portal_action, publish_catalog, write_desktop_entry,
};
use super::*;
use crate::{notification_portal::lifetime::ActivationBinding, program};
use seeddesk_core::{
    dbus::Value,
    desktop_protocol::{ApplicationSource, ApplicationValue},
    launch_image::{AuthenticatedImage, ExpectedImage},
};
use std::path::Path;

const DESKTOP_ID: &str = "Org.Reader";

fn launchers() -> Vec<ApplicationSpec> {
    [
        DESKTOP_ENTRY_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
    ]
    .into_iter()
    .map(manifest_spec)
    .collect()
}

fn image(p: &PreparedInstalledSource) -> AuthenticatedImage {
    let n = p.native();
    auth_image(
        p.declaration().source_key.clone(),
        n.revision().clone(),
        p.current_source()
            .launch_recipe(DESKTOP_ENTRY_APPLICATION_ID)
            .cloned(),
        n.image().device(),
        n.image().inode(),
        (1, 1),
    )
}

fn binding(p: &PreparedInstalledSource) -> ActivationBinding {
    p.current_source().binding(&image(p)).unwrap()
}

fn prepare(
    held: &program::TestCatalog,
    root: &Path,
    exec: &str,
    extra: &str,
) -> PreparedInstalledSource {
    write_desktop_entry(root, DESKTOP_ID, "Reader", exec, extra);
    publish_catalog(held, root);
    let sel = program::cached_entry_source(DESKTOP_ID).unwrap();
    prepare_installed_source(sel, launchers()).unwrap()
}

#[test]
fn installed_source_fingerprint_stability_sensitivity_and_bounds() {
    let held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let specs = launchers();
    let first = prepare(&held, root.path(), "/usr/bin/true %U", "");
    let sel = first.selected().clone();
    let orig = binding(&first);
    assert!(first.current_source().accepts_retained_binding(&orig));

    // Stable across launcher reordering and unrelated catalog publication.
    let mut rev_specs = specs.clone();
    rev_specs.reverse();
    assert_eq!(
        orig,
        binding(&prepare_installed_source(sel.clone(), rev_specs).unwrap())
    );
    let rev_before = program::catalog_revision();
    write_desktop_entry(root.path(), "Org.Unrelated", "Other", "/usr/bin/true", "");
    publish_catalog(&held, root.path());
    assert_ne!(rev_before, program::catalog_revision());
    let repub = program::cached_entry_source(DESKTOP_ID).unwrap();
    assert_eq!(
        orig,
        binding(&prepare_installed_source(repub, specs.clone()).unwrap())
    );

    // Spec mutations, native path/revision sensitivity, and fail-closed bounds checks on original file.
    let mut mutated = specs.clone();
    mutated[0].arguments.push(ApplicationValue::Literal {
        text: "--cur".into(),
    });
    let cur = prepare_installed_source(sel.clone(), mutated).unwrap();
    assert!(!cur.current_source().accepts_retained_binding(&orig));
    assert_ne!(
        orig,
        binding(&prepare_installed_source(sel.clone(), vec![specs[0].clone()]).unwrap())
    );

    let ExpectedImage::System {
        executable,
        revision: Some(revision),
    } = &first.declaration().expected
    else {
        panic!()
    };
    assert_eq!(
        (Path::new(executable), revision),
        (
            std::fs::canonicalize("/usr/bin/true").unwrap().as_path(),
            first.native().revision()
        )
    );
    let mut sorted = specs.clone();
    sorted.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    let json = bounded_json(&sorted).unwrap();
    let fp = recipe_fingerprint(first.selected(), first.declaration(), &json).unwrap();
    assert_eq!(fp, orig.recipe_fingerprint());
    let mut alt = first.declaration().clone();
    if let ExpectedImage::System { executable, .. } = &mut alt.expected {
        executable.push_str("-other");
    }
    assert_ne!(
        fp,
        recipe_fingerprint(first.selected(), &alt, &json).unwrap()
    );

    let mut foreign = specs.clone();
    foreign[0].id = "foreign".into();
    let mut rel = specs.clone();
    rel[0].source = ApplicationSource::System {
        executable: "relative".into(),
    };
    let mut oversized = vec![specs[0].clone()];
    for i in 0..64 {
        oversized[0].environment.insert(
            format!("R_{i}"),
            ApplicationValue::Literal {
                text: "x".repeat(4096),
            },
        );
    }
    for bad in [vec![], vec![specs[0].clone(); 2], foreign, rel, oversized] {
        assert!(prepare_installed_source(sel.clone(), bad).is_err());
    }
    let mut bytes = BoundedBytes::default();
    assert!(
        bytes.write(&vec![0; MAX_FINGERPRINT_BYTES]).unwrap() == MAX_FINGERPRINT_BYTES
            && bytes.write(&[0]).is_err()
    );

    // Tracks raw file comments, exec/DBus edits, and installation root.
    let raw = prepare(&held, root.path(), "/usr/bin/true %U", "# comment\n");
    assert_ne!(orig, binding(&raw));
    assert!(!raw.current_source().accepts_retained_binding(&orig));
    assert!(raw.current_source().binding(&image(&first)).is_none());
    for (exec, extra) in [
        ("/usr/bin/true --new %U", ""),
        ("/usr/bin/true %U", "DBusActivatable=true\n"),
    ] {
        assert_ne!(orig, binding(&prepare(&held, root.path(), exec, extra)));
    }
    let other_root = tempfile::tempdir().unwrap();
    assert_ne!(
        orig,
        binding(&prepare(&held, other_root.path(), "/usr/bin/true %U", ""))
    );
}

#[test]
fn installed_source_activation_recipes_and_actions() {
    let held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let exec = prepare(&held, root.path(), "/usr/bin/true", "");
    assert_eq!(exec.activation(None).unwrap(), InstalledActivation::Exec);
    assert!(exec
        .activation(Some(&portal_action("app.open", None)))
        .is_err());

    let dbus = prepare(
        &held,
        root.path(),
        "/usr/bin/true",
        "DBusActivatable=true\n",
    );
    assert_eq!(
        dbus.activation(None).unwrap(),
        InstalledActivation::Dbus(ActivationPayload {
            call: ActivationCall::Activate {}
        })
    );
    assert!(dbus.current_source().binding(&image(&exec)).is_none());

    let act = portal_action("app.app.open-item", Some(Value::Str(String::new())));
    let expected = ActivationPayload {
        call: ActivationCall::ActivateAction {
            action: "app.open-item".into(),
            target: act.target().cloned(),
        },
    };
    assert_eq!(
        dbus.activation(Some(&act)).unwrap(),
        InstalledActivation::Dbus(expected.clone())
    );
    assert_eq!(
        dbus_activation_payload::decode(&dbus_activation_payload::encode(&expected).unwrap())
            .unwrap(),
        expected
    );
    let oversized_action = format!(
        "app.{}",
        "a".repeat(dbus_activation_payload::MAX_ACTION_BYTES + 1)
    );
    for bad in ["app.", "app.open/item", oversized_action.as_str()] {
        assert!(dbus.activation(Some(&portal_action(bad, None))).is_err());
    }
    for name in ["open", "default", "win.open", "APP.open"] {
        assert_eq!(
            dbus.activation(Some(&portal_action(name, Some(Value::Str(String::new())))))
                .unwrap(),
            InstalledActivation::DirectedSignal
        );
    }
}
