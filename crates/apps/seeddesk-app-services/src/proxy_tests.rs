use super::*;
use crate::test_support::Directory;

fn endpoint() -> Endpoint {
    Endpoint::parse("http://proxy.example:8080").unwrap()
}
fn manual(bypass: &str) -> Preference {
    Preference::Manual {
        http: Some(endpoint()),
        https: None,
        bypass: parse_bypass(bypass).unwrap(),
    }
}

#[test]
fn endpoints_require_an_explicit_protocol_host_port_and_no_credentials_or_payload() {
    for invalid in [
        "proxy:8080",
        "http://proxy",
        "http://proxy:0",
        "http://proxy:65536",
        "http://proxy:+80",
        "socks5://proxy:1080",
        "https://proxy:443",
        "ftp://proxy:80",
        "http://a:b@proxy:80",
        "http://@proxy:80",
        "http://proxy:80/path",
        "http://proxy:80/",
        "http://proxy:80?pac",
        "http://proxy:80#fragment",
        "http://pro%78y:80",
        "http://proxy:80\n",
        "http://::1:80",
        "http://127.1:80",
        "http://-proxy:80",
    ] {
        assert_eq!(
            Endpoint::parse(invalid),
            Err(ProxyError::Endpoint),
            "{invalid:?}"
        );
    }
    for valid in [
        "http://proxy.example:8080",
        "http://[::1]:8080",
        "http://[2001:db8::1]:443",
        "http://127.0.0.1:8080",
    ] {
        assert!(Endpoint::parse(valid).is_ok(), "{valid}");
    }
    assert_eq!(
        Endpoint::parse("http://PROXY:00080").unwrap().as_str(),
        "http://proxy:80"
    );
}

#[test]
fn bypass_has_explicit_host_suffix_and_ip_network_semantics() {
    for invalid in [
        "*",
        "a*b",
        "http://example.com",
        "host:80",
        "user@host",
        "10.0.0.0/33",
        "::/129",
        "x/2",
        "<local>",
        "foo bar",
        "example.com/path",
        "..example.com",
    ] {
        assert!(BypassRule::parse(invalid).is_err(), "{invalid}");
    }
    for (rule, yes, no) in [
        ("example.com", "EXAMPLE.COM.", "child.example.com"),
        (".example.com", "example.com", "evil-example.com"),
        (".example.com", "child.example.com", "example.com.evil"),
        ("*.example.com", "child.example.com", "example.com"),
        ("10.1.0.0/16", "10.1.255.254", "10.2.0.1"),
        ("2001:db8::/32", "[2001:db8::1]", "2001:db9::1"),
        ("0.0.0.0/0", "192.0.2.1", "::1"),
        ("::/0", "2001:db8::1", "192.0.2.1"),
        ("192.0.2.1/32", "192.0.2.1", "192.0.2.2"),
        ("::1/128", "[::1]", "::2"),
    ] {
        let rule = BypassRule::parse(rule).unwrap();
        assert!(rule.matches(yes), "{rule:?} {yes}");
        assert!(!rule.matches(no), "{rule:?} {no}");
    }
    assert_eq!(parse_bypass(" a.test,\n b.test ,,\n").unwrap().len(), 2);
}

#[test]
fn route_selection_distinguishes_environment_direct_schemes_and_loopback() {
    assert_eq!(
        Preference::Environment.select("http", "a.test"),
        Selection::Environment
    );
    assert_eq!(
        Preference::Direct.select("http", "a.test"),
        Selection::Direct
    );
    let p = manual(".internal.test");
    assert_eq!(p.select("http", "a.test"), Selection::Proxy(&endpoint()));
    assert_eq!(p.select("https", "a.test"), Selection::Direct);
    for host in [
        "internal.test",
        "a.internal.test",
        "localhost",
        "LOCALHOST.",
        "oauth.localhost",
        "127.0.0.1",
        "127.2.3.4",
        "::1",
        "[::1]",
        "[::ffff:127.0.0.1]",
    ] {
        assert_eq!(p.select("http", host), Selection::Direct, "{host}");
    }
    assert!(matches!(
        p.select("http", "localhost.example"),
        Selection::Proxy(_)
    ));
}

#[test]
fn loading_and_unchanged_saves_write_nothing_and_explicit_direct_persists_privately() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = Directory::new("proxy-store");
    let store = Store::at(dir.join("new/proxy.json"));
    let missing = store.load().unwrap();
    assert_eq!(missing.saved, None);
    assert_eq!(
        store.save(&missing, Preference::Environment),
        Ok(SaveOutcome::Unchanged)
    );
    assert!(!dir.join("new").exists());
    assert_eq!(
        store.save(&missing, Preference::Direct),
        Ok(SaveOutcome::Saved)
    );
    assert_eq!(store.load().unwrap().saved, Some(Preference::Direct));
    assert_eq!(
        std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let inode = std::fs::metadata(store.path()).unwrap().ino();
    assert_eq!(
        store.save(&store.load().unwrap(), Preference::Direct),
        Ok(SaveOutcome::Unchanged)
    );
    assert_eq!(std::fs::metadata(store.path()).unwrap().ino(), inode);
}

#[test]
fn unreadable_newer_unknown_and_credential_documents_are_never_replaced_or_moved() {
    let dir = Directory::new("proxy-refusal");
    let store = Store::at(dir.join("proxy.json"));
    for (bytes, expected) in [
        ("{ broken", ProxyError::Unreadable),
        (r#"{"schema":2,"mode":"direct"}"#, ProxyError::Newer),
        (
            r#"{"schema":1,"mode":"direct","future":true}"#,
            ProxyError::Unreadable,
        ),
        (
            r#"{"schema":1,"mode":"environment","future":true}"#,
            ProxyError::Unreadable,
        ),
        (
            r#"{"schema":1,"mode":"direct","http":"http://secret:password@proxy:80"}"#,
            ProxyError::Unreadable,
        ),
        (
            r#"{"schema":1,"mode":"manual","http":"http://proxy:80","https":null,"bypass":[],"future":true}"#,
            ProxyError::Unreadable,
        ),
        (
            r#"{"schema":1,"mode":"manual","http":"http://secret:password@proxy:80","https":null,"bypass":[]}"#,
            ProxyError::Unreadable,
        ),
        (
            r#"{"schema":1,"mode":"manual","http":null,"https":null,"bypass":[]}"#,
            ProxyError::Unreadable,
        ),
    ] {
        dir.write("proxy.json", bytes);
        assert_eq!(store.load(), Err(expected));
        assert_eq!(
            store.save(&Snapshot::default(), Preference::Direct),
            Err(expected)
        );
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), bytes);
        assert!(!dir.join("proxy.json.unreadable").exists());
        assert!(!format!("{:?}", store.load()).contains("password"));
    }
    std::fs::remove_file(store.path()).unwrap();
    std::fs::create_dir(store.path()).unwrap();
    assert_eq!(store.load(), Err(ProxyError::Unreadable));
    assert_eq!(
        store.save(&Snapshot::default(), Preference::Direct),
        Err(ProxyError::Unreadable)
    );
}

#[test]
fn stale_windows_and_busy_writers_refuse_without_losing_the_current_preference() {
    let dir = Directory::new("proxy-concurrent");
    let store = Store::at(dir.join("proxy.json"));
    let missing = store.load().unwrap();
    store.save(&missing, Preference::Direct).unwrap();
    assert_eq!(
        store.save(&missing, manual("")),
        Err(ProxyError::ChangedElsewhere)
    );
    let current = store.load().unwrap();
    let held = store.document.try_write_lock().unwrap().unwrap();
    assert_eq!(store.save(&current, manual("")), Err(ProxyError::Busy));
    assert_eq!(store.load().unwrap(), current);
    drop(held);
    assert_eq!(store.save(&current, manual("")), Ok(SaveOutcome::Saved));
    assert_eq!(store.load().unwrap().saved, Some(manual("")));
}

#[test]
fn drafts_retain_invalid_inactive_and_failed_input_until_cancel_or_successful_reload() {
    let dir = Directory::new("proxy-draft");
    let store = Store::at(dir.join("proxy.json"));
    let mut editor = ProxyPreferences::load_from(store.clone());
    assert!(!editor.is_dirty());
    assert!(!editor.can_save());
    editor.draft.mode = ProxyMode::Manual;
    editor.draft.http_proxy = "http://person:secret@proxy:80".into();
    let invalid = editor.draft.clone();
    assert_eq!(editor.validate().unwrap_err().field, Some(ProxyField::Http));
    assert_eq!(editor.save(), Err(ProxyError::Endpoint));
    assert_eq!(editor.draft, invalid);
    assert!(!store.path().exists());
    editor.draft.mode = ProxyMode::Direct;
    assert!(editor.can_save());
    assert_eq!(editor.save(), Ok(SaveOutcome::Saved));
    assert_eq!(editor.draft.http_proxy, invalid.http_proxy);
    assert!(!editor.is_dirty());
    editor.draft.mode = ProxyMode::Manual;
    editor.cancel();
    assert_eq!(editor.draft.mode, ProxyMode::Direct);
    assert_eq!(editor.draft.http_proxy, invalid.http_proxy);
    editor.draft.http_proxy = "changed".into();
    let unsaved = editor.draft.clone();
    dir.write("proxy.json", "unreadable");
    assert_eq!(editor.reload(), Err(ProxyError::Unreadable));
    assert_eq!(editor.draft, unsaved);
    assert_eq!(editor.save(), Err(ProxyError::Unreadable));
    dir.write("proxy.json", r#"{"schema":1,"mode":"environment"}"#);
    editor.reload().unwrap();
    assert_eq!(editor.draft, ProxyDraft::default());
}

#[test]
fn save_failure_retains_the_draft_and_can_be_retried() {
    let dir = Directory::new("proxy-save-failure");
    let store = Store::at(dir.join("proxy.json"));
    let mut editor = ProxyPreferences::load_from(store.clone());
    editor.draft.mode = ProxyMode::Direct;
    std::fs::create_dir(dir.join("proxy.json.write-lock")).unwrap();
    let draft = editor.draft.clone();
    assert_eq!(editor.save(), Err(ProxyError::Unwritable));
    assert_eq!(editor.draft, draft);
    assert!(editor.is_dirty());
    std::fs::remove_dir(dir.join("proxy.json.write-lock")).unwrap();
    assert_eq!(editor.save(), Ok(SaveOutcome::Saved));
    assert!(!editor.is_dirty());
}

#[test]
fn an_unopenable_preference_cannot_be_saved_over() {
    let dir = Directory::new("proxy-unopenable");
    let store = Store::at(dir.join("proxy.json"));
    dir.write("proxy.json", r#"{"schema":1,"mode":"direct"}"#);
    let _permissions = crate::test_support::Permissions::set(store.path(), 0o000);
    assert_eq!(store.load(), Err(ProxyError::Unreadable));
    assert_eq!(
        store.save(&Snapshot::default(), Preference::Environment),
        Err(ProxyError::Unreadable)
    );
}
