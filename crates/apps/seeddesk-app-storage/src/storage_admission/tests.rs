use super::*;

fn cell(id: u64) -> Cell {
    Cell::Mount {
        device: format!("8:{id}").into_bytes(),
        fs_type: b"ext4".to_vec(),
        source: format!("/dev/disk-{id}").into_bytes(),
    }
}

fn pending(owner: &Owner, priority: Priority, label: &'static str) -> Pending {
    Pending {
        owner: Arc::clone(&owner.state),
        generation: owner.generation(),
        priority,
        anchor: None,
        step: Box::new(move |_| {
            let _ = label;
            Next::Done
        }),
    }
}

fn drain(scheduler: &mut Scheduler, cell: &Cell) -> Vec<(u64, Priority)> {
    let mut started = Vec::new();
    while let Some(pending) = scheduler.next_or_retire(cell) {
        started.push((pending.owner.id, pending.priority));
    }
    started
}

#[test]
fn a_cell_runs_two_operations_and_keeps_one_newest_intent_per_owner() {
    let mut scheduler = Scheduler::default();
    let (one, two) = (Owner::new(), Owner::new());
    let stalled = cell(1);
    let (first, second) = (Owner::new(), Owner::new());
    assert!(scheduler.submit(stalled.clone(), pending(&first, Priority::Base, "a")));
    assert!(scheduler.submit(stalled.clone(), pending(&second, Priority::Base, "b")));
    assert_eq!(scheduler.active(&stalled), 2);
    let _held = (
        scheduler.next_or_retire(&stalled).unwrap(),
        scheduler.next_or_retire(&stalled).unwrap(),
    );
    // Both places are taken by calls that have not returned: these wait,
    // and the newer intent of an owner replaces its older one but never
    // another owner's.
    assert!(!scheduler.submit(stalled.clone(), pending(&one, Priority::Base, "c")));
    assert!(!scheduler.submit(stalled.clone(), pending(&two, Priority::Base, "d")));
    assert!(!scheduler.submit(stalled.clone(), pending(&one, Priority::Base, "e")));
    let waiting = scheduler.cells[&stalled]
        .queue
        .iter()
        .map(|pending| pending.owner.id)
        .collect::<Vec<_>>();
    assert_eq!(waiting, vec![two.state.id, one.state.id]);
    assert_eq!(
        scheduler.active(&stalled),
        2,
        "waiting work starts no worker"
    );
    assert!(scheduler.waiting(one.state.id, one.generation()));
    assert!(scheduler.waiting(two.state.id, two.generation()));

    let healthy = cell(2);
    assert!(scheduler.submit(healthy.clone(), pending(&two, Priority::Base, "f")));
    assert_eq!(scheduler.active(&healthy), 1);
}

#[test]
fn owners_take_turns_and_activation_goes_before_listing_before_details() {
    let mut scheduler = Scheduler::default();
    let (one, two) = (Owner::new(), Owner::new());
    let place = cell(3);
    for holder in [Owner::new(), Owner::new()] {
        scheduler.submit(place.clone(), pending(&holder, Priority::Base, "held"));
    }
    let _held = (
        scheduler.next_or_retire(&place).unwrap(),
        scheduler.next_or_retire(&place).unwrap(),
    );
    scheduler.submit(place.clone(), pending(&one, Priority::Enrichment, "detail"));
    scheduler.submit(place.clone(), pending(&one, Priority::Enrichment, "detail"));
    scheduler.submit(place.clone(), pending(&two, Priority::Base, "list"));
    scheduler.submit(place.clone(), pending(&one, Priority::Base, "list"));
    scheduler.submit(place.clone(), pending(&two, Priority::Activation, "open"));
    let (a, b) = (one.state.id, two.state.id);
    assert_eq!(
        drain(&mut scheduler, &place),
        vec![
            (b, Priority::Activation),
            (a, Priority::Base),
            (b, Priority::Base),
            (a, Priority::Enrichment),
            (a, Priority::Enrichment),
        ],
        "details are several per owner; everything else is one newest intent"
    );
}

#[test]
fn moving_on_drops_only_that_owners_waiting_intents() {
    let mut scheduler = Scheduler::default();
    let (one, two) = (Owner::new(), Owner::new());
    let place = cell(4);
    scheduler.submit(place.clone(), pending(&one, Priority::Base, "held"));
    scheduler.submit(
        place.clone(),
        pending(&Owner::new(), Priority::Base, "held"),
    );
    let held = scheduler.next_or_retire(&place).unwrap();
    let _other_held = scheduler.next_or_retire(&place).unwrap();
    scheduler.submit(place.clone(), pending(&one, Priority::Base, "old"));
    scheduler.submit(place.clone(), pending(&two, Priority::Base, "other"));
    let old_generation = one.generation();
    one.state.generation.fetch_add(1, Ordering::AcqRel);
    scheduler.forget_stale(one.state.id);
    assert!(
        !held.current(),
        "a started operation hears it is no longer wanted"
    );
    assert!(!scheduler.waiting(one.state.id, old_generation));
    let queue = &scheduler.cells[&place].queue;
    assert!(queue.iter().all(|pending| pending.owner.id == two.state.id));
}

#[test]
fn a_worker_with_nothing_left_gives_its_place_back_and_an_empty_cell_goes() {
    let mut scheduler = Scheduler::default();
    let owner = Owner::new();
    let place = cell(5);
    assert!(scheduler.submit(place.clone(), pending(&owner, Priority::Base, "only")));
    assert!(scheduler.next_or_retire(&place).is_some());
    assert!(scheduler.next_or_retire(&place).is_none());
    assert!(
        !scheduler.cells.contains_key(&place),
        "no idle worker or state remains"
    );
}

#[test]
fn a_worker_that_could_not_start_leaves_nobody_waiting_on_it() {
    let mut scheduler = Scheduler::default();
    let owner = Owner::new();
    let place = cell(6);
    let (send, receive) = std::sync::mpsc::channel::<()>();
    let mut intent = pending(&owner, Priority::Base, "never");
    intent.step = Box::new(move |_| {
        let _ = send.send(());
        Next::Done
    });
    assert!(scheduler.submit(place.clone(), intent));
    scheduler.start_failed(&place);
    assert!(!scheduler.cells.contains_key(&place));
    assert!(
        receive.recv().is_err(),
        "the intent was dropped, so its owner hears it ended unanswered"
    );
}

#[test]
fn two_held_reads_make_a_third_on_their_storage_wait_while_other_storage_runs() {
    let root = crate::test_scratch_directory("storage-admission", "held-reads");
    let held = Arc::new(Mutex::new(Vec::new()));
    let (entered, started) = std::sync::mpsc::channel();
    let mut answers = Vec::new();
    let owners = [Owner::new(), Owner::new()];
    for owner in &owners {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        held.lock().unwrap().push(release);
        let entered = entered.clone();
        answers.push(read(owner, root.clone(), move |_, _| {
            entered.send(()).unwrap();
            wait.recv().unwrap();
            "held"
        }));
    }
    started.recv().unwrap();
    started.recv().unwrap();
    let later = Owner::new();
    let third = read(&later, root.clone(), |_, _| "later");
    let (third_cell, _) = classify(&Target::Path(root.clone()));
    if third_cell != Cell::Opaque {
        assert!(later.waiting(later.generation()), "the same storage waits");
    }
    let elsewhere = Owner::new();
    let (send, other) = std::sync::mpsc::channel();
    elsewhere.submit(
        elsewhere.generation(),
        &Target::Native {
            service: "fixture".into(),
            id: "healthy".into(),
        },
        Priority::Base,
        Box::new(move |_| {
            send.send("other").unwrap();
            Next::Done
        }),
    );
    assert_eq!(other.recv().unwrap(), "other");
    for release in held.lock().unwrap().drain(..) {
        release.send(()).unwrap();
    }
    for answer in answers {
        assert_eq!(answer.recv().unwrap(), "held");
    }
    assert_eq!(
        third.recv().unwrap(),
        "later",
        "it ran once a place came free"
    );
    crate::remove_test_scratch(&root);
}

fn routed(table: &str, path: &str) -> (Cell, Option<PathBuf>) {
    let table = seeddesk_filesystem::mounts::MountTable::from_bytes(table.as_bytes()).unwrap();
    let (cell, anchor) = cell_for(Some(&table), &Target::Path(PathBuf::from(path)));
    (cell, anchor.map(|anchor| anchor.point))
}

#[test]
fn a_cell_is_the_storage_not_the_mount_id_or_where_it_is_mounted() {
    let base = "1 1 8:1 / / rw - ext4 /dev/root rw\n";
    let (stalled, point) = routed(
        &format!("{base}40 1 0:51 / /media/share rw - fuse.sshfs server:/a rw\n"),
        "/media/share/folder",
    );
    assert_eq!(point.as_deref(), Some(Path::new("/media/share")));
    // The stalled filesystem was detached; a new one mounted at the same
    // place was handed its old mount ID. Its device tells them apart.
    let (fresh, _) = routed(
        &format!("{base}40 1 0:52 / /media/share rw - fuse.sshfs server:/b rw\n"),
        "/media/share/folder",
    );
    assert_ne!(
        stalled, fresh,
        "a reused mount ID never shares a stalled cell"
    );
    // A remount keeps its device and source, and so its cell.
    let (remounted, _) = routed(
        &format!("{base}41 1 0:51 / /media/share ro - fuse.sshfs server:/a ro\n"),
        "/media/share/folder",
    );
    assert_eq!(stalled, remounted);
    // The same storage bound at a second place waits in the same cell, each
    // reached from its own mount point.
    let (bound, bound_point) = routed(
        &format!(
            "{base}40 1 0:51 / /media/share rw - fuse.sshfs server:/a rw\n\
             42 1 0:51 / /mnt/again rw - fuse.sshfs server:/a rw\n"
        ),
        "/mnt/again/folder",
    );
    assert_eq!(stalled, bound);
    assert_eq!(bound_point.as_deref(), Some(Path::new("/mnt/again")));
    // A mount stacked over another hides it: the one on top decides.
    let (stacked, _) = routed(
        &format!(
            "{base}40 1 0:51 / /media/share rw - fuse.sshfs server:/a rw\n\
             43 40 0:53 / /media/share rw - tmpfs tmpfs rw\n"
        ),
        "/media/share/folder",
    );
    assert!(matches!(&stacked, Cell::Mount { fs_type, .. } if fs_type == b"tmpfs"));
    assert_eq!(
        cell_for(None, &Target::Path(PathBuf::from("/media/share/folder"))),
        (Cell::Opaque, None)
    );
    assert_eq!(routed(base, "relative/path"), (Cell::Opaque, None));
}

#[test]
fn work_on_nothing_stored_waits_apart_from_every_drive_and_the_fallback() {
    let table = seeddesk_filesystem::mounts::MountTable::from_bytes(
        b"36 1 0:40 / / rw - ext4 /dev/root rw\n",
    )
    .unwrap();
    assert_eq!(
        cell_for(Some(&table), &Target::Memory),
        (Cell::Memory, None)
    );
    assert_ne!(cell_for(Some(&table), &Target::Memory).0, Cell::Opaque);
    assert_ne!(
        cell_for(Some(&table), &Target::Memory).0,
        cell_for(Some(&table), &Target::Path(PathBuf::from("/"))).0
    );
}

struct ClassifiedMount {
    root: PathBuf,
    anchor: Anchor,
    device: Vec<u8>,
    fs_type: Vec<u8>,
    source: Vec<u8>,
}

fn classified(name: &str) -> ClassifiedMount {
    let root = crate::test_scratch_directory("storage-admission", name);
    let (cell, anchor) = classify(&Target::Path(root.clone()));
    let (
        Cell::Mount {
            device,
            fs_type,
            source,
        },
        Some(anchor),
    ) = (cell, anchor)
    else {
        panic!("the build directory lies on a mounted filesystem");
    };
    ClassifiedMount {
        root,
        anchor,
        device,
        fs_type,
        source,
    }
}

#[test]
fn work_done_through_what_was_reached_ignores_whatever_takes_its_name_later() {
    let mount = classified("held-reach");
    let folder = mount.root.join("folder");
    std::fs::create_dir(&folder).unwrap();
    seeddesk_atomic_file::write(folder.join("checked"), b"x").unwrap();
    let Reach::Held(held) = reach_beneath(
        &mount.anchor,
        &mount.device,
        &mount.fs_type,
        &mount.source,
        &folder,
    ) else {
        panic!("a plain folder on its own mount is reached there");
    };
    std::fs::rename(&folder, mount.root.join("moved")).unwrap();
    let elsewhere = mount.root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    seeddesk_atomic_file::write(elsewhere.join("swapped"), b"y").unwrap();
    std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
    let names = std::fs::read_dir(held.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(names, vec![std::ffi::OsString::from("checked")]);
    assert!(matches!(
        reach_beneath(
            &mount.anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &folder,
        ),
        Reach::Fallback
    ));
    crate::remove_test_scratch(&mount.root);
}

#[test]
fn a_terminal_symlink_cannot_replace_the_classified_anchor_on_the_same_mount() {
    let mount = classified("anchor-terminal-link");
    let point = mount.root.join("point");
    let elsewhere = mount.root.join("elsewhere");
    std::fs::create_dir(&point).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    let anchor = Anchor {
        point: point.clone(),
        mount: mount.anchor.mount,
    };
    assert!(matches!(
        reach_beneath(
            &anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &point
        ),
        Reach::Held(_)
    ));
    let (Cell::Mount { device: other, .. }, Some(other_anchor)) =
        classify(&Target::Path(elsewhere.clone()))
    else {
        panic!("the replacement is on the fixture's mounted filesystem");
    };
    assert_eq!(
        (other_anchor.mount, other),
        (anchor.mount, mount.device.clone())
    );
    std::fs::rename(&point, mount.root.join("moved")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &point).unwrap();
    // Following this link would still pass the mount/device check and reach
    // the replacement. The anchor walk itself must refuse it.
    assert!(matches!(
        reach_beneath(
            &anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &point
        ),
        Reach::Fallback
    ));
    crate::remove_test_scratch(&mount.root);
}

#[test]
fn an_ancestor_symlink_cannot_redirect_the_classified_anchor_on_the_same_mount() {
    let mount = classified("anchor-ancestor-link");
    let parent = mount.root.join("parent");
    let elsewhere = mount.root.join("elsewhere");
    let point = parent.join("point");
    std::fs::create_dir_all(&point).unwrap();
    std::fs::create_dir_all(elsewhere.join("point")).unwrap();
    let anchor = Anchor {
        point: point.clone(),
        mount: mount.anchor.mount,
    };
    assert!(matches!(
        reach_beneath(
            &anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &point
        ),
        Reach::Held(_)
    ));
    let (Cell::Mount { device: other, .. }, Some(other_anchor)) =
        classify(&Target::Path(elsewhere.join("point")))
    else {
        panic!("the replacement is on the fixture's mounted filesystem");
    };
    assert_eq!(
        (other_anchor.mount, other),
        (anchor.mount, mount.device.clone())
    );
    std::fs::rename(&parent, mount.root.join("moved")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &parent).unwrap();
    // The final component is a plain directory on the same mount. An
    // ancestor link must be refused before that directory is entered too.
    assert!(matches!(
        reach_beneath(
            &anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &point
        ),
        Reach::Fallback
    ));
    crate::remove_test_scratch(&mount.root);
}

#[test]
fn a_mount_replaced_since_classification_is_never_reached_as_this_cells() {
    let mount = classified("replaced-mount");
    assert!(matches!(
        reach_beneath(
            &mount.anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &mount.root,
        ),
        Reach::Held(_)
    ));
    let replaced = Anchor {
        mount: mount.anchor.mount.wrapping_add(1),
        ..mount.anchor.clone()
    };
    assert!(matches!(
        reach_beneath(
            &replaced,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &mount.root,
        ),
        Reach::Fallback
    ));
    assert!(matches!(
        reach_beneath(
            &mount.anchor,
            b"0:0",
            &mount.fs_type,
            &mount.source,
            &mount.root,
        ),
        Reach::Fallback
    ));
    assert!(matches!(
        reach_beneath(
            &mount.anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            Path::new("relative"),
        ),
        Reach::Fallback
    ));
    assert!(matches!(
        reach_beneath(
            &mount.anchor,
            &mount.device,
            &mount.fs_type,
            &mount.source,
            &mount.root.join("missing"),
        ),
        Reach::Fallback
    ));
    crate::remove_test_scratch(&mount.root);
}

#[test]
fn btrfs_subvolume_st_dev_matches_its_pinned_mountinfo_superblock_only_when_unchanged() {
    let table = seeddesk_filesystem::mounts::MountTable::from_bytes(
        b"1 1 0:36 /root / rw - btrfs /dev/vda3 rw\n\
          42 1 0:36 /home /home rw - btrfs /dev/vda3 rw\n",
    )
    .unwrap();
    let anchor = Anchor {
        point: PathBuf::from("/home"),
        mount: 42,
    };
    // Btrfs reports subvolume anonymous device 0:39 from statx while mountinfo
    // carries superblock device 0:36.
    assert!(pinned_mount_matches_cell(
        &anchor,
        b"0:36",
        b"btrfs",
        b"/dev/vda3",
        0,
        39,
        || Some(table.clone()),
    ));
    // A replaced Btrfs mount with a different superblock device or source, a
    // detached mount missing from mountinfo, or a non-Btrfs mismatch is refused.
    assert!(!pinned_mount_matches_cell(
        &anchor,
        b"0:99",
        b"btrfs",
        b"/dev/vda3",
        0,
        39,
        || Some(table.clone()),
    ));
    assert!(!pinned_mount_matches_cell(
        &anchor,
        b"0:36",
        b"btrfs",
        b"/dev/sdb1",
        0,
        39,
        || Some(table.clone()),
    ));
    assert!(!pinned_mount_matches_cell(
        &anchor,
        b"0:36",
        b"btrfs",
        b"/dev/vda3",
        0,
        39,
        || None,
    ));
    assert!(!pinned_mount_matches_cell(
        &anchor,
        b"0:36",
        b"ext4",
        b"/dev/vda3",
        0,
        39,
        || Some(table.clone()),
    ));
}
