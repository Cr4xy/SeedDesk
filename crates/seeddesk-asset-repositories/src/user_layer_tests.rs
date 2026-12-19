use super::*;
use std::{os::unix::net::UnixListener, path::Path, thread};

/// A control socket of the test's own that answers each connection with the
/// next of `answers`, and hands back every request it read.
fn serve(
    answers: Vec<serde_json::Value>,
) -> (
    tempfile::TempDir,
    PathBuf,
    thread::JoinHandle<Vec<serde_json::Value>>,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("generation-control.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).unwrap();
            requests.push(serde_json::from_slice(&request).unwrap());
            stream.write_all(answer.to_string().as_bytes()).unwrap();
            stream.shutdown(Shutdown::Both).unwrap();
        }
        requests
    });
    (directory, path, server)
}

fn ask(
    path: &Path,
    request: &serde_json::Value,
    answer_timeout: Duration,
) -> Result<Layer, LayerRefusal> {
    let stream = UnixStream::connect(path).unwrap();
    parse_answer(&exchange(
        &stream,
        request,
        Duration::from_secs(2),
        answer_timeout,
    )?)
}

fn listed(applications: serde_json::Value) -> serde_json::Value {
    json!({
        "status": "user_applications",
        "version": GENERATION_CONTROL_VERSION,
        "applications": applications,
    })
}

#[test]
fn the_layer_is_read_and_changed_over_the_control_protocol() {
    let (_directory, path, server) = serve(vec![
        listed(json!([])),
        listed(json!([
            { "id": "notes", "build_id": "1".repeat(40), "build_inputs": "a".repeat(64), "laid_over": true },
            { "id": "sketchpad", "repository": "garden", "build_id": "1".repeat(40), "build_inputs": "b".repeat(64), "laid_over": false },
        ])),
    ]);
    assert_eq!(
        ask(&path, &read_request(), READ_ANSWER_TIMEOUT).unwrap(),
        Layer::new()
    );
    let change = LayerChange {
        catalog: Some(PathBuf::from("/home/person/catalog.json")),
        applications: BTreeMap::from([
            (
                "notes".to_owned(),
                PathBuf::from("/home/person/seeddesk-app-notes"),
            ),
            (
                "sketchpad".to_owned(),
                PathBuf::from("/home/person/seeddesk-app-sketchpad"),
            ),
        ]),
        build_inputs: BTreeMap::from([
            ("notes".to_owned(), "a".repeat(64)),
            ("sketchpad".to_owned(), "b".repeat(64)),
        ]),
        removed: BTreeSet::from(["drawing".to_owned()]),
    };
    let layer = ask(&path, &change_request(&change), CHANGE_ANSWER_TIMEOUT).unwrap();
    assert_eq!(
        layer["sketchpad"],
        LayerEntry {
            repository: Some("garden".to_owned()),
            build_id: "1".repeat(40),
            build_inputs: Some("b".repeat(64)),
            offered: false,
            preview_suppressed: false,
        }
    );
    assert_eq!(layer["notes"].repository, None);
    assert!(layer["notes"].offered);
    assert!(!layer["notes"].preview_suppressed);
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0],
        json!({ "version": GENERATION_CONTROL_VERSION, "command": "user_applications" })
    );
    assert_eq!(
        requests[1],
        json!({
            "version": GENERATION_CONTROL_VERSION,
            "command": "update_user_applications",
            "catalog": "/home/person/catalog.json",
            "applications": {
                "notes": "/home/person/seeddesk-app-notes",
                "sketchpad": "/home/person/seeddesk-app-sketchpad",
            },
            "build_inputs": { "notes": "a".repeat(64), "sketchpad": "b".repeat(64) },
            "removed": ["drawing"],
        })
    );
    assert_eq!(
        change_request(&LayerChange {
            removed: BTreeSet::from(["drawing".to_owned()]),
            ..LayerChange::default()
        })["catalog"],
        serde_json::Value::Null,
        "a change that only removes names no catalog"
    );
}

#[test]
fn a_preview_suppression_keeps_the_persistent_identity_distinct_from_offered() {
    let answer = listed(json!([{
        "id": "notes", "build_id": "1".repeat(40), "build_inputs": "a".repeat(64),
        "laid_over": false, "preview_suppressed": true,
    }]));
    let layer = parse_answer(&serde_json::to_vec(&answer).unwrap()).unwrap();
    assert_eq!(layer["notes"].build_id, "1".repeat(40));
    assert_eq!(layer["notes"].build_inputs, Some("a".repeat(64)));
    assert!(!layer["notes"].offered);
    assert!(layer["notes"].preview_suppressed);
}

#[test]
fn a_peer_without_app_build_input_identity_is_refused_explicitly() {
    let old = json!({"status":"user_applications", "version":4, "applications":[{"id":"notes", "build_id":"1".repeat(40), "laid_over":true}]});
    let refused = parse_answer(old.to_string().as_bytes()).unwrap_err();
    assert!(matches!(refused, LayerRefusal::Refused(_)));
    assert!(refused.detail().contains("another version"));
}

#[test]
fn the_brokers_refusals_are_read_as_busy_beside_own_without_room_or_final() {
    let rejected = |reason: &str| {
        parse_answer(
            json!({
                "status": "rejected",
                "version": GENERATION_CONTROL_VERSION,
                "reason": reason,
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap_err()
    };
    for busy in [
        "a desktop or application-registry change is already armed or being prepared; change the user applications after it finishes",
        "a desktop generation reload superseded the prepared user application change",
        "the application-registry preparation was superseded by \"0123\"",
    ] {
        assert!(matches!(rejected(busy), LayerRefusal::Busy(_)), "{busy}");
    }
    for no_room in [
        "user application \"notes\" cannot be laid over this desktop: this desktop has no room for the whole layer: too many applications",
        "user application \"terminal\" cannot be laid over this desktop: the desktop declares an application of its own with this ID",
    ] {
        assert!(
            matches!(rejected(no_room), LayerRefusal::NoRoom(_)),
            "{no_room}"
        );
    }
    let beside_own = "user application \"calculator\" may not stand beside SeedDesk's own applications: SeedDesk has an app of its own with the same ID, which an app from elsewhere may not replace\nuser application \"quiet\" may not stand beside SeedDesk's own applications: it asks to be left out of Start, search and Open with, which only SeedDesk's own programs may do";
    let refusal = rejected(beside_own);
    assert_eq!(refusal, LayerRefusal::BesideOwn(beside_own.to_owned()));
    assert_eq!(
        refused_beside_own(refusal.detail()),
        BTreeMap::from([
            (
                "calculator".to_owned(),
                "SeedDesk has an app of its own with the same ID, which an app from elsewhere may not replace".to_owned()
            ),
            (
                "quiet".to_owned(),
                "it asks to be left out of Start, search and Open with, which only SeedDesk's own programs may do".to_owned()
            ),
        ])
    );
    for unnamed in [
        "user application \"Not An ID\" may not stand beside SeedDesk's own applications: why",
        "user application \"notes\" may not stand beside SeedDesk's own applications: ",
        "may not stand beside SeedDesk's own applications: why",
    ] {
        assert!(
            matches!(rejected(unnamed), LayerRefusal::Refused(_)),
            "{unnamed}"
        );
    }
    let refused = rejected("user application \"notes\" is not installed");
    assert_eq!(
        refused,
        LayerRefusal::Refused("user application \"notes\" is not installed".to_owned())
    );
    assert_eq!(
        refused.detail(),
        "user application \"notes\" is not installed"
    );
    for unread in [
        json!({ "status": "rejected", "version": GENERATION_CONTROL_VERSION + 1, "reason": "x" }),
        json!({ "status": "identity", "version": GENERATION_CONTROL_VERSION, "build_id": "x" }),
        json!({ "status": "user_applications", "version": GENERATION_CONTROL_VERSION, "applications": [{ "id": "x" }] }),
    ] {
        assert!(
            matches!(
                parse_answer(unread.to_string().as_bytes()),
                Err(LayerRefusal::Refused(_))
            ),
            "{unread}"
        );
    }
}
