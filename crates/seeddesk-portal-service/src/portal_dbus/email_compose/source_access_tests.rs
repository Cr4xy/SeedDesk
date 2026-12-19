use super::*;
use std::os::unix::fs::OpenOptionsExt;
use std::{fs::File, io::Read, path::Path};

fn owner() -> Owner {
    let reference =
        seeddesk_core::process_facts::reference(Path::new("/proc/self"), std::process::id())
            .unwrap()
            .unwrap();
    Owner::fixture(
        ":1.9",
        seeddesk_core::service_principal::DelegatedProcessIdentity {
            pid: reference.pid,
            start_ticks: reference.start_ticks,
        },
    )
}
#[test]
fn source_read_admission_retains_deleted_capabilities_and_refuses_unproven_opath() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("native-source");
    seeddesk_atomic_file::write(&path, b"exact source bytes").unwrap();
    let readable = File::open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let owner = owner();
    let (admission, descriptors) =
        Admission::new(&owner, None, None, vec![readable.into()]).unwrap();
    admission.revalidate(&owner).unwrap();
    let mut bytes = Vec::new();
    File::from(descriptors.into_iter().next().unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"exact source bytes");
    seeddesk_atomic_file::write(&path, b"named source bytes").unwrap();
    let opath = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(&path)
        .unwrap();
    assert!(matches!(
        Admission::new(&owner, None, None, vec![opath.into()]),
        Err(Error::Unreadable)
    ));
    // A same PID cannot attest the sending thread's read security context.
    // A different process provides no independent read admission either.
    let other = Owner::fixture(
        ":1.9",
        seeddesk_core::service_principal::DelegatedProcessIdentity {
            pid: owner.process().pid.saturating_add(1),
            start_ticks: owner.process().start_ticks,
        },
    );
    let opath = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(&path)
        .unwrap();
    assert!(Admission::new(&other, None, None, vec![opath.into()]).is_err());
}
