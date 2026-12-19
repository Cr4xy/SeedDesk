use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

/// A pretend machine inside a scratch folder: each drive is a folder the
/// mount table this test hands the memory names as mounted there.
struct Machine {
    root: PathBuf,
    home: PathBuf,
    cache: PathBuf,
    /// Each drive's top, kind, whether it is read-only, and the UUID its
    /// filesystem is found again by, if any.
    drives: Vec<(PathBuf, &'static str, bool, Option<String>)>,
    /// Counts up when what is mounted at the drives is exchanged.
    mounted: Arc<AtomicU64>,
    /// Which filesystems are mounted at the drives: every UUID ends in it.
    sticks: Arc<AtomicU64>,
}

impl Drop for Machine {
    fn drop(&mut self) {
        crate::remove_test_scratch(&self.root);
    }
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

fn day_one() -> u32 {
    1
}

fn day_two() -> u32 {
    2
}

impl Machine {
    fn new(name: &str) -> Self {
        let root = fs::canonicalize(crate::test_scratch_directory("size-memory", name))
            .expect("a scratch machine");
        let home = root.join("system/home");
        let cache = root.join("cache/folder-sizes");
        fs::create_dir_all(&home).expect("a home folder");
        let mut machine = Self {
            root,
            home,
            cache,
            drives: Vec::new(),
            mounted: Arc::default(),
            sticks: Arc::default(),
        };
        machine.drive("system", "ext4", false);
        machine
    }

    fn drive(&mut self, name: &str, kind: &'static str, read_only: bool) -> PathBuf {
        self.drive_found_by(name, kind, read_only, Some(name))
    }

    fn drive_found_by(
        &mut self,
        name: &str,
        kind: &'static str,
        read_only: bool,
        uuid: Option<&str>,
    ) -> PathBuf {
        let top = self.root.join(name);
        fs::create_dir_all(&top).expect("a drive");
        self.drives
            .push((top.clone(), kind, read_only, uuid.map(str::to_owned)));
        top
    }

    /// The file a drive's totals are kept in.
    fn kept(&self, top: &Path) -> PathBuf {
        let (.., uuid) = self
            .drives
            .iter()
            .find(|(drive, ..)| drive == top)
            .expect("a drive of this machine");
        let uuid = uuid.as_deref().expect("a drive with a UUID");
        self.cache
            .join(DRIVES)
            .join(format!("{uuid}.{}", self.sticks.load(Ordering::Relaxed)))
    }

    fn memory_on(&self, today: fn() -> u32) -> SizeMemory {
        let mut table = String::from("1 0 0:1 / / rw - ext4 root rw\n");
        for (index, (top, kind, read_only, _)) in self.drives.iter().enumerate() {
            let mode = if *read_only { "ro" } else { "rw" };
            // As on Btrfs, the device is not the one a folder there states.
            writeln!(
                table,
                "{} 1 0:{} / {} {mode} - {kind} source {mode}",
                index + 2,
                index + 4_000,
                top.display(),
            )
            .expect("a mount line");
        }
        let table = table.into_bytes();
        let tops: Vec<PathBuf> = self.drives.iter().map(|(top, ..)| top.clone()).collect();
        let uuids: Vec<(PathBuf, Option<String>)> = self
            .drives
            .iter()
            .map(|(top, .., uuid)| (top.clone(), uuid.clone()))
            .collect();
        let mounted = self.mounted.clone();
        let sticks = self.sticks.clone();
        SizeMemory::new(
            Places {
                home: Some(self.home.clone()),
                cache: Some(self.cache.clone()),
                uid: uid(),
            },
            Box::new(move || MountTable::from_bytes(&table).ok()),
            Box::new(move |path| {
                let index = tops.iter().position(|top| path.starts_with(top))?;
                Some(MountSeen {
                    id: index as u64 + 2,
                    unique: Some(mounted.load(Ordering::Relaxed)),
                })
            }),
            Box::new(move |mount| {
                let (_, uuid) = uuids.iter().find(|(top, _)| *top == mount.mount_point)?;
                Some(format!(
                    "{}.{}",
                    uuid.as_deref()?,
                    sticks.load(Ordering::Relaxed)
                ))
            }),
            today,
        )
    }

    fn memory(&self) -> SizeMemory {
        self.memory_on(day_one)
    }
}

impl SizeMemory {
    fn learn(&self, root: &Path, walk: Walk, found: &[Learned]) {
        let now = Instant::now();
        self.learned(root, walk, found, now);
        self.settle(true, now);
    }
}

fn finished(bytes: u64, items: u64) -> Walk {
    Walk::Finished { bytes, items }
}

fn folder(path: &Path) -> PathBuf {
    fs::create_dir_all(path).expect("a folder");
    path.to_path_buf()
}

fn learned(path: &Path, bytes: u64, items: u64) -> Learned {
    Learned {
        path: path.to_path_buf(),
        bytes,
        items,
    }
}

fn remembered(bytes: u64, items: u64) -> Option<Remembered> {
    Some(Remembered { bytes, items })
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("there").permissions().mode() & 0o777
}

fn on(top: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(top)
        .expect("a drive")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn another_drive_keeps_its_totals_in_a_private_file_of_its_own_in_the_cache() {
    let mut machine = Machine::new("drive-cache");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let year = folder(&photos.join("2024"));
    machine.memory().learn(
        &photos,
        finished(5_000, 1_200),
        &[learned(&year, 3_000, 1_000)],
    );

    assert_eq!(on(&usb), ["photos"], "nothing is written onto the drive");
    assert_eq!(mode(&machine.cache.join(DRIVES)), 0o700);
    assert_eq!(mode(&machine.kept(&usb)), 0o600);
    assert_eq!(
        on(&machine.cache.join(DRIVES)).len(),
        1,
        "the drive's totals and nothing else"
    );
    assert!(
        !machine.cache.join(FILE).exists(),
        "the drive's folder names are not the home drive's"
    );
    assert_eq!(
        machine
            .memory()
            .recall(&[photos.clone(), year, photos.join("2023")]),
        vec![remembered(5_000, 1_200), remembered(3_000, 1_000), None],
        "another window, or the next File Explorer, reads them back"
    );
}

#[test]
fn a_folder_below_the_count_is_not_kept_and_leaves_nothing_behind() {
    let mut machine = Machine::new("below-count");
    let usb = machine.drive("usb", "ext4", false);
    let small = folder(&usb.join("small"));
    let inner = folder(&small.join("inner"));
    let memory = machine.memory();
    memory.learn(
        &small,
        finished(10, REMEMBERED_ITEMS - 1),
        &[learned(&inner, 5, REMEMBERED_ITEMS - 2)],
    );
    assert!(!machine.cache.exists());
    assert_eq!(memory.recall(&[small, inner]), vec![None, None]);
}

#[test]
fn a_finished_walk_replaces_what_was_known_below_and_the_last_total_takes_the_folder() {
    let mut machine = Machine::new("replace");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let new = folder(&photos.join("2024"));
    let old = folder(&photos.join("2023"));
    let memory = machine.memory();
    memory.learn(
        &photos,
        finished(9_000, 2_500),
        &[learned(&new, 3_000, 1_000), learned(&old, 6_000, 1_400)],
    );
    memory.learn(
        &photos,
        finished(3_100, 1_100),
        &[learned(&new, 3_000, 1_000)],
    );
    assert_eq!(
        machine.memory().recall(&[photos.clone(), new.clone(), old]),
        vec![remembered(3_100, 1_100), remembered(3_000, 1_000), None]
    );

    fs::remove_dir_all(&photos).expect("the folder goes");
    memory.learn(&photos, Walk::Gone, &[]);
    assert_eq!(machine.memory().recall(&[photos, new]), vec![None, None]);
    assert!(
        !machine.kept(&usb).exists(),
        "a drive with nothing worth keeping has no file"
    );
}

#[test]
fn an_abandoned_walk_keeps_what_it_finished_and_forgets_nothing() {
    let mut machine = Machine::new("abandoned");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let old = folder(&photos.join("2023"));
    let new = folder(&photos.join("2024"));
    let memory = machine.memory();
    memory.learn(
        &photos,
        finished(6_100, 1_500),
        &[learned(&old, 6_000, 1_400)],
    );
    memory.learn(&photos, Walk::Abandoned, &[learned(&new, 3_000, 1_000)]);
    assert_eq!(
        machine.memory().recall(&[photos, old, new]),
        vec![
            remembered(6_100, 1_500),
            remembered(6_000, 1_400),
            remembered(3_000, 1_000)
        ]
    );
}

#[test]
fn the_home_drive_keeps_its_totals_in_the_session_cache() {
    let machine = Machine::new("home-drive");
    let projects = folder(&machine.home.join("Projects"));
    machine.memory().learn(&projects, finished(70, 4_000), &[]);
    assert_eq!(mode(&machine.cache), 0o700);
    assert_eq!(mode(&machine.cache.join(FILE)), 0o600);
    assert!(!machine.cache.join(DRIVES).exists());
    assert_eq!(on(&machine.root.join("system")), ["home"]);
    assert_eq!(
        machine.memory().recall(&[projects]),
        vec![remembered(70, 4_000)]
    );
}

#[test]
fn below_a_link_onto_another_drive_what_is_found_is_kept_on_that_drive() {
    let mut machine = Machine::new("link");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let link = machine.home.join("stick");
    std::os::unix::fs::symlink(&usb, &link).expect("a link");
    machine
        .memory()
        .learn(&link.join("photos"), finished(8, 2_000), &[]);
    assert!(
        !machine.cache.join(FILE).exists(),
        "the stick's folder names are not the home drive's"
    );
    assert!(machine.kept(&usb).is_file());
    assert_eq!(
        machine.memory().recall(&[photos, link.join("photos")]),
        vec![remembered(8, 2_000), remembered(8, 2_000)]
    );
}

#[test]
fn a_link_is_not_the_folder_it_names() {
    let mut machine = Machine::new("link-itself");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let link = machine.home.join("pictures");
    std::os::unix::fs::symlink(&photos, &link).expect("a link");
    let memory = machine.memory();
    memory.learn(&photos, finished(8, 2_000), &[]);
    assert_eq!(memory.recall(std::slice::from_ref(&link)), vec![None]);
    // A walk counts a link as the one small thing it is.
    memory.learn(&link, finished(20, 1), &[]);
    assert_eq!(memory.recall(&[photos]), vec![remembered(8, 2_000)]);
}

#[test]
fn links_in_place_of_the_cache_folder_or_a_drives_file_lead_no_write_elsewhere() {
    let mut machine = Machine::new("planted");
    let target = folder(&machine.home.join("Documents"));
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("a mode");
    let first = machine.drive("first", "ext4", false);
    let second = machine.drive("second", "vfat", false);
    let precious = target.join(machine.kept(&second).file_name().expect("a file name"));
    seeddesk_atomic_file::write(&precious, b"precious").expect("a file");

    fs::create_dir_all(&machine.cache).expect("the cache");
    std::os::unix::fs::symlink(&target, machine.cache.join(DRIVES)).expect("a planted folder");
    let memory = machine.memory();
    let photos = folder(&first.join("photos"));
    memory.learn(&photos, finished(8, 2_000), &[]);
    assert_eq!(
        memory.recall(&[photos]),
        vec![remembered(8, 2_000)],
        "still remembered while File Explorer runs"
    );

    fs::remove_file(machine.cache.join(DRIVES)).expect("the link goes");
    fs::create_dir(machine.cache.join(DRIVES)).expect("the folder");
    std::os::unix::fs::symlink(&precious, machine.kept(&second)).expect("a planted file");
    let memory = machine.memory();
    let music = folder(&second.join("music"));
    memory.learn(&music, finished(8, 2_000), &[]);
    assert_eq!(memory.recall(&[music]), vec![remembered(8, 2_000)]);

    assert_eq!(fs::read(&precious).expect("there"), b"precious");
    assert_eq!(mode(&target), 0o755);
    assert_eq!(
        on(&target),
        [precious.file_name().expect("a name").to_string_lossy()]
    );
}

#[test]
fn a_file_too_large_or_totals_no_folder_holds_are_nothing_remembered() {
    let mut machine = Machine::new("absurd");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    saved::make_directory(
        &machine.cache.join(DRIVES),
        saved::Format::unversioned(0).owner_only(),
    )
    .expect("the folder");
    let record = |bytes, items| {
        encode(&BTreeMap::from([(
            PathBuf::from("photos"),
            Record {
                bytes,
                items,
                day: 1,
            },
        )]))
    };
    let file = machine.kept(&usb);
    for bytes in [record(u64::MAX, 2_000), record(1, 1)] {
        seeddesk_atomic_file::write(&file, bytes).expect("a file");
        assert_eq!(
            machine.memory().recall(std::slice::from_ref(&photos)),
            vec![None]
        );
    }
    seeddesk_atomic_file::write(&file, record(1, 2_000)).expect("a file");
    assert_eq!(
        machine.memory().recall(std::slice::from_ref(&photos)),
        vec![remembered(1, 2_000)]
    );
    let opened = fs::OpenOptions::new().write(true).open(&file).expect("it");
    opened.set_len(LARGEST_FILE + 1).expect("a sparse file");
    assert_eq!(machine.memory().recall(&[photos]), vec![None]);
}

#[test]
fn walking_what_has_not_changed_writes_nothing() {
    let mut machine = Machine::new("unchanged");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let year = folder(&photos.join("2024"));
    let found = [learned(&year, 3_000, 1_000)];
    let memory = machine.memory();
    memory.learn(&photos, finished(5_000, 1_200), &found);
    let before = stamp(&machine.kept(&usb));
    memory.learn(&photos, finished(5_000, 1_200), &found);
    assert_eq!(stamp(&machine.kept(&usb)), before);
    memory.learn(&photos, finished(5_001, 1_200), &found);
    assert_ne!(stamp(&machine.kept(&usb)), before);
}

#[test]
fn while_folders_are_still_walked_writes_keep_apart() {
    let mut machine = Machine::new("apart");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let memory = machine.memory();
    let start = Instant::now();
    memory.learned(&photos, finished(8, 2_000), &[], start);
    let early = start + WRITES_APART - Duration::from_millis(1);
    memory.settle(false, early);
    assert!(!machine.kept(&usb).exists());
    memory.settle(false, start + WRITES_APART);
    assert!(machine.kept(&usb).is_file());

    memory.learned(&photos, finished(9, 2_000), &[], early);
    memory.settle(true, early);
    assert_eq!(
        machine.memory().recall(&[photos]),
        vec![remembered(9, 2_000)],
        "with nothing left to walk, it is written at once"
    );
}

#[test]
fn a_drive_exchanged_for_another_keeps_each_ones_totals_apart() {
    let mut machine = Machine::new("exchanged");
    let usb = machine.drive("usb", "vfat", false);
    let photos = folder(&usb.join("photos"));
    let memory = machine.memory();
    memory.learned(&photos, finished(8, 2_000), &[], Instant::now());
    let first = machine.kept(&usb);
    // Another stick is put in its place before the totals were written.
    machine.mounted.fetch_add(1, Ordering::Relaxed);
    machine.sticks.fetch_add(1, Ordering::Relaxed);
    memory.settle(true, Instant::now());
    assert!(first.is_file(), "the first stick's totals are its own");
    assert!(!machine.kept(&usb).exists());
    assert_eq!(on(&usb), ["photos"]);
    assert_eq!(memory.recall(std::slice::from_ref(&photos)), vec![None]);

    // The first stick comes back.
    machine.mounted.fetch_add(1, Ordering::Relaxed);
    machine.sticks.fetch_sub(1, Ordering::Relaxed);
    assert_eq!(memory.recall(&[photos]), vec![remembered(8, 2_000)]);
}

#[test]
fn a_real_folder_names_the_mount_the_kernel_lists_for_it() {
    let machine = Machine::new("real-mount");
    let table = MountTable::read_current().expect("the mount table");
    assert_eq!(
        mount_of(&machine.home).expect("a mount").id,
        table.mount_for(&machine.home).expect("listed").id
    );
}

#[test]
fn network_places_and_drives_without_a_uuid_are_remembered_only_while_running() {
    let mut machine = Machine::new("memory-only");
    let share = machine.drive("share", "nfs", false);
    let scratch = machine.drive("scratch", "tmpfs", false);
    let nameless = machine.drive_found_by("nameless", "ext4", false, None);
    let paths = [
        folder(&share.join("shared")),
        folder(&scratch.join("scratch")),
        folder(&nameless.join("nameless")),
    ];
    let memory = machine.memory();
    for path in &paths {
        memory.learn(path, finished(1, 1_000), &[]);
    }
    assert_eq!(memory.recall(&paths), vec![remembered(1, 1_000); 3]);
    assert!(!machine.cache.exists());
    for top in [&share, &scratch, &nameless] {
        assert_eq!(
            on(top).len(),
            1,
            "nothing is written onto {}",
            top.display()
        );
    }
    assert_eq!(
        machine.memory().recall(&paths),
        vec![None; 3],
        "nothing outlives the process"
    );
}

#[test]
fn nothing_is_written_onto_a_drive_without_owners_and_its_totals_are_found_again() {
    let mut machine = Machine::new("no-owners");
    let stick = machine.drive("stick", "vfat", false);
    let music = folder(&stick.join("music"));
    let album = folder(&music.join("album"));
    machine
        .memory()
        .learn(&music, finished(2, 1_001), &[learned(&album, 1, 1_000)]);
    assert_eq!(on(&stick), ["music"], "no hidden folder, no file");
    assert_eq!(on(&music), ["album"]);
    assert_eq!(mode(&machine.kept(&stick)), 0o600);
    assert_eq!(
        machine.memory().recall(&[music, album]),
        vec![remembered(2, 1_001), remembered(1, 1_000)],
        "the next File Explorer finds them in the cache"
    );

    let elsewhere = machine.drive_found_by("elsewhere", "vfat", false, Some("stick"));
    let again = folder(&elsewhere.join("music"));
    assert_eq!(
        machine.memory().recall(&[again]),
        vec![remembered(2, 1_001)]
    );
}

#[test]
fn a_read_only_drive_is_remembered_without_being_written_to() {
    let mut machine = Machine::new("read-only");
    let disc = machine.drive("disc", "ext4", true);
    let burned = folder(&disc.join("burned"));
    machine.memory().learn(&burned, finished(1, 1_000), &[]);
    assert_eq!(on(&disc), ["burned"]);
    assert_eq!(
        machine.memory().recall(&[burned]),
        vec![remembered(1, 1_000)]
    );
}

#[test]
fn only_the_drives_written_to_most_recently_keep_a_file() {
    let mut machine = Machine::new("many-drives");
    let tops: Vec<PathBuf> = ["a", "b", "c"]
        .into_iter()
        .map(|name| machine.drive(name, "exfat", false))
        .collect();
    let home = folder(&machine.home.join("Projects"));
    machine.memory().learn(&home, finished(1, 1_000), &[]);
    for (top, age) in tops[..2].iter().zip([20, 10]) {
        machine.memory().keeping_drives_at_most(2).learn(
            &folder(&top.join("photos")),
            finished(1, 1_000),
            &[],
        );
        // Written longer ago than the next one, whatever the clock's grain.
        fs::File::options()
            .write(true)
            .open(machine.kept(top))
            .expect("the file")
            .set_modified(SystemTime::now() - Duration::from_secs(age))
            .expect("a time");
    }
    machine.memory().keeping_drives_at_most(2).learn(
        &folder(&tops[2].join("photos")),
        finished(1, 1_000),
        &[],
    );
    assert!(!machine.kept(&tops[0]).exists(), "the oldest goes");
    assert!(machine.kept(&tops[1]).is_file() && machine.kept(&tops[2]).is_file());
    assert!(
        machine.cache.join(FILE).is_file(),
        "the home drive's file is not one of them"
    );
}

#[test]
fn a_drive_is_named_by_its_filesystems_uuid_and_the_part_of_it_mounted() {
    let machine = Machine::new("uuid");
    let uuids = folder(&machine.root.join("by-uuid"));
    let device = machine.root.join("sdb1");
    seeddesk_atomic_file::write(&device, b"").expect("a stand-in device");
    let other = machine.root.join("sdc1");
    seeddesk_atomic_file::write(&other, b"").expect("another");
    for (name, target) in [
        ("not a uuid", &device),
        ("0000-1111", &other),
        ("1234-ABCD", &device),
    ] {
        std::os::unix::fs::symlink(target, uuids.join(name)).expect("a link");
    }
    let table = format!(
        "1 0 0:1 / / rw - ext4 root rw\n\
         2 1 8:17 / /media/stick rw - vfat {device} rw\n\
         3 1 0:40 /@data /data rw - btrfs {device} rw\n\
         4 1 8:33 / /media/other rw - vfat /dev/nowhere rw\n\
         5 1 0:41 / /net rw - nfs server:/share rw\n",
        device = device.display()
    );
    let table = MountTable::from_bytes(table.as_bytes()).expect("a table");
    let name = |top: &str| drive_name(table.mount_for(Path::new(top)).expect("a mount"), &uuids);
    assert_eq!(name("/media/stick").as_deref(), Some("1234-ABCD.2f"));
    assert_eq!(
        name("/data").as_deref(),
        Some("1234-ABCD.2f4064617461"),
        "two subvolumes of one filesystem stay apart"
    );
    assert_eq!(name("/media/other"), None);
    assert_eq!(name("/net"), None);
}

#[test]
fn somewhere_on_no_known_drive_is_not_remembered() {
    let machine = Machine::new("nowhere");
    let elsewhere = folder(&machine.root.join("elsewhere"));
    let memory = machine.memory();
    memory.learn(&elsewhere, finished(1, 5_000), &[]);
    assert_eq!(memory.recall(std::slice::from_ref(&elsewhere)), vec![None]);
    assert!(!machine.cache.exists());
}

#[test]
fn two_windows_writing_one_drive_keep_each_others_totals() {
    let mut machine = Machine::new("two-windows");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    let music = folder(&usb.join("music"));
    let first = machine.memory();
    let second = machine.memory();
    first.learn(&photos, finished(1, 1_000), &[]);
    assert_eq!(second.recall(std::slice::from_ref(&music)), vec![None]);
    second.learn(&music, finished(2, 1_000), &[]);
    assert_eq!(
        first.recall(&[photos.clone(), music.clone()]),
        vec![remembered(1, 1_000), remembered(2, 1_000)],
        "the first window reads what the second wrote"
    );
    assert_eq!(
        machine.memory().recall(&[photos, music]),
        vec![remembered(1, 1_000), remembered(2, 1_000)]
    );
}

#[test]
fn a_file_that_is_not_one_of_ours_is_nothing_remembered_and_is_replaced() {
    let mut machine = Machine::new("foreign");
    let usb = machine.drive("usb", "ext4", false);
    let photos = folder(&usb.join("photos"));
    saved::make_directory(
        &machine.cache.join(DRIVES),
        saved::Format::unversioned(0).owner_only(),
    )
    .expect("the folder");
    seeddesk_atomic_file::write(machine.kept(&usb), b"something else entirely").expect("a file");
    let memory = machine.memory();
    assert_eq!(memory.recall(std::slice::from_ref(&photos)), vec![None]);
    memory.learn(&photos, finished(3, 1_000), &[]);
    assert!(fs::read(machine.kept(&usb))
        .expect("written")
        .starts_with(MAGIC));
}

#[test]
fn past_the_limit_the_deepest_of_the_oldest_totals_go_first() {
    let mut machine = Machine::new("limit");
    let usb = machine.drive("usb", "ext4", false);
    let a = folder(&usb.join("a"));
    let deep = folder(&a.join("deep"));
    let b = folder(&usb.join("b"));
    machine.memory_on(day_one).keeping_at_most(2).learn(
        &a,
        finished(2, 2_000),
        &[learned(&deep, 1, 1_000)],
    );
    machine
        .memory_on(day_two)
        .keeping_at_most(2)
        .learn(&b, finished(3, 1_000), &[]);
    assert_eq!(
        machine.memory().recall(&[a, deep, b]),
        vec![remembered(2, 2_000), None, remembered(3, 1_000)]
    );
}

#[test]
fn a_path_that_could_lead_off_the_drive_is_never_read_back() {
    let mut records = BTreeMap::new();
    let record = Record {
        bytes: 1,
        items: 1_000,
        day: 1,
    };
    records.insert(PathBuf::from("../outside"), record);
    records.insert(PathBuf::from("/absolute"), record);
    records.insert(PathBuf::from("inside"), record);
    records.insert(PathBuf::new(), record);
    let decoded = decode(&encode(&records));
    assert_eq!(
        decoded.keys().collect::<Vec<_>>(),
        vec![Path::new(""), Path::new("inside")],
        "the drive's top and what is below it, and nothing else"
    );
    assert!(decode(&encode(&records)[..MAGIC.len() + 5]).is_empty());
}
