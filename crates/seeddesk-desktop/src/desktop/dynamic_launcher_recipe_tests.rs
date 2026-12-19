use super::super::{
    dynamic_launcher_source::ExpectedReceipt,
    portal_test_support::{
        bundled_spec, copy_native, exec_lease, exec_request, manifest_spec, prepared_receipt,
        publish_catalog_with, write_desktop_entry,
    },
    *,
};
use super::*;
use crate::dynamic_launcher::{authority::*, entry, invocation};
use seeddesk_core::desktop_protocol::ApplicationValue;
use std::{fs, os::unix::fs::symlink};

fn lit(text: &str) -> ApplicationValue {
    ApplicationValue::Literal { text: text.into() }
}
fn reg_snap(spec: ApplicationSpec) -> SourceSnapshot {
    SourceSnapshot::Registered {
        spec: Box::new(spec),
        repository: None,
        label: "Reader".into(),
    }
}
fn registered(root: &Path, args: Vec<ApplicationValue>) -> (PreparedSource, PathBuf) {
    let path = copy_native(root, "image");
    let (request, reference) = (exec_request('1'), exec_lease('1', 1));
    let receipt = prepared_receipt(&path, request, reference.clone(), "reader", 1000);
    let exp = ExpectedReceipt {
        receipt,
        request,
        reference,
    };
    (
        reg_snap(bundled_spec("reader", args))
            .prepare(Some(exp), 1)
            .unwrap(),
        path,
    )
}
fn approval(source: &PreparedSource) -> AuthorizedInstall {
    let cur = source.current_source();
    let rt = RuntimeOwner::new(
        cur.owner().clone(),
        "epoch".into(),
        ":1.2".into(),
        None,
        None,
    )
    .unwrap();
    let caller = AuthenticatedCaller::new(rt, cur.source().clone()).unwrap();
    let icon = IconRef::new("icon".into(), "1".repeat(64), 10, 1, "image/png".into()).unwrap();
    AuthorizedInstall {
        caller,
        presentation: Presentation {
            name: "Approved".into(),
            icon,
        },
        launcher_type: LauncherType::Application,
        target: None,
    }
}
fn durable(caller: &AuthenticatedCaller) -> Vec<String> {
    let id = format!("{}.shortcut.desktop", caller.runtime.owner.namespace);
    let sel = invocation::Selector::for_caller(caller, &id).unwrap();
    invocation::command(
        Path::new("/installed/account-launcher"),
        Path::new("/run/user/1/seeddesk/accepted-services"),
        &sel,
    )
    .unwrap()
}
fn bind_cmd(
    src: &PreparedSource,
    app: &AuthorizedInstall,
    cmd: &[String],
    extra: &str,
) -> std::result::Result<ValidatedEntry, PolicyRefusal> {
    let base =
        entry::parse(b"[Desktop Entry]\nType=Application\nName=App\nExec=/usr/bin/true\n").unwrap();
    let raw = base
        .with_literal_command(cmd)
        .unwrap()
        .render("App", Path::new("/icon.png"))
        .unwrap()
        + extra;
    bind(
        src,
        app,
        &entry::parse(raw.as_bytes()).unwrap(),
        &durable(&app.caller),
    )
}

#[test]
fn registered_recipe_binding_optional_slots_and_refusals() {
    let root = tempfile::tempdir().unwrap();
    let (src, path) = registered(root.path(), vec![lit("--window"), lit("space value")]);
    let mut app = approval(&src);
    let p = path.to_str().unwrap().to_owned();
    let cmd = vec![p.clone(), "--window".into(), "space value".into()];
    let bound = bind_cmd(&src, &app, &cmd, "").unwrap();
    assert_eq!(literals(bound.exec()).unwrap(), durable(&app.caller));

    for tail in [vec![], vec!["--execute", "space value"]] {
        let mut bad = vec![p.clone()];
        bad.extend(tail.into_iter().map(str::to_owned));
        assert!(matches!(
            bind_cmd(&src, &app, &bad, ""),
            Err(PolicyRefusal::RecipeMismatch)
        ));
    }
    let wrong = copy_native(root.path(), "different-inode");
    let mut changed = cmd.clone();
    changed[0] = wrong.to_str().unwrap().into();
    assert!(matches!(
        bind_cmd(&src, &app, &changed, ""),
        Err(PolicyRefusal::ExecutableChanged)
    ));
    let linked = root.path().join("same-inode");
    fs::hard_link(&path, &linked).unwrap();
    changed[0] = linked.to_str().unwrap().into();
    assert!(bind_cmd(&src, &app, &changed, "").is_ok());
    let link = root.path().join("symlink");
    symlink(&path, &link).unwrap();
    changed[0] = link.to_str().unwrap().into();
    assert!(bind_cmd(&src, &app, &changed, "").is_err());

    for extra in ["MimeType=text/plain;\n", "TryExec=/unrelated/program\n"] {
        assert!(bind_cmd(&src, &app, &cmd, extra).is_err());
    }
    let raw = format!(
        "[Desktop Entry]\nType=Application\nName=App\nExec={p} --window \"space value\" %U\n"
    );
    assert!(bind(
        &src,
        &app,
        &entry::parse(raw.as_bytes()).unwrap(),
        &durable(&app.caller)
    )
    .is_err());
    app.launcher_type = LauncherType::WebApplication;
    app.target = Some("https://example.test/".into());
    assert!(matches!(
        bind_cmd(&src, &app, &cmd, ""),
        Err(PolicyRefusal::TargetMismatch)
    ));
    app.launcher_type = LauncherType::Application;
    app.target = None;
    app.caller.source.source_revision = "other-image".into();
    assert!(matches!(
        bind_cmd(&src, &app, &cmd, ""),
        Err(PolicyRefusal::SourceChanged)
    ));

    // Optional slot omitted while unbound required slots/env are refused.
    let opt = ApplicationValue::OptionalLaunchParameter {
        name: "doc".into(),
        prefix: "--open=".into(),
        suffix: String::new(),
    };
    let (opt_src, opt_path) = registered(root.path(), vec![lit("--window"), opt]);
    assert!(supported(opt_src.snapshot()));
    let opt_app = approval(&opt_src);
    let mut opt_cmd = vec![opt_path.to_str().unwrap().into(), "--window".into()];
    assert!(bind_cmd(&opt_src, &opt_app, &opt_cmd, "").is_ok());
    opt_cmd.push("--open=unapproved".into());
    assert!(bind_cmd(&opt_src, &opt_app, &opt_cmd, "").is_err());
    let req_param = ApplicationValue::LaunchParameter {
        name: "cmd".into(),
        prefix: String::new(),
        suffix: String::new(),
    };
    for arg in [
        req_param.clone(),
        ApplicationValue::SessionHome {
            prefix: String::new(),
            suffix: String::new(),
        },
        ApplicationValue::ProjectRoot {
            prefix: String::new(),
            suffix: String::new(),
        },
    ] {
        assert!(!supported(&reg_snap(bundled_spec("reader", vec![arg]))));
    }
    let mut req_env = bundled_spec("reader", Vec::new());
    req_env.environment.insert("REQUIRED".into(), req_param);
    assert!(!supported(&reg_snap(req_env)));
}

#[test]
fn installed_publication_matches_selected_recipe_and_normalizes_only_its_head() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    write_desktop_entry(root.path(), "Org.Reader", "Reader", "true --window", "");
    publish_catalog_with(
        &catalog,
        &[root.path().to_owned()],
        &[PathBuf::from("/usr/bin")],
    );
    let snap = SourceSnapshot::Installed {
        selected: Box::new(program::cached_entry_source("Org.Reader").unwrap()),
        launcher: Box::new(manifest_spec(DESKTOP_ENTRY_APPLICATION_ID)),
    };
    assert!(supported(&snap));
    let src = snap.prepare(None, 1).unwrap();
    let app = approval(&src);
    let orig = entry::parse(
        b"[Desktop Entry]\nType=Application\nName=App\nExec=true --window\nTryExec=true\n",
    )
    .unwrap();
    assert!(bind(&src, &app, &orig, &durable(&app.caller)).is_ok());
    let abs = [
        src.native().unwrap().executable().to_str().unwrap().into(),
        "--window".into(),
    ];
    assert!(bind_cmd(&src, &app, &abs, "").is_ok());
    for bad in [
        ["/unrelated/program", "--window"],
        ["/usr/bin/true", "--command=unapproved"],
    ] {
        assert!(bind_cmd(&src, &app, &bad.map(str::to_owned), "").is_err());
    }
}
