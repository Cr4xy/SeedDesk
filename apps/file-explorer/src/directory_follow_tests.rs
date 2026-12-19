use super::*;
use seeddesk_app_file_browser::shell::calloop::EventLoop;
use seeddesk_app_file_browser::test_support::Directory;
use seeddesk_app_file_browser::wait::{Forever, Shared};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Seen(Vec<(u64, WatchBatch)>);

fn seen(data: &mut Seen, generation: u64, batch: WatchBatch) {
    data.0.push((generation, batch));
}

const WITHHELD: &str = "withheld-old";

/// Whether an owner is inside the withheld arm, and whether it may leave.
static GATE: Shared<(bool, bool)> = Shared::new((false, false));

/// Excludes nothing, but keeps the owner arming [`WITHHELD`] inside that
/// call until the test lets it go: storage that stopped answering.
fn withholding(path: &Path) -> bool {
    if path.file_name().is_some_and(|name| name == WITHHELD) {
        GATE.update(|gate| gate.0 = true);
        let _ = GATE.wait_until(&Forever, |gate| gate.1);
    }
    false
}

fn nothing_excluded(_: &Path) -> bool {
    false
}

/// Turn the loop until `until` holds; the deadline only catches an owner
/// that stopped answering.
fn dispatch_until(
    event_loop: &mut EventLoop<'static, Seen>,
    data: &mut Seen,
    mut until: impl FnMut(&mut Seen) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !until(data) {
        assert!(
            Instant::now() < deadline,
            "the loop never heard what it waited for"
        );
        event_loop
            .dispatch(Some(Duration::from_millis(50)), data)
            .unwrap();
    }
}

fn take_from(data: &mut Seen, generation: u64) -> Option<WatchBatch> {
    let index = data.0.iter().position(|(from, _)| *from == generation)?;
    Some(data.0.remove(index).1)
}

#[test]
fn a_new_directory_is_followed_while_the_old_arm_is_still_withheld() {
    let scratch = Directory::new("explorer-follow-withheld");
    let old = scratch.path.join(WITHHELD);
    let new = scratch.path.join("healthy");
    std::fs::create_dir(&old).unwrap();
    std::fs::create_dir(&new).unwrap();
    let mut event_loop = EventLoop::<'static, Seen>::try_new().unwrap();
    let mut data = Seen::default();
    let mut follower = Follower::new(event_loop.handle(), withholding, seen);

    follower.follow(&old, true, false);
    {
        let deadline = Instant::now() + Duration::from_secs(60);
        let _guard = GATE
            .wait_until(
                &|| {
                    let left = deadline.saturating_duration_since(Instant::now());
                    (!left.is_zero()).then_some(left)
                },
                |gate| gate.0,
            )
            .expect("the old owner never began arming");
    }
    let withheld = follower.generation;
    assert!(!follower.active(&old));

    // Navigating on while that arm has not returned: the next directory has
    // an owner of its own, which arms and reports without waiting behind it.
    follower.follow(&new, true, false);
    let generation = follower.generation;
    assert_ne!(generation, withheld);
    dispatch_until(&mut event_loop, &mut data, |data| {
        data.0.iter().any(|(from, _)| *from == generation)
    });
    let armed = take_from(&mut data, generation).unwrap();
    assert!(
        follower.changed(generation, &armed, &new),
        "arming reads the directory once more"
    );
    assert!(follower.active(&new));

    seeddesk_atomic_file::write(new.join("made-elsewhere.txt"), "0").unwrap();
    dispatch_until(&mut event_loop, &mut data, |data| {
        data.0
            .iter()
            .any(|(from, batch)| *from == generation && !batch.changes.is_empty())
    });
    let changed = take_from(&mut data, generation).unwrap();
    assert!(follower.changed(generation, &changed, &new));

    assert!(!follower.changed(withheld, &armed, &new));
    GATE.update(|gate| gate.1 = true);
    event_loop
        .dispatch(Some(Duration::from_millis(200)), &mut data)
        .unwrap();
    assert!(
        data.0.iter().all(|(from, _)| *from == generation),
        "nothing from the abandoned owner reached the window"
    );
    assert!(follower.active(&new));
}

#[test]
fn retrying_the_same_directory_keeps_its_owner_and_its_request() {
    let scratch = Directory::new("explorer-follow-retry");
    let mut event_loop = EventLoop::<'static, Seen>::try_new().unwrap();
    let mut data = Seen::default();
    let mut follower = Follower::new(event_loop.handle(), nothing_excluded, seen);

    follower.follow(&scratch.path, true, false);
    let asked = follower.owner.as_ref().and_then(|owner| owner.watched);
    assert!(asked.is_some());
    follower.follow(&scratch.path, true, true);
    assert_eq!(
        follower.owner.as_ref().and_then(|owner| owner.watched),
        asked,
        "a pending arm is not asked for again"
    );
    let generation = follower.generation;
    dispatch_until(&mut event_loop, &mut data, |data| {
        data.0.iter().any(|(from, _)| *from == generation)
    });
    let armed = take_from(&mut data, generation).unwrap();
    follower.changed(generation, &armed, &scratch.path);
    assert!(follower.active(&scratch.path));
    follower.follow(&scratch.path, true, true);
    assert_eq!(
        follower.owner.as_ref().and_then(|owner| owner.watched),
        asked
    );
    assert_eq!(follower.generation, generation);
}

#[test]
fn a_view_that_is_no_directory_follows_nothing() {
    let scratch = Directory::new("explorer-follow-view");
    let trash = scratch.path.join("trash-view");
    let event_loop = EventLoop::<'static, Seen>::try_new().unwrap();
    let mut follower = Follower::new(event_loop.handle(), nothing_excluded, seen);
    follower.follow(&scratch.path, true, false);
    assert!(follower.owner.is_some());
    follower.follow(&trash, false, false);
    assert!(follower.owner.is_none(), "leaving drops the owner");
    follower.follow(&trash, false, true);
    assert!(follower.owner.is_none(), "a retry starts none for a view");
    assert!(!follower.active(&trash));
}
