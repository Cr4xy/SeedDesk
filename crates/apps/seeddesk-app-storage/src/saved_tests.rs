use super::*;

#[test]
fn an_oversized_file_is_refused_before_any_content_is_read() {
    struct Unread;
    impl Read for Unread {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("oversized content must not be read");
        }
    }
    assert!(matches!(
        read_bounded_from(Unread, 65, 64),
        Err(Why::TooLarge { limit: 64 })
    ));
    let directory = crate::test_support::Directory::new("bounded-before-read");
    let path = directory.join("sparse");
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.set_len(65).unwrap();
    assert!(matches!(
        read_bounded(&path, 64),
        Err(Why::TooLarge { limit: 64 })
    ));
}

#[test]
fn a_file_that_grows_after_the_size_check_is_still_bounded() {
    let reader = io::Cursor::new(vec![0; 65]);
    assert!(matches!(
        read_bounded_from(reader, 32, 64),
        Err(Why::TooLarge { limit: 64 })
    ));
    assert_eq!(
        read_bounded_from(io::Cursor::new(b"small"), 5, 5).unwrap(),
        b"small"
    );
}

#[test]
fn regular_documents_have_no_fixed_byte_limit_but_endless_sources_are_refused() {
    let directory = crate::test_support::Directory::new("regular-document");
    let path = directory.join("large");
    let bytes = vec![b'x'; 8 * 1024 * 1024 + 1];
    seeddesk_atomic_file::write(&path, &bytes).unwrap();
    assert_eq!(read_regular(&path).unwrap(), Some(bytes));
    let fifo = directory.join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    for path in [&fifo, Path::new("/dev/zero"), &directory.path] {
        assert_eq!(read_regular(path), Err(Why::NotRegular));
    }
}

#[test]
fn a_path_replaced_after_open_does_not_change_the_descriptor_that_is_read() {
    let directory = crate::test_support::Directory::new("opened-document");
    let path = directory.join("file");
    seeddesk_atomic_file::write(&path, b"original").unwrap();
    let file = open_regular(&path).unwrap().unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink("/dev/zero", &path).unwrap();
    assert_eq!(read_regular_file(file).unwrap(), b"original");
    assert_eq!(read_regular(&path), Err(Why::NotRegular));
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct SharedList {
    items: Vec<String>,
}
impl Saved for SharedList {
    const FORMAT: Format = Format::unversioned(1);
}

#[test]
fn contended_updates_defer_without_running_the_change_and_then_read_the_latest() {
    let directory = crate::test_support::Directory::new("saved-write-lock");
    let first = Document::<SharedList>::at(directory.join("list"));
    let second = first.clone();
    let held = first.try_write_lock().unwrap().unwrap();
    let deferred =
        second.try_update::<(), String>(|_| panic!("a busy lock must not call the change"));
    assert!(deferred.unwrap().is_none());
    drop(held);
    first
        .try_update::<(), String>(|list| {
            list.items.push("one".into());
            Ok(())
        })
        .unwrap()
        .unwrap();
    second
        .try_update::<(), String>(|list| {
            list.items.push("two".into());
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(first.load().unwrap().unwrap().items, ["one", "two"]);
}

#[test]
fn dropping_a_superseded_task_signals_the_worker_without_waiting() {
    let (ready, began) = std::sync::mpsc::channel();
    let (release, go) = std::sync::mpsc::channel();
    let (finished, done) = std::sync::mpsc::channel();
    let task = ReadTask::start_cancellable(move |cancelled| {
        ready.send(()).unwrap();
        go.recv().unwrap();
        finished
            .send(cancelled.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap();
        Ok(())
    })
    .unwrap();
    began.recv().unwrap();
    assert!(task.poll().is_none());
    drop(task);
    release.send(()).unwrap();
    assert!(done.recv().unwrap());
}
