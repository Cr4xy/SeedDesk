//! Share answers and naming, without a share: the parts the person reads.
use super::*;

fn failure(kind: wire::FailureKind, code: Option<i32>) -> wire::Failure {
    let mut failure = wire::Failure::new(kind, "The share's own words.");
    failure.native = code.map(|code| wire::NativeFailure {
        domain: "g-io-error-quark".into(),
        code,
    });
    failure
}

#[test]
fn share_refusals_say_what_the_person_can_do() {
    use wire::FailureKind::{Cancelled, Io};
    assert!(matches!(
        explain(&failure(Io, Some(EXISTS))),
        Refused::Exists
    ));
    for (code, words) in [
        (NO_SPACE, "full"),
        (PERMISSION_DENIED, "does not allow changes"),
        (READ_ONLY, "does not allow changes"),
        (NOT_EMPTY, "not empty"),
    ] {
        let Refused::Other(text) = explain(&failure(Io, Some(code))) else {
            panic!("code {code} is not a name conflict");
        };
        assert!(text.contains(words), "{code}: {text}");
    }
    let Refused::Other(text) = explain(&failure(Cancelled, None)) else {
        panic!("cancellation is not a name conflict");
    };
    assert_eq!(text, "Copy cancelled.");
    // Another domain's code is never read as GIO's.
    let mut foreign = failure(Io, Some(EXISTS));
    foreign.native.as_mut().unwrap().domain = "g-tls-error-quark".into();
    assert!(matches!(explain(&foreign), Refused::Other(text) if text == "The share's own words."));
}

#[test]
fn a_taken_name_moves_on_to_the_copy_names_an_ordinary_copy_uses() {
    let mut tried = Vec::new();
    let (landed, name) = claim(
        Path::new("/share/folder"),
        "report.txt",
        Place::Number,
        |candidate| {
            tried.push(candidate.to_owned());
            if tried.len() < 3 {
                Err(Claim::Taken)
            } else {
                Ok(())
            }
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        tried,
        ["report.txt", "report (copy).txt", "report (copy 2).txt"]
    );
    assert_eq!(name, "report (copy 2).txt");
    assert_eq!(landed, Path::new("/share/folder/report (copy 2).txt"));
    let mut attempts = 0;
    let error = claim(Path::new("/share"), "notes", Place::Number, |_| {
        attempts += 1;
        Err(Claim::Failed("The network share is full.".into()))
    })
    .unwrap_err();
    assert_eq!(
        (attempts, error.as_str()),
        (1, "The network share is full.")
    );
    // A name that has to stay as it is goes back to whoever can be asked about it.
    for place in [Place::Free, Place::Merge] {
        let mut tried = 0;
        let taken = claim(Path::new("/share"), "notes", place, |_| {
            tried += 1;
            Err(Claim::Taken)
        });
        assert_eq!((taken, tried), (Ok(None), 1));
    }
}

#[test]
fn share_objects_are_named_inside_their_folder_and_refuse_unusable_names() {
    let mount = wire::Handle {
        service: "1".repeat(32),
        id: "2".repeat(32),
        epoch: 1,
    };
    let root = wire::ObjectRef {
        mount: mount.clone(),
        relative_path: String::new(),
    };
    assert_eq!(child(&root, "a").unwrap().relative_path, "a");
    let folder = child(&root, "a").unwrap();
    assert_eq!(child(&folder, "b c").unwrap().relative_path, "a/b c");
    for name in ["..", ".", ""] {
        assert!(child(&folder, name).is_err(), "{name:?}");
    }
    assert!(temporary_name().starts_with(".seeddesk-upload-"));
    assert_ne!(temporary_name(), temporary_name());
}
