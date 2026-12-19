use super::*;
use crate::gate::{
    authenticate_build_broker_request, build_broker_request_for, AuthenticatedBuildRequest,
    BuildRequestKind, DiagnosticOperation, FocusedCommand,
};
use std::os::unix::fs::symlink;

fn manifest() -> DiagnosticInputs {
    DiagnosticInputs {
        schema: 1,
        files: vec![DiagnosticInputFile {
            name: "fixture.txt".to_owned(),
            source: "external/fixture.txt".to_owned(),
            size_bytes: 4,
            sha256: seeddesk_core::digest::hex(Sha256::digest(b"tiny")),
        }],
    }
}

#[test]
fn snapshots_are_sealed_and_restart_refuses_changed_sources() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("external")).unwrap();
    seeddesk_atomic_file::write(root.path().join("external/fixture.txt"), b"tiny").unwrap();
    let inputs = manifest();
    assert_eq!(
        inputs.manifest_sha256().unwrap(),
        "657ed8f8ca353a2a9ae54021a9c13e0b0f7754196e806fc743d99a3abe1d84b3"
    );
    let snapshot = inputs.snapshot(root.path()).unwrap();
    seeddesk_atomic_file::write(root.path().join("external/fixture.txt"), b"else").unwrap();
    let mut data = Vec::new();
    (&snapshot.files[0].1).read_to_end(&mut data).unwrap();
    assert_eq!(data, b"tiny");
    assert!((&snapshot.files[0].1).write_all(b"x").is_err());
    assert!(
        inputs.snapshot(root.path()).is_err(),
        "recovery cannot execute different bytes"
    );
    let credential = "0123456789abcdef0123456789abcdef";
    let command = FocusedCommand::parse("cat \"$SEEDDESK_DIAGNOSTIC_INPUTS/fixture.txt\"")
        .unwrap()
        .with_inputs(inputs)
        .unwrap();
    let request = AuthenticatedBuildRequest::focused(command);
    let wire = build_broker_request_for(credential, &request);
    assert_eq!(
        authenticate_build_broker_request(&wire, credential),
        Some(request.clone())
    );
    let diagnostic = DiagnosticOperation::new(
        BuildRequestKind::FocusedCommand,
        None,
        None,
        request.focused_command.as_ref(),
    )
    .unwrap();
    let restored: DiagnosticOperation =
        serde_json::from_slice(&serde_json::to_vec(&diagnostic).unwrap()).unwrap();
    assert_eq!(restored.request().unwrap(), request);
}

#[test]
fn refuses_symlinks_hardlinks_special_files_traversal_and_mutation() {
    let root = tempfile::tempdir().unwrap();
    let external = root.path().join("external");
    fs::create_dir(&external).unwrap();
    let source = external.join("fixture.txt");
    let outside = root.path().join("outside");
    seeddesk_atomic_file::write(&outside, b"tiny").unwrap();
    symlink(&outside, &source).unwrap();
    assert!(manifest().snapshot(root.path()).is_err());
    fs::remove_file(&source).unwrap();
    fs::hard_link(&outside, &source).unwrap();
    assert!(manifest().snapshot(root.path()).is_err());
    fs::remove_file(&source).unwrap();
    let name = CString::new(source.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(
        manifest().snapshot(root.path()).is_err(),
        "FIFO must fail before reading"
    );
    fs::remove_file(&source).unwrap();
    seeddesk_atomic_file::write(&source, b"tiny").unwrap();
    assert!(
        read_below_observed(root.path(), "external/fixture.txt", 4, || {
            // atomic-write: exempt this observation must mutate the open inode.
            OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&source)
                .unwrap()
                .write_all(b"longer")
                .unwrap();
        })
        .is_err()
    );
    assert!(
        read_below_observed(root.path(), "external/fixture.txt", 8, || {
            fs::remove_file(&source).unwrap();
            seeddesk_atomic_file::write(&source, b"longer").unwrap();
        })
        .is_err()
    );
    for bad in [
        "../outside",
        "/etc/passwd",
        "external/../outside",
        "external//fixture.txt",
        "external/./fixture.txt",
    ] {
        let mut inputs = manifest();
        inputs.files[0].source = bad.to_owned();
        assert!(inputs.validate().is_err(), "{bad}");
    }
    fs::remove_file(&source).unwrap();
    fs::remove_dir(&external).unwrap();
    symlink(root.path(), &external).unwrap();
    assert!(
        manifest().snapshot(root.path()).is_err(),
        "symlink parent is refused"
    );
}

#[test]
fn bounds_are_diagnostic_only_and_no_input_wire_is_unchanged() {
    for change in [0, 1, 2, 3, 4] {
        let mut inputs = manifest();
        match change {
            0 => inputs.files[0].size_bytes = MAX_BYTES + 1,
            1 => inputs.files[0].name = "manifest.json".into(),
            2 => inputs.files.push(inputs.files[0].clone()),
            3 => inputs.files[0].sha256 = "A".repeat(64),
            _ => inputs.schema = 2,
        }
        assert!(inputs.validate().is_err());
    }
    let credential = "0123456789abcdef0123456789abcdef";
    let request = AuthenticatedBuildRequest::focused(FocusedCommand::parse("true").unwrap());
    let wire = build_broker_request_for(credential, &request);
    assert_eq!(
        wire,
        format!("seeddesk-mutator-build-v2\n{credential}\nfocused_command\n\"true\"\n")
            .into_bytes()
    );
    let mut diagnostic = DiagnosticOperation::new(
        BuildRequestKind::FocusedVm(crate::gate::VmTestMode::Vkms),
        None,
        None,
        None,
    )
    .unwrap();
    diagnostic.inputs = Some(manifest());
    assert!(diagnostic.request().is_err());
    assert!(FocusedCommand::parse(&"x".repeat(4097)).is_none());
}

#[test]
fn owned_scratch_cleans_readonly_descendants_without_following_links() {
    let root = tempfile::tempdir().unwrap();
    for kind in [0x01021994, 0x858458f6, 0x65735546] {
        assert!(scratch_on(root.path(), "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", kind).is_err());
    }
    let outside = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(outside.path().join("keep"), b"owned elsewhere").unwrap();
    let scratch = scratch_on(root.path(), "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", 0xef53).unwrap();
    let path = scratch.path().to_path_buf();
    fs::create_dir(path.join("private")).unwrap();
    seeddesk_atomic_file::write(path.join("private/derived"), b"synthetic").unwrap();
    symlink(outside.path(), path.join("link")).unwrap();
    fs::set_permissions(path.join("private"), fs::Permissions::from_mode(0o000)).unwrap();
    drop(scratch);
    assert!(!path.exists());
    assert!(outside.path().join("keep").exists());
    let abandoned = scratch_on(root.path(), "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", 0xef53).unwrap();
    let abandoned_path = abandoned.path().to_path_buf();
    std::mem::forget(abandoned);
    let sibling = scratch_on(root.path(), "dddddddddddddddddddddddddddddddd", 0xef53).unwrap();
    seeddesk_atomic_file::write(sibling.path().join("keep"), b"sibling attempt").unwrap();
    reclaim_scratch(root.path(), "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee").unwrap();
    assert!(!abandoned_path.exists());
    assert!(
        sibling.path().join("keep").exists(),
        "recovery is scoped to this chat"
    );
}

#[test]
fn sandbox_exposes_readonly_inputs_and_owned_scratch() {
    let (_temporary, repository) = crate::tests_prelude::test_repository();
    let workspace = crate::ChatWorkspace::create(&repository, 91).unwrap();
    fs::create_dir(workspace.directory.join("external")).unwrap();
    seeddesk_atomic_file::write(workspace.directory.join("external/fixture.txt"), b"tiny").unwrap();
    let snapshot = manifest().snapshot(&workspace.directory).unwrap();
    let scratch = scratch_on(
        &workspace.private_state_directory,
        &workspace.identity,
        0xef53,
    )
    .unwrap();
    let code = r#"import os,pathlib,errno
p=pathlib.Path(os.environ['SEEDDESK_DIAGNOSTIC_INPUTS'])/'fixture.txt'
assert p.read_bytes()==b'tiny'
try: p.write_bytes(b'changed') # atomic-write: exempt the test must attempt an in-place write to its readonly input
except OSError as e: assert e.errno==errno.EROFS
else: raise AssertionError('input was writable')
s=pathlib.Path(os.environ['SEEDDESK_DIAGNOSTIC_SCRATCH'])
assert s.stat().st_mode & 0o777 == 0o700
target=s/'derived'
staged=target.with_name(target.name+'.new')
staged.write_text('synthetic')
staged.replace(target)
"#;
    let output = workspace
        .sandboxed_build_helper_with_inputs(
            Path::new("/usr/bin/python3"),
            &["-c".to_owned(), code.to_owned()],
            91,
            crate::BuildSandboxResources::FOCUSED_COMMAND,
            crate::BuildSandboxBindings {
                diagnostic_inputs: Some((&snapshot, scratch.path())),
                ..Default::default()
            },
        )
        .unwrap()
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(scratch.path().join("derived")).unwrap(),
        b"synthetic"
    );
    let path = scratch.path().to_path_buf();
    drop(scratch);
    assert!(!path.exists());
}
