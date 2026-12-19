use crate::session::identity::SessionIdentity;
use seeddesk::desktop_protocol::{
    ApplicationSource, GenerationManifest, RepositoryCatalog, DESKTOP_API_VERSION,
    DESKTOP_STATE_SCHEMA,
};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub(super) fn set_vm_acceptance_slot(lock: &File, slot: usize, kind: libc::c_short) -> bool {
    let request = libc::flock {
        l_type: kind,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: slot as libc::off_t,
        l_len: 1,
        l_pid: 0,
    };
    unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_OFD_SETLK, &request) == 0 }
}

pub(super) fn hold_vm_acceptance_slot(lock: &File, slot: usize) -> bool {
    set_vm_acceptance_slot(lock, slot, libc::F_WRLCK as libc::c_short)
}

pub(super) fn release_vm_acceptance_slot(lock: &File, slot: usize) -> bool {
    set_vm_acceptance_slot(lock, slot, libc::F_UNLCK as libc::c_short)
}
pub(super) fn make_fifo(path: &Path) {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

pub(super) fn test_identity() -> SessionIdentity {
    SessionIdentity {
        user: "seedtest".to_owned(),
        uid: 1000,
        gid: 1000,
        home: PathBuf::from("/home/seedtest"),
    }
}

/// Write via a child process to avoid ETXTBSY if another test thread forks while the descriptor is
/// open for writing.
pub(super) fn write_test_executable(path: &Path, contents: &str) {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let staged = path.with_file_name(format!(".{name}.staged"));
    seeddesk_test_seal::descriptors::write_executable(&staged, contents.as_bytes()).unwrap();
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(&staged, path).unwrap();
}

pub(super) fn write_test_desktop(path: &Path, marker: &str) {
    write_test_desktop_manifest(path, marker, Vec::new());
}

pub(super) fn write_test_desktop_with_app(path: &Path, marker: &str, artifact: &str) {
    write_test_desktop_manifest(
        path,
        marker,
        vec![seeddesk::desktop_protocol::ApplicationSpec {
            launcher: None,
            id: artifact.to_owned(),
            source: ApplicationSource::Bundled {
                artifact: artifact.to_owned(),
            },
            arguments: Vec::new(),
            working_directory: seeddesk::desktop_protocol::ApplicationWorkingDirectory::ProjectRoot,
            environment: BTreeMap::new(),
            display_server: seeddesk::desktop_protocol::ApplicationDisplayServer::Wayland,
            background: None,
        }],
    );
}

pub(super) fn write_test_desktop_manifest(
    path: &Path,
    marker: &str,
    applications: Vec<seeddesk::desktop_protocol::ApplicationSpec>,
) {
    write_test_desktop_with_manifest(
        path,
        marker,
        GenerationManifest {
            contract_key: seeddesk_desktop_contract::current(),
            repository_application_launcher: None,
            service_relay_launcher_artifacts: Vec::new(),
            recovery_arguments: None,
            api_version: DESKTOP_API_VERSION,
            state_schema: DESKTOP_STATE_SCHEMA,
            build_id: "test-build".to_owned(),
            policy: Default::default(),
            input_interest: Default::default(),
            repository_application_environment: BTreeMap::new(),
            applications,
        },
    );
}

pub(super) fn write_test_desktop_with_manifest_overrides(
    path: &Path,
    marker: &str,
    api_version: u32,
    state_schema: u32,
    manifest_build_id: &str,
) {
    write_test_desktop_with_manifest(
        path,
        marker,
        GenerationManifest {
            contract_key: seeddesk_desktop_contract::current(),
            repository_application_launcher: None,
            service_relay_launcher_artifacts: Vec::new(),
            recovery_arguments: None,
            api_version,
            state_schema,
            build_id: manifest_build_id.to_owned(),
            policy: Default::default(),
            input_interest: Default::default(),
            repository_application_environment: BTreeMap::new(),
            applications: Vec::new(),
        },
    );
}

pub(super) fn write_test_desktop_with_manifest(
    path: &Path,
    marker: &str,
    manifest: GenerationManifest,
) {
    let manifest = serde_json::to_string(&manifest).unwrap();
    assert!(!manifest.contains('\''));
    write_test_executable(
        path,
        &format!(
            "#!/bin/sh\n# {marker}\ncase \"$1\" in\n  --seeddesk-build-id) printf '%s\\n' 'test-build' ;;\n  --seeddesk-manifest) printf '%s\\n' '{manifest}' ;;\n  *) exit 2 ;;\nesac\n"
        ),
    );
}

pub(super) fn write_test_application(path: &Path, marker: &str) {
    write_test_executable(
        path,
        &format!(
            "#!/bin/sh\n# {marker}\ncase \"$1\" in\n  --seeddesk-build-id) printf '%s\\n' 'test-build' ;;\n  *) exit 2 ;;\nesac\n"
        ),
    );
}

pub(super) fn write_test_renderer(path: &Path, marker: &str) {
    write_test_renderer_with_build_id(path, marker, "test-build", "test-build");
}

pub(super) fn write_test_renderer_with_build_id(
    path: &Path,
    marker: &str,
    executable_build_id: &str,
    manifest_build_id: &str,
) {
    let manifest = serde_json::json!({
        "bundle_entry": seeddesk::generation_bundle::RENDERER_BUNDLE_ENTRY,
        "build_id": manifest_build_id,
        "protocol_major": seeddesk_core::renderer_protocol::RENDERER_PROTOCOL_MAJOR,
        "protocol_minor": seeddesk_core::renderer_protocol::RENDERER_PROTOCOL_MINOR,
        "max_message_bytes": seeddesk_core::renderer_protocol::MAX_RENDERER_MESSAGE_BYTES,
        "max_message_fds": seeddesk_core::renderer_protocol::MAX_RENDERER_MESSAGE_FDS,
        "scene_ring_bytes": seeddesk_core::renderer_protocol::SCENE_RING_BYTES,
    })
    .to_string();
    assert!(!manifest.contains('\''));
    write_test_executable(
        path,
        &format!(
            "#!/bin/sh\n# {marker}\ncase \"$1\" in\n  --seeddesk-build-id) printf '%s\\n' '{executable_build_id}' ;;\n  --seeddesk-manifest) printf '%s\\n' '{manifest}' ;;\n  *) exit 2 ;;\nesac\n"
        ),
    );
}

pub(super) fn write_test_catalog(
    path: &Path,
    build_id: &str,
    applications: Vec<seeddesk::desktop_protocol::RepositoryApplication>,
) {
    let catalog = serde_json::to_string(&RepositoryCatalog {
        schema: seeddesk::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: build_id.to_owned(),
        applications,
    })
    .unwrap();
    assert!(!catalog.contains('\''));
    write_test_executable(
        path,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  --seeddesk-build-id) printf '%s\\n' '{build_id}' ;;\n  --seeddesk-app-catalog) printf '%s\\n' '{catalog}' ;;\n  *) exit 2 ;;\nesac\n"
        ),
    );
}
