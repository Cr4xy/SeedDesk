use crate::file_view::*;
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
};

struct Fixture {
    _root: tempfile::TempDir,
    paths: Vec<PathBuf>,
    files: Vec<File>,
    reference: Reference,
}

fn readonly(path: &Path, bytes: &[u8]) -> File {
    seeddesk_atomic_file::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
    File::open(path).unwrap()
}

fn seal(root: &Path, bytes: &[u8]) -> anyhow::Result<Reference> {
    let path = root.join("file-view.json");
    let mut file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.write_all(bytes).unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o400))
        .unwrap();
    Reference::seal(&path, &file)
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let paths = vec![
        root.path()
            .join(std::ffi::OsStr::from_bytes(b"raw\xff &%.bin")),
        root.path().join("second"),
    ];
    let files = vec![
        readonly(&paths[0], b"first\0\xff"),
        readonly(&paths[1], b"second"),
    ];
    let manifest = Manifest::capture(&paths, &files).unwrap();
    let reference = seal(root.path(), &manifest.encode().unwrap()).unwrap();
    Fixture {
        _root: root,
        paths,
        files,
        reference,
    }
}

fn contents(file: &File) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.try_clone().unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn staged_file_view_preserves_raw_paths_order_objects_and_read_access() {
    let fixture = fixture();
    let reference =
        serde_json::from_slice(&serde_json::to_vec(&fixture.reference).unwrap()).unwrap();
    let view = Verified::for_self(&reference).unwrap();
    assert_eq!(view.files().len(), 2);
    assert_eq!(contents(&view.files()[0]), b"first\0\xff");
    assert_eq!(contents(&view.files()[1]), b"second");
    drop(fixture.files);
    view.revalidate().unwrap();
    assert!(fixture.paths.iter().all(|path| path.is_file()));
}

#[test]
fn staged_file_view_refuses_replacement_mutation_and_manifest_substitution() {
    for mutation in ["replace", "metadata", "manifest", "symlink"] {
        let fixture = fixture();
        let view = Verified::for_self(&fixture.reference).unwrap();
        match mutation {
            "replace" => {
                fs::rename(&fixture.paths[0], fixture._root.path().join("old")).unwrap();
                readonly(&fixture.paths[0], b"first\0\xff");
            }
            "metadata" => {
                let modified = fixture.files[0].metadata().unwrap().modified().unwrap();
                fs::set_permissions(&fixture.paths[0], fs::Permissions::from_mode(0o600)).unwrap();
                File::options()
                    .write(true)
                    .open(&fixture.paths[0])
                    .unwrap()
                    .write_all(b"other\0\xff")
                    .unwrap();
                // This view witnesses object identity and metadata, not attachment
                // content. A same-size write can keep both timestamps on a coarse
                // filesystem; set the changed stamp instead of depending on a tick.
                let file = File::options().write(true).open(&fixture.paths[0]).unwrap();
                file.set_modified(modified + std::time::Duration::from_secs(1))
                    .unwrap();
                fs::set_permissions(&fixture.paths[0], fs::Permissions::from_mode(0o400)).unwrap();
            }
            "manifest" => {
                let path = fixture._root.path().join("file-view.json");
                let bytes = fs::read(&path).unwrap();
                fs::rename(&path, fixture._root.path().join("old-manifest")).unwrap();
                readonly(&path, &bytes);
            }
            _ => {
                fs::rename(&fixture.paths[0], fixture._root.path().join("old")).unwrap();
                std::os::unix::fs::symlink("old", &fixture.paths[0]).unwrap();
            }
        }
        assert!(view.revalidate().is_err(), "accepted {mutation}");
        assert!(
            Verified::for_self(&fixture.reference).is_err(),
            "reopened {mutation}"
        );
    }
}

#[test]
fn staged_file_view_requires_exact_process_birth_and_read_only_regular_objects() {
    assert!(uid_record_matches("Uid:\t1000\t1000\t1000\t1000\n", 1000));
    for status in [
        "",
        "Uid:\t1000\t1000\t1000\n",
        "Uid:\t1000\t0\t1000\t1000\n",
        "Uid:\t1000\t1000\t1000\t0\n",
        "Uid:\t1000\t1000\t1000\t1000\nUid: 0 0 0 0\n",
    ] {
        assert!(!uid_record_matches(status, 1000));
    }
    let fixture = fixture();
    let pid = std::process::id();
    let mut process =
        seeddesk_core::process_facts::reference(&PathBuf::from(format!("/proc/{pid}")), pid)
            .unwrap()
            .unwrap();
    process.start_ticks += 1;
    assert!(Verified::open(process, &fixture.reference).is_err());
    assert!(Manifest::capture(&[], &[]).is_err());
    assert!(Manifest::capture(&fixture.paths, &fixture.files[..1]).is_err());
    fs::set_permissions(&fixture.paths[0], fs::Permissions::from_mode(0o600)).unwrap();
    assert!(Manifest::capture(&fixture.paths, &fixture.files).is_err());
    assert!(Manifest::capture(
        &[fixture._root.path().to_owned()],
        &[File::open(fixture._root.path()).unwrap()]
    )
    .is_err());
}

#[test]
fn staged_file_view_rejects_unknown_malformed_and_oversize_metadata_without_echoing_it() {
    for bytes in [
        b"private-content".as_slice(),
        br#"{"version":2,"files":[]}"#,
        br#"{"version":1,"files":[],"private-content":"private-content"}"#,
        br#"{"version":1,"version":1,"files":[]}"#,
    ] {
        let root = tempfile::tempdir().unwrap();
        let error = seal(root.path(), bytes).err().expect("manifest refused");
        assert!(!error.to_string().contains("private-content"));
    }
    let root = tempfile::tempdir().unwrap();
    assert!(seal(root.path(), &vec![b' '; MAX_FILES * (6 * 4096 + 512) + 257]).is_err());
    let fixture = fixture();
    let mut value = serde_json::to_value(&fixture.reference).unwrap();
    value["private-content"] = "private-content".into();
    assert!(serde_json::from_value::<Reference>(value).is_err());
}
