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

/// A folder is its own only place.
fn itself(path: &Path) -> impl FnOnce() -> Vec<PathBuf> + use<> {
    let path = path.to_owned();
    move || vec![path]
}

const FOLLOWED: Heard = Heard {
    changed: false,
    followed: true,
};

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

    assert!(follower.follow(&old, itself(&old), false));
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
    assert!(!follower.active(&old) && follower.arming());

    // Navigating on while that arm has not returned: the next directory has
    // an owner of its own, which arms and reports without waiting behind it.
    assert!(follower.follow(&new, itself(&new), false));
    let generation = follower.generation;
    assert_ne!(generation, withheld);
    dispatch_until(&mut event_loop, &mut data, |data| {
        data.0.iter().any(|(from, _)| *from == generation)
    });
    let armed = take_from(&mut data, generation).unwrap();
    assert_eq!(follower.heard(generation, &armed, &new), FOLLOWED);
    assert!(follower.active(&new) && !follower.arming());

    seeddesk_atomic_file::write(new.join("made-elsewhere.txt"), "0").unwrap();
    dispatch_until(&mut event_loop, &mut data, |data| {
        data.0
            .iter()
            .any(|(from, batch)| *from == generation && !batch.changes.is_empty())
    });
    let changed = take_from(&mut data, generation).unwrap();
    assert!(follower.heard(generation, &changed, &new).changed);

    assert_eq!(
        follower.heard(withheld, &armed, &new),
        Heard::default(),
        "an owner left behind says nothing"
    );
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
    let asked = |follower: &Follower<Seen>| {
        follower
            .owner
            .as_ref()
            .map(|owner| owner.watched.clone())
            .unwrap_or_default()
    };

    assert!(follower.follow(&scratch.path, itself(&scratch.path), false));
    let first = asked(&follower);
    assert_eq!(first.len(), 1);
    assert!(
        !follower.follow(&scratch.path, itself(&scratch.path), true),
        "a retry is no new view"
    );
    assert_eq!(
        asked(&follower),
        first,
        "a pending arm is not asked for again"
    );
    let generation = follower.generation;
    dispatch_until(&mut event_loop, &mut data, |data| {
        data.0.iter().any(|(from, _)| *from == generation)
    });
    let armed = take_from(&mut data, generation).unwrap();
    assert_eq!(follower.heard(generation, &armed, &scratch.path), FOLLOWED);
    assert!(follower.active(&scratch.path));
    follower.follow(&scratch.path, itself(&scratch.path), true);
    assert_eq!(asked(&follower), first);
    assert_eq!(follower.generation, generation);
}

#[test]
fn a_view_of_several_folders_hears_each_of_them_once_all_are_followed() {
    let scratch = Directory::new("explorer-follow-view");
    let view = PathBuf::from("trash:");
    // The second is made only later: a Trash nothing was ever put into.
    let places = [scratch.join("files"), scratch.join("later/info")];
    std::fs::create_dir(&places[0]).unwrap();
    let mut event_loop = EventLoop::<'static, Seen>::try_new().unwrap();
    let mut data = Seen::default();
    let mut follower = Follower::new(event_loop.handle(), nothing_excluded, seen);
    assert!(follower.follow(&view, || places.to_vec(), false));
    let generation = follower.generation;

    let hear = |event_loop: &mut EventLoop<'static, Seen>,
                data: &mut Seen,
                follower: &mut Follower<Seen>,
                wanted: fn(Heard) -> bool| {
        dispatch_until(event_loop, data, |data| {
            std::mem::take(&mut data.0)
                .iter()
                .any(|(from, batch)| wanted(follower.heard(*from, batch, &view)))
        });
    };
    hear(&mut event_loop, &mut data, &mut follower, |heard| {
        heard.followed
    });
    assert!(follower.active(&view));

    seeddesk_atomic_file::write(places[0].join("one"), "0").unwrap();
    hear(&mut event_loop, &mut data, &mut follower, |heard| {
        heard.changed
    });
    std::fs::create_dir_all(&places[1]).unwrap();
    hear(&mut event_loop, &mut data, &mut follower, |heard| {
        heard.changed
    });
    assert_eq!(follower.generation, generation);
}
