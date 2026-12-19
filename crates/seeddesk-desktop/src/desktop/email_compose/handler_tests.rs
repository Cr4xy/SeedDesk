use super::super::super::portal_test_support::{
    manifest_spec, publish_catalog, write_desktop_entry,
};
use super::*;
use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::Path};

const ID: &str = "Org.Composer";

fn install(root: &Path, exec: &str, extra: &str) {
    write_desktop_entry(
        root,
        ID,
        "Composer",
        exec,
        &format!("MimeType=x-scheme-handler/mailto;\n{extra}"),
    );
}

fn selected(held: &program::TestCatalog, root: &Path) -> SelectedApplication {
    publish_catalog(held, root);
    program::cached_entry_source(ID).unwrap()
}

fn payload_bytes(params: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut args = Vec::new();
    for i in 0..dbus_activation_payload::MAX_PAYLOAD_ARGUMENTS {
        let key = if i == 0 {
            "dbus-activation-payload".to_owned()
        } else {
            format!("dbus-activation-payload-{i}")
        };
        if let Some(v) = params.get(&key) {
            let mut arg = format!("--activation-payload-{i}=").into_bytes();
            arg.extend_from_slice(v);
            args.push(arg);
        }
    }
    dbus_activation_payload::decode_argument_bytes(&args).unwrap()
}

fn fields() -> Fields {
    Fields {
        address: Some("First@Example.org".into()),
        addresses: vec!["Second@example.org".into(), "First@Example.org".into()],
        cc: vec!["Cc@example.org".into()],
        bcc: vec!["Bcc@example.org".into()],
        subject: Some("Quotes \" & $(subject)".into()),
        body: Some("Unicode: Grüße\n%2520; `text` & attachment=fake".into()),
    }
}

#[test]
fn compose_qualification_and_preparation_refusals() {
    let held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let v1 = "X-SeedDesk-Email=mailto-v1\n";
    let qual = |att| Candidate::qualify(selected(&held, p), att);
    for extra in [
        "",
        "X-SeedDesk-Email=unknown\n",
        "X-SeedDesk-Email=mailto-v1\nX-SeedDesk-Email=mailto-attachments-v1\n",
    ] {
        install(p, "/usr/bin/true %U", extra);
        assert!(
            qual(false).err() == Some(Refusal::Unsupported)
                && program::cached_entry_launch(ID).is_some()
        );
    }
    install(p, "/usr/bin/true %U", v1);
    let src = selected(&held, p);
    assert!(Candidate::qualify(src.clone(), false).is_ok());
    assert_eq!(
        Candidate::qualify(src, true).err(),
        Some(Refusal::AttachmentsUnsupported)
    );
    install(
        p,
        "/usr/bin/true %U",
        "X-SeedDesk-Email=mailto-attachments-v1\n",
    );
    assert!(qual(true).is_ok());

    for exec in [
        "/usr/bin/true",
        "/usr/bin/true %f",
        "/usr/bin/true prefix%u",
        "/usr/bin/true %u %U",
        "/bin/sh %U",
    ] {
        install(p, exec, v1);
        assert!(qual(false).is_err(), "{exec}");
    }
    for extra in [
        "Terminal=true\n",
        "Path=/tmp\n",
        "X-Flatpak=org.example.Composer\n",
        "ExecArg=--\n",
    ] {
        install(p, "/usr/bin/true %U", &format!("{v1}{extra}"));
        assert_eq!(qual(false).err(), Some(Refusal::Unsupported));
    }

    install(p, "/usr/bin/true %U", v1);
    let cand = qual(false).unwrap();
    let spec = manifest_spec(cand.launcher_id());
    let prep = cand.prepare(&spec).unwrap();
    install(
        p,
        "/usr/bin/true %U",
        "X-SeedDesk-Email=mailto-v1\nComment=changed\n",
    );
    assert_eq!(prep.compose(&fields(), &[]).err(), Some(Refusal::Changed));
}

#[test]
fn compose_literal_argv_dbus_transport_and_limits() {
    let held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let f = fields();
    let att = vec![program::file_uri(b"/tmp/raw\xff &%.txt")];
    for dbus in [false, true] {
        let (exec, extra) = if dbus {
            (
                "/usr/bin/true %U",
                "X-SeedDesk-Email=mailto-attachments-v1\nDBusActivatable=true\n",
            )
        } else {
            (
                "/usr/bin/true --compose %U --after",
                "X-SeedDesk-Email=mailto-attachments-v1\n",
            )
        };
        install(root.path(), exec, extra);
        let cand = Candidate::qualify(selected(&held, root.path()), true).unwrap();
        let spec = manifest_spec(cand.launcher_id());
        let prep = cand.prepare(&spec).unwrap();
        let mut env = prep.compose(&f, &att).unwrap();
        env.bind_view(None).unwrap();
        seeddesk_core::desktop_protocol::validate_launch_parameters(&spec, &env.parameters)
            .unwrap();
        let expected = f.mailto_for_transport(&att, 32 * 1024).unwrap();
        if dbus {
            assert_eq!(
                dbus_activation_payload::decode(&payload_bytes(&env.parameters))
                    .unwrap()
                    .call,
                ActivationCall::Open {
                    uris: vec![expected]
                }
            );
            assert_eq!(
                crate::application_open::Identity::decode(
                    &env.parameters[crate::application_open::PARAMETER]
                )
                .unwrap()
                .service(),
                ID
            );
        } else {
            let actual: Vec<Vec<u8>> = Payload::decode(&payload_bytes(&env.parameters))
                .unwrap()
                .arguments()
                .into_iter()
                .map(OsString::into_vec)
                .collect();
            assert_eq!(
                actual,
                vec![
                    b"--compose".to_vec(),
                    expected.into_bytes(),
                    b"--after".to_vec()
                ]
            );
            assert_eq!(env.target.declaration, *prep.native.declaration());
            assert_eq!(
                (
                    env.target.desktop_id.as_str(),
                    &env.target.recipe,
                    env.target.device,
                    env.target.inode
                ),
                (
                    ID,
                    &application_recipe_revision(&spec).unwrap(),
                    prep.native.image().device(),
                    prep.native.image().inode()
                )
            );
            assert!(!String::from_utf8(serde_json::to_vec(&env.target).unwrap())
                .unwrap()
                .contains("subject"));
        }
        let body_f = |body: String| Fields {
            body: Some(body),
            ..Default::default()
        };
        assert_eq!(
            prep.compose(&body_f("x".repeat(32 * 1024)), &att).err(),
            Some(Refusal::TransportLimit)
        );
        assert_eq!(
            prep.compose(&body_f("private\0content".into()), &[]).err(),
            Some(Refusal::Invalid(Invalid::ContentLimit))
        );
    }
}
