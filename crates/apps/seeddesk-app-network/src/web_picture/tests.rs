use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::{
    file_name, prune, read_copy, Arrived, Config, Loader, Shown, State, Trouble, LONGEST_ADDRESS,
    MAGIC,
};
use crate::http::loopback::{Reply, Server};
use crate::http::{Client, Failure};
use crate::picture::{Picture, Unreadable};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        Self(crate::test_scratch_directory("web-picture", name))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        crate::remove_test_scratch(&self.0);
    }
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let pixels = usize::try_from(width * height).expect("a small picture");
    let rgba: Vec<u8> = [0x20, 0x80, 0xe0, 0xff].repeat(pixels);
    crate::png::encode(width, height, &rgba).expect("encode a PNG")
}

fn client() -> Client {
    Client::new("SeedDesk-Test/0")
}

fn loader(config: Config) -> (Loader, mpsc::Receiver<Arrived>) {
    let (sender, arriving) = mpsc::channel();
    let loader = Loader::spawn(config, move |arrived| sender.send(arrived).is_ok());
    (loader, arriving)
}

fn next(arriving: &mpsc::Receiver<Arrived>) -> Arrived {
    arriving
        .recv_timeout(Duration::from_secs(10))
        .expect("a picture finished")
}

fn picture(width: u32, height: u32) -> Arc<Picture> {
    let pixels = usize::try_from(width * height).expect("a small picture");
    let edge = |side: u32| i32::try_from(side).expect("a small side");
    Arc::new(Picture::new(edge(width), edge(height), vec![0xff00_0000; pixels]).expect("a picture"))
}

#[test]
fn a_picture_is_fetched_once_kept_and_said_to_have_arrived() {
    let server = Server::start(vec![
        Reply::new(200, png(4, 3)).header("Content-Type", "image/png")
    ]);
    let address = server.url("/poster.png");
    let (loader, arriving) = loader(Config::new(client()));
    assert!(matches!(loader.shown(&address), Shown::Unasked));
    loader.want([&address]);
    let arrived = next(&arriving);
    assert_eq!(arrived.address, address);
    let shown = arrived.picture.expect("the picture arrived");
    assert_eq!((shown.width(), shown.height()), (4, 3));
    let Shown::Ready(held) = loader.shown(&address) else {
        panic!("the picture is held");
    };
    assert!(
        Arc::ptr_eq(&held, &shown),
        "the same decoded picture is shown"
    );
    assert_eq!(loader.held_bytes(), 4 * 3 * 4);

    loader.want([&address]);
    loader.want_only([&address]);
    assert!(
        arriving.recv_timeout(Duration::from_millis(200)).is_err(),
        "a picture here is not fetched again"
    );
    assert_eq!(server.asked().len(), 1);
    assert_eq!(
        server.asked()[0].header("accept"),
        Some("image/*"),
        "a picture is asked for as one"
    );
}

#[test]
fn a_copy_kept_on_disk_is_shown_without_asking_anybody() {
    let scratch = Scratch::new("disk-copy");
    let server = Server::start(vec![Reply::new(200, png(2, 2))]);
    let address = server.url("/logo.png");
    {
        let (loader, arriving) = loader(Config::new(client()).cache(&scratch.0));
        loader.want([&address]);
        assert!(next(&arriving).picture.is_ok());
    }
    let name = scratch.0.join(file_name(&address));
    assert!(name.is_file(), "a copy is kept under its address's name");
    drop(server);

    let (loader, arriving) = loader(Config::new(client()).cache(&scratch.0));
    loader.want([&address]);
    let arrived = next(&arriving).picture.expect("shown from the copy");
    assert_eq!((arrived.width(), arrived.height()), (2, 2));
}

#[test]
fn a_stale_copy_is_fetched_again_and_shown_when_the_fetch_fails() {
    let scratch = Scratch::new("stale-copy");
    let server = Server::start(vec![Reply::new(200, png(3, 3)), Reply::new(503, "busy")]);
    let address = server.url("/photo.png");
    let config = Config::new(client())
        .cache(&scratch.0)
        .kept_for(Duration::from_secs(60));
    {
        let (loader, arriving) = loader(config.clone());
        loader.want([&address]);
        assert!(next(&arriving).picture.is_ok());
    }
    let copy = scratch.0.join(file_name(&address));
    let mut record = fs::read(&copy).unwrap();
    let timestamp = super::MAGIC.len() + 4 + address.len();
    // Fetched at a fixed time, a second after the epoch: older than any keeping.
    let old = Duration::from_secs(1);
    record[timestamp..timestamp + 8].copy_from_slice(&old.as_secs().to_le_bytes());
    record[timestamp + 8..timestamp + 12].copy_from_slice(&old.subsec_nanos().to_le_bytes());
    seeddesk_atomic_file::write(&copy, record).unwrap();
    let (loader, arriving) = loader(config);
    loader.want([&address]);
    let arrived = next(&arriving)
        .picture
        .expect("the stale copy, rather than nothing");
    assert_eq!((arrived.width(), arrived.height()), (3, 3));
    assert_eq!(server.asked().len(), 2, "a stale copy is asked about again");
}

#[test]
fn a_picture_that_cannot_be_fetched_is_remembered_until_asked_again() {
    let server = Server::start(vec![Reply::new(404, "gone"), Reply::new(200, png(1, 1))]);
    let address = server.url("/missing.png");
    let (loader, arriving) = loader(Config::new(client()));
    loader.want([&address]);
    let arrived = next(&arriving);
    assert_eq!(
        arrived.picture.err(),
        Some(Trouble::Fetch(Failure::Refused(404)))
    );
    assert!(matches!(loader.shown(&address), Shown::Unavailable));
    assert_eq!(
        loader.trouble(&address),
        Some(Trouble::Fetch(Failure::Refused(404)))
    );
    loader.want([&address]);
    assert!(
        arriving.recv_timeout(Duration::from_millis(200)).is_err(),
        "a refusal is not asked about on every frame"
    );
    assert_eq!(server.asked().len(), 1);

    loader.retry(None);
    loader.want([&address]);
    assert!(
        next(&arriving).picture.is_ok(),
        "asked again, and it answered"
    );
    assert_eq!(server.asked().len(), 2);
}

#[test]
fn what_is_not_a_picture_is_refused_and_never_kept() {
    let scratch = Scratch::new("not-a-picture");
    let server = Server::start(vec![Reply::new(200, "<html>a login page</html>")]);
    let address = server.url("/poster.jpg");
    let (loader, arriving) = loader(Config::new(client()).cache(&scratch.0));
    loader.want([&address]);
    assert_eq!(
        next(&arriving).picture.err(),
        Some(Trouble::Picture(Unreadable::NotAPicture))
    );
    assert!(
        fs::read_dir(&scratch.0)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "nothing is kept on disk for it"
    );
}

#[test]
fn a_picture_too_large_to_fetch_or_decode_is_refused() {
    let server = Server::start(vec![Reply::new(200, png(64, 64))]);
    let address = server.url("/huge.png");
    let (small, arriving) = loader(Config::new(client()).largest(64));
    small.want([&address]);
    assert_eq!(
        next(&arriving).picture.err(),
        Some(Trouble::Fetch(Failure::TooLarge(64)))
    );

    let (narrow, arriving) = loader(Config::new(client()).limits(crate::png::Limits {
        max_edge: 32,
        max_pixels: 1024,
    }));
    narrow.want([&address]);
    assert!(matches!(
        next(&arriving).picture.err(),
        Some(Trouble::Picture(Unreadable::TooLarge { .. }))
    ));
}

#[test]
fn every_picture_is_scaled_down_to_fit_and_none_is_enlarged() {
    let server = Server::start(vec![
        Reply::new(200, png(40, 10)),
        Reply::new(200, png(4, 2)),
    ]);
    let (loader, arriving) = loader(Config::new(client()).fit(20, 20).threads(1));
    loader.want([server.url("/wide.png")]);
    let wide = next(&arriving).picture.expect("the wide picture");
    assert_eq!((wide.width(), wide.height()), (20, 5), "its shape is kept");
    loader.want([server.url("/small.png")]);
    let small = next(&arriving).picture.expect("the small picture");
    assert_eq!((small.width(), small.height()), (4, 2));
}

#[test]
fn the_newest_pictures_asked_for_are_fetched_first_in_the_order_asked() {
    let loader = Loader::idle(Config::new(client()));
    loader.want(["a", "b"]);
    loader.want(["c", "d", "c"]);
    loader.want(["b"]);
    let mut state = loader.shared.state();
    assert_eq!(
        state.queue.iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["b", "c", "d", "a"],
        "a picture asked for again moves up with its batch"
    );
    assert_eq!(state.take().as_deref(), Some("b"));
    assert_eq!(state.take().as_deref(), Some("c"));
}

#[test]
fn a_picture_no_longer_wanted_is_not_fetched() {
    let loader = Loader::idle(Config::new(client()));
    loader.want(["row-1", "row-2", "row-3"]);
    loader.want_only(["row-3", "row-40", "row-41"]);
    let mut state = loader.shared.state();
    let mut fetched = Vec::new();
    while let Some(address) = state.take() {
        fetched.push(address);
    }
    assert_eq!(fetched, vec!["row-3", "row-40", "row-41"]);
    assert!(
        !state.pending.contains("row-1") && !state.pending.contains("row-2"),
        "and they are not counted as being asked"
    );
    drop(state);
    loader.want(["row-42"]);
    assert!(
        loader.shared.state().take().as_deref() == Some("row-42"),
        "a picture wanted later joins what is wanted"
    );
}

#[test]
fn memory_keeps_the_pictures_shown_most_recently_within_its_budget() {
    let mut state = State::default();
    let budget = 2 * 10 * 10 * 4;
    state.keep("a", picture(10, 10), budget);
    state.keep("b", picture(10, 10), budget);
    state.clock += 1;
    if let Some(held) = state.held.get_mut("a") {
        held.seen = state.clock;
    }
    state.keep("c", picture(10, 10), budget);
    let mut kept: Vec<&str> = state.held.keys().map(String::as_str).collect();
    kept.sort_unstable();
    assert_eq!(kept, vec!["a", "c"]);
    assert_eq!(state.held_bytes, budget);
    // A picture larger than the whole budget is still kept, alone: it is
    // about to be shown.
    state.keep("poster", picture(20, 20), budget);
    assert_eq!(state.held.keys().collect::<Vec<_>>(), vec!["poster"]);
}

#[test]
fn the_disk_gives_back_the_copies_used_longest_ago() {
    let scratch = Scratch::new("prune");
    // Copies are dated back from a fixed time, never the machine's.
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_268_800);
    let mut paths = Vec::new();
    for (index, age) in [300_u64, 100, 200, 400].into_iter().enumerate() {
        let path = scratch.0.join(format!("{index}.picture"));
        seeddesk_atomic_file::write(&path, [0_u8; 100]).expect("a copy");
        fs::File::options()
            .write(true)
            .open(&path)
            .expect("open it")
            .set_modified(now - Duration::from_secs(age))
            .expect("date it");
        paths.push(path);
    }
    seeddesk_atomic_file::write(scratch.0.join("notes.txt"), [0_u8; 1_000])
        .expect("something else");
    let left = prune(&scratch.0, 250, &paths[3]);
    assert_eq!(left, 200);
    let remaining: Vec<bool> = paths.iter().map(|path| path.exists()).collect();
    assert_eq!(remaining, vec![false, true, false, true]);
    assert!(
        scratch.0.join("notes.txt").exists(),
        "only copies are given back"
    );
}

#[test]
fn a_copy_is_named_the_same_way_everywhere_and_never_mistaken_for_another() {
    assert_eq!(file_name(""), "cbf29ce484222325.picture");
    assert_eq!(file_name("a"), "af63dc4c8601ec8c.picture");
    let scratch = Scratch::new("names");
    let path = scratch.0.join(file_name("https://example.org/a.png"));
    let mut copy = MAGIC.to_vec();
    let other = b"https://example.org/b.png";
    copy.extend_from_slice(&u32::try_from(other.len()).expect("short").to_le_bytes());
    copy.extend_from_slice(other);
    copy.extend_from_slice(&0_u64.to_le_bytes());
    copy.extend_from_slice(&0_u32.to_le_bytes());
    copy.extend_from_slice(b"bytes");
    seeddesk_atomic_file::write(&path, &copy).expect("a copy of another address");
    let most = 1 << 20;
    assert_eq!(read_copy(&path, "https://example.org/a.png", most), None);
    assert_eq!(
        read_copy(&path, "https://example.org/b.png", most).map(|(bytes, _)| bytes),
        Some(b"bytes".to_vec())
    );
    assert_eq!(
        read_copy(&path, "https://example.org/b.png", 8),
        None,
        "a file larger than any copy is no copy"
    );
    seeddesk_atomic_file::write(&path, b"written by somebody else").expect("a stranger");
    assert_eq!(read_copy(&path, "https://example.org/a.png", most), None);
    assert!(read_copy(Path::new("/nonexistent/copy"), "a", most).is_none());
    const {
        assert!(LONGEST_ADDRESS >= 2048, "a long address still fits");
    }
}

#[test]
fn a_picture_shown_in_text_is_loading_until_it_is_here() {
    use crate::rich_text::Shown as InText;
    assert!(matches!(Shown::Unasked.in_text(), InText::Loading));
    assert!(matches!(Shown::Loading.in_text(), InText::Loading));
    assert!(matches!(Shown::Unavailable.in_text(), InText::Unavailable));
    let ready = Shown::Ready(picture(2, 2));
    assert!(matches!(ready.in_text(), InText::Ready(_)));
    assert_eq!(ready.picture().map(Picture::width), Some(2));
}

#[test]
fn an_apps_pictures_are_kept_in_its_own_cache_directory() {
    let directory = super::cache_directory("seeddesk-fixture-app");
    if let Some(home) = crate::homes::Home::Cache.of_session() {
        assert_eq!(
            directory,
            Some(home.join("seeddesk-fixture-app").join("pictures"))
        );
    }
}

#[test]
fn disk_hits_update_lru_but_never_restart_fetch_freshness() {
    let scratch = Scratch::new("immutable-fetch-time");
    let (loader, _) = loader(
        Config::new(client())
            .cache(&scratch.0)
            .kept_for(Duration::from_secs(30 * 86400)),
    );
    let shared = &loader.shared;
    let address = "https://example.org/mutable.png";
    let file = scratch.0.join(file_name(address));
    let day = |day: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(day * 86400);
    let p = super::load_with(shared, address, || day(0), || Ok(png(1, 1))).unwrap();
    assert_eq!(p.width(), 1);
    let p = super::load_with(
        shared,
        address,
        || day(20),
        || panic!("a fresh copy needs no fetch"),
    )
    .unwrap();
    assert_eq!(p.width(), 1);
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), day(20));
    assert_eq!(read_copy(&file, address, u64::MAX).unwrap().1, Some(day(0)));
    let p = super::load_with(shared, address, || day(40), || Ok(png(2, 2))).unwrap();
    assert_eq!(p.width(), 2);
    assert_eq!(
        read_copy(&file, address, u64::MAX).unwrap().1,
        Some(day(40))
    );
    assert_eq!(
        *shared.disk_bytes(),
        Some(fs::metadata(file).unwrap().len())
    );
    assert!(super::fresh(
        Some(day(0)),
        day(30),
        Duration::from_secs(30 * 86400)
    ));
    assert!(!super::fresh(
        Some(day(0)),
        day(30) + Duration::from_nanos(1),
        Duration::from_secs(30 * 86400)
    ));
    assert!(super::fresh(Some(day(40)), day(20), Duration::ZERO));
    assert!(super::fresh(None, day(40), Duration::MAX));
    assert!(!super::fresh(
        None,
        day(40),
        Duration::from_secs(30 * 86400)
    ));
}

#[test]
fn cache_headers_reject_truncation_and_invalid_fetch_timestamps() {
    let scratch = Scratch::new("fetch-header-validation");
    let file = scratch.0.join("test.picture");
    let mut header = MAGIC.to_vec();
    header.extend_from_slice(&1_u32.to_le_bytes());
    header.push(b'a');
    header.extend_from_slice(&123_u64.to_le_bytes());
    header.extend_from_slice(&42_u32.to_le_bytes());
    for length in 0..header.len() {
        seeddesk_atomic_file::write(&file, &header[..length]).unwrap();
        assert!(read_copy(&file, "a", u64::MAX).is_none());
    }
    let end = header.len();
    header[end - 4..].copy_from_slice(&1_000_000_000_u32.to_le_bytes());
    seeddesk_atomic_file::write(&file, header).unwrap();
    assert!(read_copy(&file, "a", u64::MAX).is_none());
}

#[test]
fn recently_used_old_fetch_survives_a_never_used_newer_fetch() {
    let scratch = Scratch::new("fetch-versus-lru");
    let (loader, _) = loader(Config::new(client()).cache(&scratch.0));
    let old = scratch.0.join(file_name("old"));
    let new = scratch.0.join(file_name("new"));
    let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    super::write_copy(&loader.shared, &scratch.0, &old, "old", &png(1, 1), at(0));
    super::write_copy(&loader.shared, &scratch.0, &new, "new", &png(1, 1), at(100));
    super::touch(&old, at(200));
    super::touch(&new, at(100));
    let budget = fs::metadata(&old).unwrap().len();
    assert_eq!(prune(&scratch.0, budget, Path::new("not-a-copy")), budget);
    assert!(old.exists());
    assert!(!new.exists());
}

#[test]
fn disk_accounting_and_pruning_leave_the_window_state_lock_available() {
    let scratch = Scratch::new("disk-lock");
    let budget = (MAGIC.len() + 4 + 3 + super::FETCH_TIME_BYTES + png(1, 1).len()) as u64;
    let loader = Loader::idle(Config {
        cache: Some(scratch.0.clone()),
        disk: budget,
        ..Config::new(client())
    });
    let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    let visits = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = visits.clone();
    super::DISK_OBSERVER.with(|observer| {
        *observer.borrow_mut() = Some(Box::new(move |shared| {
            assert!(
                shared.state.try_lock().is_ok(),
                "UI state stays available during disk I/O"
            );
            assert!(
                shared.disk_bytes.try_lock().is_err(),
                "disk writes are serialized"
            );
            observed.set(observed.get() + 1);
        }))
    });
    let old = scratch.0.join(file_name("old"));
    let new = scratch.0.join(file_name("new"));
    assert!(loader.shared.disk_bytes().is_none());
    super::load_with(&loader.shared, "old", || at(0), || Ok(png(1, 1))).unwrap();
    assert_eq!(visits.get(), 1, "one observation during the initial scan");
    assert_eq!(*loader.shared.disk_bytes(), Some(budget));
    assert!(old.exists());
    super::load_with(&loader.shared, "new", || at(1), || Ok(png(1, 1))).unwrap();
    assert_eq!(visits.get(), 2, "one further observation during pruning");
    super::DISK_OBSERVER.with(|observer| *observer.borrow_mut() = None);
    assert_eq!(visits.get(), 2);
    assert!(!old.exists());
    assert!(new.exists(), "the just-written copy stays despite its size");
    assert_eq!(
        *loader.shared.disk_bytes(),
        Some(fs::metadata(new).unwrap().len())
    );
}
