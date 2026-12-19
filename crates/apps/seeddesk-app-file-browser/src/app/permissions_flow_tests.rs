use super::*;
use crate::test_helpers::{dir_app, run_worker_requests, Directory};
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    root: Directory,
    app: App,
}
impl Fixture {
    #[track_caller]
    fn new() -> Self {
        let (root, app) = dir_app("permissions-flow");
        Self { root, app }
    }
    #[track_caller]
    fn run_requests(&mut self) {
        for event in run_worker_requests(self.app.take_requests()) {
            self.app.worker_event(event);
        }
    }
}

#[test]
fn operation_lifecycle_permissions_inspect_and_apply_use_real_owned_worker_events() {
    let mut f = Fixture::new();
    let path = f.root.join("file");
    f.root.write("file", b"original");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(f.app.inspect_file_permissions(path.clone()));
    assert_eq!(
        f.app.file_permissions().unwrap().phase,
        PermissionPhase::Inspecting
    );
    f.run_requests();
    assert_eq!(
        f.app.file_permissions().unwrap().phase,
        PermissionPhase::Ready
    );
    assert!(f.app.file_permissions_editable());
    assert!(f.app.apply_file_permissions(0o640));
    assert!(f.app.file_operation_pending());
    assert!(!f.app.close_file_permissions());
    assert!(!f.app.request_file_close());
    f.run_requests();
    let view = f.app.file_permissions().unwrap();
    assert_eq!(view.phase, PermissionPhase::Ready);
    assert!(view.applied);
    assert_eq!(view.details().unwrap().mode & 0o777, 0o640);
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert!(f.app.file_close_receipt().is_some());
    assert!(f.app.close_file_permissions());
    assert!(f.app.request_file_close());
}

#[test]
fn operation_lifecycle_permissions_preserve_refused_draft_and_ignore_superseded_inspection() {
    let mut f = Fixture::new();
    let path = f.root.join("file");
    f.root.write("file", b"original");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(f.app.inspect_file_permissions(path.clone()));
    let old = f.app.file_permissions().unwrap().identity;
    f.app.take_requests();
    let old_selection = Selection::inspect(&path).unwrap();
    assert!(f.app.inspect_file_permissions(path.clone()));
    assert!(!f
        .app
        .permissions_inspected(old, path.clone(), Ok(old_selection)));
    f.run_requests();
    assert!(f.app.set_file_permissions_draft(0o1000));
    assert!(
        f.app.take_requests().is_empty(),
        "editing admits no worker operation"
    );
    assert!(!f.app.file_permissions().unwrap().applied);
    assert!(f.app.file_permissions().unwrap().error.is_some());
    assert!(!f.app.apply_file_permissions(0o1000));
    assert_eq!(f.app.file_permissions().unwrap().draft_mode, Some(0o1000));
    assert!(f.app.file_permissions().unwrap().error.is_some());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(f.app.apply_file_permissions(0o644));
    f.run_requests();
    let view = f.app.file_permissions().unwrap();
    assert_eq!(view.phase, PermissionPhase::Failed);
    assert_eq!(view.draft_mode, Some(0o644));
    assert!(view.error.as_ref().unwrap().contains("changed"));
    assert!(f.app.close_file_permissions());
    assert!(f.app.inspect_file_permissions(path.clone()));
    let identity = f.app.file_permissions().unwrap().identity;
    assert!(f.app.close_file_permissions());
    assert!(!f
        .app
        .permissions_inspected(identity, path.clone(), Selection::inspect(&path)));
}

#[test]
fn operation_lifecycle_permissions_inspection_send_failure_is_settled() {
    let mut f = Fixture::new();
    let path = f.root.join("file");
    assert!(f.app.inspect_file_permissions(path));
    let request = f.app.take_requests().pop().unwrap();
    assert!(f.app.worker_send_failed(&request));
    assert_eq!(
        f.app.file_permissions().unwrap().phase,
        PermissionPhase::Failed
    );
    assert!(f.app.file_permissions().unwrap().error.is_some());
    assert!(f.app.close_file_permissions());
}
