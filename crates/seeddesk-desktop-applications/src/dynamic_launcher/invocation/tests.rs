use super::super::{
    authority::{OwnerKey, RuntimeOwner, SourceBinding},
    entry,
};
use super::*;
fn caller() -> AuthenticatedCaller {
    AuthenticatedCaller::new(
        RuntimeOwner::new(
            OwnerKey::new("registered.owner".into(), "org.example.Reader".into()).unwrap(),
            "epoch-a".into(),
            ":1.2".into(),
            None,
            None,
        )
        .unwrap(),
        SourceBinding::new("source-slot".into(), "revision".into(), "1".repeat(64)).unwrap(),
    )
    .unwrap()
}
fn selector() -> Selector {
    Selector::for_caller(&caller(), "org.example.Reader.shortcut.desktop").unwrap()
}

#[test]
fn selector_is_bounded_exact_addressing_metadata_without_runtime_authority() {
    let selector = selector();
    let encoded = selector.encode().unwrap();
    assert!(Selector::decode(encoded.as_bytes()).unwrap() == selector);
    assert_eq!(selector.namespace(), "org.example.Reader");
    assert_eq!(
        selector.desktop_file_id(),
        "org.example.Reader.shortcut.desktop"
    );
    let id = selector.as_id();
    assert_eq!(
        id.owner,
        publication::stable_owner_key(&caller().runtime.owner).unwrap()
    );
    assert_eq!(id.installation_key, "source-slot");
    let mut next = caller();
    next.runtime.bus_epoch = "epoch-b".into();
    next.runtime.unique_sender = ":1.3".into();
    assert!(Selector::for_caller(&next, selector.desktop_file_id()).unwrap() == selector);
    assert!(!encoded.contains(":1.2"));
    assert!(!encoded.contains("epoch-a"));
    assert!(!format!("{selector:?}").contains("org.example"));
}

#[test]
fn selector_rejects_traversal_foreign_namespace_malformed_and_oversized_input() {
    for file in [
        "other.shortcut.desktop",
        "org.example.Reader.desktop",
        "org.example.Reader.../file.desktop",
        "org.example.Reader.\\file.desktop",
        "org.example.Reader.a\n.desktop",
    ] {
        assert!(Selector::for_caller(&caller(), file).is_err());
    }
    let base = serde_json::to_value(selector()).unwrap();
    for (key, value) in [
        ("owner", "Z".repeat(64)),
        ("owner", "1".repeat(63)),
        ("installation", "../source".into()),
        ("namespace", "other".into()),
        ("desktop_file_id", "/tmp/a.desktop".into()),
    ] {
        let mut input = base.clone();
        input[key] = serde_json::json!(value);
        assert!(Selector::decode(&serde_json::to_vec(&input).unwrap()).is_err());
    }
    let mut input = base;
    input["command"] = serde_json::json!("arbitrary");
    assert!(Selector::decode(&serde_json::to_vec(&input).unwrap()).is_err());
    assert!(Selector::decode(&vec![b' '; MAX_SELECTOR_BYTES + 1]).is_err());
}

#[test]
fn invocation_preserves_existing_bearer_without_granting_new_launch_authority() {
    let request = Request::new(selector(), Some("valid-existing-bearer".into())).unwrap();
    let decoded = Request::decode(&request.encode().unwrap()).unwrap();
    assert!(decoded.selector == request.selector);
    assert_eq!(
        decoded.activation_token.as_deref(),
        Some("valid-existing-bearer")
    );
    for token in ["".into(), "space token".into(), "x".repeat(513)] {
        assert!(Request::new(selector(), Some(token)).is_err());
    }
    let mut wire = serde_json::to_value(request).unwrap();
    wire["version"] = serde_json::json!(2);
    assert!(Request::decode(&serde_json::to_vec(&wire).unwrap()).is_err());
    wire["version"] = serde_json::json!(1);
    wire["trusted"] = serde_json::json!(true);
    assert!(Request::decode(&serde_json::to_vec(&wire).unwrap()).is_err());
    assert!(Request::decode(&vec![b' '; MAX_REQUEST_BYTES + 1]).is_err());
}

#[test]
fn durable_helper_command_quotes_literal_selector_and_replaces_try_exec() {
    let selected = selector();
    let command = command(
        Path::new("/account path/artifact/seeddesk"),
        Path::new("/run/user/1/seeddesk/accepted-services"),
        &selected,
    )
    .unwrap();
    let input = entry::parse(b"[Desktop Entry]\nType=Application\nName=Old\nExec=/usr/bin/true %f\nTryExec=/usr/bin/true\nNoDisplay=true\n").unwrap();
    let bound = input.with_literal_command(&command).unwrap();
    assert_eq!(bound.try_exec(), Some(command[0].as_str()));
    let rendered = bound
        .render("Approved name", Path::new("/icons/owned.png"))
        .unwrap();
    assert!(rendered.contains("NoDisplay=true\n"));
    let parsed = entry::parse(rendered.as_bytes()).unwrap();
    let expanded = parsed
        .exec()
        .expand(entry::Expansion {
            name: "Approved name",
            icon_path: Path::new("/icons/owned.png"),
            desktop_file: None,
            files: &[],
            uris: &[],
        })
        .unwrap();
    assert_eq!(expanded, command);
    assert!(Selector::decode(expanded[4].as_bytes()).unwrap() == selected);
    assert!(super::command(Path::new("relative"), Path::new("/run/active"), &selected).is_err());
}

#[test]
fn literal_command_replacement_never_interprets_field_codes_or_shell_fragments() {
    let input = entry::parse(b"[Desktop Entry]\nType=Application\nName=A\nExec=/usr/bin/true %U\n")
        .unwrap();
    let command = vec![
        "/helper/program".into(),
        "percent%U".into(),
        "$(literal); not shell".into(),
        "quote\"back\\slash".into(),
        String::new(),
    ];
    let bound = input.with_literal_command(&command).unwrap();
    assert_eq!(
        bound
            .exec()
            .expand(entry::Expansion {
                name: "A",
                icon_path: Path::new("/icon.png"),
                desktop_file: None,
                files: &["unrelated"],
                uris: &["https://unrelated/"]
            })
            .unwrap(),
        command
    );
    for bad in [
        vec![],
        vec!["relative".into()],
        vec!["/helper/../other".into()],
        vec!["/helper/./other".into()],
        vec!["/helper".into(), "nul\0arg".into()],
        vec!["/helper".into(); 65],
        vec!["/helper".into(), "x".repeat(entry::MAX_ENTRY_BYTES)],
    ] {
        assert!(input.with_literal_command(&bad).is_err());
    }
    assert!(run(&[]).is_err());
    assert!(run(&[OsString::from("not json")]).is_err());
}
