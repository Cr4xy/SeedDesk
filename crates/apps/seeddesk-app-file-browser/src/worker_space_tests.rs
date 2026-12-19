use super::*;
use crate::owned_child::{CommandSpec, OwnedChild};
use std::cell::RefCell;
use std::io::Write;
use std::process::Stdio;
use std::sync::Arc;

fn completed_report(path: &Path, stopped: Arc<crate::wait::Flag>) -> devices::Space {
    let mut command = CommandSpec::new("/usr/bin/cat").unwrap();
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = OwnedChild::spawn_stoppable(command, stopped).unwrap();
    let mut input = child.take_stdin().unwrap();
    input
        .write_all(b"1B-blocks Avail Mounted on\n1000 250 /fixture volume\n")
        .unwrap();
    // EOF lets this exact helper finish. The production reader drains its
    // pipe, waits for its reap receipt and drops it before returning Space.
    drop(input);
    devices::read_space_report(path, child).unwrap()
}

fn expected(path: &Path) -> devices::Space {
    devices::Space {
        path: path.into(),
        mount: "/fixture volume".into(),
        total: 1000,
        available: 250,
    }
}

#[test]
fn completed_space_helper_publishes_after_cleanup() {
    let request = 17;
    let path = Path::new("/measured");
    let lane = SpaceLane::default();
    assert!(lane.replace(request, path.into()));
    let events = RefCell::new(Vec::new());
    run_space(
        &lane,
        &|event| {
            events.borrow_mut().push(event);
            false
        },
        |path, stopped| {
            let space = completed_report(path, Arc::clone(&stopped));
            assert!(
                !stopped.is_raised(),
                "normal helper cleanup must not cancel the completed measurement"
            );
            Some(space)
        },
    );
    let space = Some(expected(path));
    assert_eq!(
        *events.borrow(),
        [Event::SpaceMeasured {
            request,
            path: path.into(),
            space,
        }]
    );
    let state = lane.state.lock().unwrap();
    assert!(state.active.is_none());
    assert!(state.closed);
}

#[test]
fn cancellation_after_helper_completion_still_discards_the_measurement() {
    let lane = SpaceLane::default();
    lane.replace(17, PathBuf::from("/measured"));
    let (query, stopped) = lane.next().unwrap();
    assert_eq!(
        completed_report(&query.path, Arc::clone(&stopped)),
        expected(&query.path)
    );
    assert!(!stopped.is_raised());
    // Even after the helper is reaped, the lane owns adoption until finished.
    // Cancel without closing or replacing, so only the stop token can fence
    // this otherwise current, successful measurement out of publication.
    lane.cancel();
    assert!(stopped.is_raised());
    {
        let state = lane.state.lock().unwrap();
        assert!(state.active.is_some());
        assert!(!state.closed);
        assert_eq!(state.current, query.serial);
    }
    assert!(!lane.finished(query.serial));
    assert!(lane.state.lock().unwrap().active.is_none());
}
