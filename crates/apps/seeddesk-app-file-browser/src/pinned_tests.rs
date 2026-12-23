use super::*;
use crate::test_helpers::Directory;
use std::os::unix::ffi::OsStringExt;
use std::sync::mpsc;

fn told() -> (Sink, mpsc::Receiver<Found>) {
    let (send, heard) = mpsc::channel();
    (Arc::new(move |found| send.send(found).is_ok()), heard)
}

#[track_caller]
fn change(store: &Store, change: Change) -> Vec<Pin> {
    let found = perform_now(Ask::Change(store.clone(), change));
    let [Found::Pins {
        pins: Ok(pins),
        own: true,
    }] = found.as_slice()
    else {
        panic!("the change was made: {found:?}");
    };
    pins.clone()
}

fn pin(paths: &[&str], at: At) -> Change {
    Change::Pin {
        paths: paths.iter().map(PathBuf::from).collect(),
        at,
    }
}

fn paths(pins: &[Pin]) -> Vec<&str> {
    pins.iter().map(|pin| pin.path.to_str().unwrap()).collect()
}

#[test]
fn pins_keep_their_names_their_order_and_what_they_are_called() {
    let home = Directory::new("pinned-changes");
    let store = Store::at(home.join("state/pinned.json"));
    assert_eq!(store.recall(), Ok(Vec::new()));
    assert!(!store.path().exists());

    let pins = change(&store, pin(&["/a", "/b", "/c", "/a"], At::Anywhere));
    assert_eq!(paths(&pins), ["/a", "/b", "/c"]);
    let [a, b, c] = [pins[0].id, pins[1].id, pins[2].id];
    let pins = change(&store, pin(&["/a"], At::Anywhere));
    assert_eq!(paths(&pins), ["/a", "/b", "/c"], "pinned already");

    // Put somewhere again, a pin moves and stays the pin it was.
    change(
        &store,
        Change::Label {
            id: c,
            label: Some("  Work ".into()),
        },
    );
    let pins = change(&store, pin(&["/c", "/d"], At::Before(b)));
    assert_eq!(paths(&pins), ["/a", "/c", "/d", "/b"]);
    assert_eq!((pins[1].id, pins[1].name()), (c, "Work".to_owned()));
    let pins = change(&store, pin(&["/a"], At::Before(a)));
    assert_eq!(paths(&pins), ["/a", "/c", "/d", "/b"], "before itself");
    let pins = change(&store, pin(&["/a"], At::End));
    assert_eq!(paths(&pins), ["/c", "/d", "/b", "/a"]);

    let pins = change(&store, Change::Move { id: a, up: true });
    assert_eq!(paths(&pins), ["/c", "/d", "/a", "/b"]);
    let pins = change(&store, Change::Move { id: c, up: true });
    assert_eq!(paths(&pins), ["/c", "/d", "/a", "/b"], "first already");
    let pins = change(&store, Change::Move { id: c, up: false });
    assert_eq!(paths(&pins), ["/d", "/c", "/a", "/b"]);

    for label in [None, Some(String::new()), Some("c".into())] {
        let pins = change(&store, Change::Label { id: c, label });
        assert_eq!(pins[1].name(), "c", "the folder's own name");
    }
    change(&store, Change::Unpin { id: c });
    let pins = change(&store, pin(&["/c"], At::Anywhere));
    assert_eq!(paths(&pins), ["/d", "/a", "/b", "/c"]);
    assert!(
        ![a, b, c].contains(&pins[3].id),
        "a pin's name is never given again"
    );
    assert_eq!(store.recall(), Ok(pins));
}

#[test]
fn windows_open_together_keep_each_other_s_pins() {
    let home = Directory::new("pinned-together");
    let file = home.join("pinned.json");
    let (first, second) = (Store::at(&file), Store::at(&file));
    let (sink, heard) = told();
    for index in 0..20 {
        for (store, name) in [(&first, "first"), (&second, "second")] {
            perform(
                Ask::Change(
                    store.clone(),
                    pin(&[&format!("/{name}/{index}")], At::Anywhere),
                ),
                &sink,
            );
        }
    }
    first.finish_for_test();
    second.finish_for_test();
    assert_eq!(heard.try_iter().count(), 40);
    let pins = first.recall().unwrap();
    assert_eq!(pins.len(), 40);
    let mut ids: Vec<_> = pins.iter().map(|pin| pin.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 40, "no two windows gave one name twice");
    let own: Vec<_> = paths(&pins)
        .into_iter()
        .filter(|path| path.starts_with("/first/"))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        own,
        (0..20).map(|i| format!("/first/{i}")).collect::<Vec<_>>(),
        "each window's own stand as it pinned them"
    );
}

#[test]
fn a_name_that_is_no_text_is_kept_byte_for_byte_and_what_is_unknown_survives() {
    let home = Directory::new("pinned-bytes");
    let store = Store::at(home.join("pinned.json"));
    let odd = PathBuf::from(std::ffi::OsString::from_vec(
        b"/odd/\xff\xfe\nname".to_vec(),
    ));
    let pins = change(
        &store,
        Change::Pin {
            paths: vec![odd.clone()],
            at: At::Anywhere,
        },
    );
    assert_eq!(pins[0].path, odd);
    assert_eq!(store.recall().unwrap()[0].path, odd);
    assert!(!pins[0].name().contains('\n'), "{}", pins[0].name());

    // Two pins named alike by hand, and fields only a newer window knows.
    home.write(
        "pinned.json",
        r#"{"schema": 1, "colour": "red", "folders": [
            {"id": 7, "path": "/a", "icon": "star"}, {"id": 7, "path": "/b"}, {"path": "/c"}]}"#,
    );
    let pins = store.recall().unwrap();
    assert_eq!(paths(&pins), ["/a", "/b", "/c"]);
    assert_eq!(pins[0].id, 7);
    assert!(pins[1].id != pins[2].id && pins[1].id > 7 && pins[2].id > 7);
    let after = change(
        &store,
        Change::Move {
            id: pins[2].id,
            up: true,
        },
    );
    assert_eq!(paths(&after), ["/a", "/c", "/b"], "as they were read");
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(store.path()).unwrap()).unwrap();
    assert_eq!(written["colour"], "red");
    assert_eq!(written["folders"][0]["icon"], "star");
}

#[test]
fn a_document_that_cannot_be_read_is_said_to_be_and_set_aside_by_the_next_change() {
    let home = Directory::new("pinned-unreadable");
    home.write("pinned.json", "not a document");
    let store = Store::at(home.join("pinned.json"));
    assert!(matches!(store.recall(), Err(Trouble::Unreadable(_))));
    assert_eq!(
        std::fs::read(store.path()).unwrap(),
        b"not a document",
        "reading changes nothing"
    );
    change(&store, pin(&["/a"], At::Anywhere));
    assert_eq!(
        std::fs::read(home.join("pinned.json.unreadable")).unwrap(),
        b"not a document"
    );

    // No folder can be made where a file stands.
    home.write("taken", "x");
    let store = Store::at(home.join("taken/pinned.json"));
    let found = perform_now(Ask::Change(store, pin(&["/a"], At::Anywhere)));
    assert!(matches!(
        found.as_slice(),
        [Found::Pins {
            pins: Err(_),
            own: true
        }]
    ));
}

#[test]
fn a_folder_that_does_not_answer_holds_up_no_other_and_is_looked_at_once_at_a_time() {
    let (entered, looking) = mpsc::channel();
    let (go_on, held) = mpsc::channel::<bool>();
    let held = Mutex::new(held);
    let probes = Probes::with(move |path| {
        if path == Path::new("/stuck") {
            entered.send(()).unwrap();
            return Ok(held.lock().unwrap().recv().unwrap());
        }
        Ok(true)
    });
    let (sink, heard) = told();
    let found = |path: &str, present| Found::Probed {
        path: path.into(),
        present: Ok(present),
    };
    probes.ask("/stuck".into(), Arc::clone(&sink));
    looking.recv().unwrap();
    probes.ask("/there".into(), Arc::clone(&sink));
    assert_eq!(heard.recv().unwrap(), found("/there", true));

    // Asked twice more while it is stuck: one more look answers both.
    probes.ask("/stuck".into(), Arc::clone(&sink));
    probes.ask("/stuck".into(), sink);
    assert!(looking.try_recv().is_err(), "no second thread waits for it");
    go_on.send(false).unwrap();
    assert_eq!(heard.recv().unwrap(), found("/stuck", false));
    looking.recv().unwrap();
    go_on.send(true).unwrap();
    for _ in 0..2 {
        assert_eq!(heard.recv().unwrap(), found("/stuck", true));
    }
}
