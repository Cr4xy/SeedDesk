use super::*;
use std::os::unix::process::ExitStatusExt;

struct TestDirectory {
    path: PathBuf,
}

impl TestDirectory {
    fn new(name: &str) -> Self {
        Self {
            path: crate::test_scratch_directory("archive-cancellation", name),
        }
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        crate::remove_test_scratch(&self.path);
    }
}

fn success() -> Option<CommandOutput> {
    Some(CommandOutput {
        status: ExitStatus::from_raw(0),
        details: Vec::new(),
    })
}

fn workspace_of(command: &Command) -> PathBuf {
    let arguments: Vec<_> = command.get_args().collect();
    let [number] = arguments
        .windows(3)
        .filter(|b| b[0] == "--bind-fd" && b[2] == WORKSPACE)
        .map(|b| b[1].to_str().unwrap().to_owned())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    // descriptor-path: in-process the test resolves the command's own held workspace descriptor
    fs::read_link(format!("/proc/self/fd/{number}")).unwrap()
}

fn on_host(command: &Command, inside: &str) -> PathBuf {
    workspace_of(command).join(Path::new(inside).strip_prefix(WORKSPACE).unwrap())
}

fn complete_stage(command: &Command) {
    let mut arguments = command.get_args().skip_while(|arg| *arg != SEVEN_ZIP_PATH);
    assert_eq!(arguments.next(), Some(OsStr::new(SEVEN_ZIP_PATH)));
    let arguments: Vec<_> = arguments.collect();
    match arguments[0].to_str().unwrap() {
        "a" => {
            let marker = arguments.iter().position(|arg| *arg == "--").unwrap();
            let output = on_host(command, arguments[marker - 1].to_str().unwrap());
            seeddesk_atomic_file::write(output, b"completed archive").unwrap();
        }
        "x" => {
            let output = arguments
                .iter()
                .find_map(|arg| arg.to_str()?.strip_prefix("-o"))
                .unwrap();
            seeddesk_atomic_file::write(
                on_host(command, output).join("entry.tar"),
                b"completed contents",
            )
            .unwrap();
        }
        other => panic!("unexpected engine operation: {other}"),
    }
}

fn assert_no_staging(directory: &Path) {
    for entry in directory.read_dir().unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().starts_with(".seeddesk-"),
            "{name:?}"
        );
    }
}

fn hold(path: &Path) -> OwnedFd {
    hold_folder(path, OFlags::RDONLY).unwrap()
}

fn run_op(
    extracting: bool,
    source: &Path,
    dest: &Path,
    progress: &mut crate::Progress<'_>,
    engine: &mut Engine<'_>,
) -> Result<(), ui::Presented> {
    let folder = hold(dest.parent().unwrap());
    if extracting {
        extract_using(source, dest, &folder, None, progress, engine).map(|_| ())
    } else {
        create_using(
            std::slice::from_ref(&source.to_path_buf()),
            dest,
            &folder,
            progress,
            engine,
        )
        .map(|_| ())
    }
}
fn put(path: impl AsRef<Path>, bytes: &[u8]) {
    seeddesk_atomic_file::write(path.as_ref(), bytes).unwrap();
}
fn op_err(
    extracting: bool,
    source: &Path,
    dest: &Path,
    reserve: Reserve<'_>,
    mut invoke: impl FnMut(
        Command,
        &AtomicBool,
        &mut Reserve<'_>,
    ) -> std::io::Result<Option<CommandOutput>>,
) -> ui::Presented {
    let stopped = AtomicBool::new(false);
    let mut call =
        |cmd, _: Option<&str>, _: &mut crate::Progress<'_>, c: &AtomicBool, r: &mut Reserve<'_>| {
            invoke(cmd, c, r)
        };
    let mut engine = Engine {
        cancelled: &stopped,
        invoke: &mut call,
        reserve,
    };
    run_op(
        extracting,
        source,
        dest,
        &mut crate::ignore_progress,
        &mut engine,
    )
    .unwrap_err()
}

const ROOMY: space_reserve::Reading = space_reserve::Reading {
    total_bytes: 1 << 40,
    available_bytes: 1 << 39,
    total_inodes: 0,
    available_inodes: 0,
};
const FULL: space_reserve::Reading = space_reserve::Reading {
    total_bytes: 1 << 40,
    available_bytes: 1 << 20,
    total_inodes: 0,
    available_inodes: 0,
};

fn watching<'a>(
    readings: &'a std::cell::Cell<space_reserve::Reading>,
    clock: &'a std::cell::Cell<std::time::Instant>,
) -> Reserve<'a> {
    Reserve::new(
        move || Ok(readings.get()),
        move || {
            clock.set(clock.get() + space_reserve::CHECK_INTERVAL);
            clock.get()
        },
    )
}

fn is_recorded(workspace: &Path) -> bool {
    fs::read_dir(workspaces::records().unwrap())
        .into_iter()
        .flatten()
        .any(|r| {
            fs::read(r.unwrap().path().join("workspace")).is_ok_and(|n| {
                Path::new(OsStr::from_bytes(&n)).file_name() == workspace.file_name()
            })
        })
}

#[test]
fn cancellation_before_between_collision_and_after_publish() {
    let dir = TestDirectory::new("already-stopped");
    let stopped = AtomicBool::new(true);
    let (source, dest) = (dir.path.join("source.txt"), dir.path.join("made.zip"));
    assert_eq!(
        create_cancellable_presented(&[source], &dest, &mut crate::ignore_progress, &stopped)
            .unwrap_err()
            .text,
        "Archive operation stopped.",
    );
    assert_eq!(
        extract_cancellable_presented(
            &dest,
            &dir.path.join("extracted"),
            None,
            &mut crate::ignore_progress,
            &stopped
        )
        .unwrap_err()
        .text,
        "Archive operation stopped.",
    );
    assert_eq!(dir.path.read_dir().unwrap().count(), 0);

    for extracting in [false, true] {
        for (suffix, stages) in [("zip", 1), ("tar.gz", 2)] {
            for stop_after in 1..=stages {
                let dir = TestDirectory::new(&format!("stop-{extracting}-{suffix}-{stop_after}"));
                let src = dir.path.join(if extracting {
                    format!("source.{suffix}")
                } else {
                    "source.txt".into()
                });
                let orig = if extracting {
                    b"original archive".as_slice()
                } else {
                    b"original"
                };
                put(&src, orig);
                let dest = dir.path.join(if extracting {
                    "extracted".into()
                } else {
                    format!("made.{suffix}")
                });
                let mut calls = 0;
                let err = op_err(
                    extracting,
                    &src,
                    &dest,
                    Reserve::unmeasured(),
                    |cmd, cancelled, _| {
                        calls += 1;
                        complete_stage(&cmd);
                        if calls == stop_after {
                            cancelled.store(true, Ordering::Relaxed);
                        }
                        Ok(success())
                    },
                );
                assert_eq!(
                    (err.text.as_str(), calls),
                    ("Archive operation stopped.", stop_after)
                );
                assert!(fs::read(&src).unwrap() == orig && !dest.exists());
                assert_no_staging(&dir.path);
            }
        }
    }

    for extracting in [false, true] {
        let dir = TestDirectory::new(&format!("stop-collision-{extracting}"));
        let (src, dest) = (dir.path.join("source.zip"), dir.path.join("made.zip"));
        put(&src, b"source");
        let _ = op_err(
            extracting,
            &src,
            &dest,
            Reserve::unmeasured(),
            |cmd, cancelled, _| {
                complete_stage(&cmd);
                put(&dest, b"published elsewhere");
                cancelled.store(true, Ordering::Relaxed);
                Ok(success())
            },
        );
        assert_eq!(
            (fs::read(&dest).unwrap(), fs::read(&src).unwrap()),
            (b"published elsewhere".to_vec(), b"source".to_vec())
        );
        assert_no_staging(&dir.path);

        let dir = TestDirectory::new(&format!("stop-published-{extracting}"));
        let (src, dest) = (dir.path.join("source.zip"), dir.path.join("made.zip"));
        put(&src, b"source");
        let stopped = AtomicBool::new(false);
        let mut invoke = |cmd: Command,
                          _: Option<&str>,
                          _: &mut crate::Progress<'_>,
                          _: &AtomicBool,
                          _: &mut Reserve<'_>| {
            complete_stage(&cmd);
            Ok(success())
        };
        let mut engine = Engine {
            cancelled: &stopped,
            invoke: &mut invoke,
            reserve: Reserve::unmeasured(),
        };
        let mut progress = |percent| {
            assert!(percent == 100 && dest.exists());
            stopped.store(true, Ordering::Relaxed);
        };
        if extracting {
            assert_eq!(
                extract_using(
                    &src,
                    &dest,
                    &hold(&dir.path),
                    None,
                    &mut progress,
                    &mut engine
                )
                .unwrap(),
                Extraction::Done(dest.clone())
            );
            assert_eq!(
                fs::read(dest.join("entry.tar")).unwrap(),
                b"completed contents"
            );
        } else {
            assert_eq!(
                create_using(
                    std::slice::from_ref(&src),
                    &dest,
                    &hold(&dir.path),
                    &mut progress,
                    &mut engine
                )
                .unwrap(),
                dest
            );
            assert_eq!(fs::read(&dest).unwrap(), b"completed archive");
        }
        assert!(stopped.load(Ordering::Relaxed) && fs::read(&src).unwrap() == b"source");
        assert_no_staging(&dir.path);
    }
}

#[test]
fn stop_reaps_silent_closed_pipe_and_progress_engines() {
    for password in [None, Some("private".repeat(65536))] {
        let mut child = Command::new("/usr/bin/sleep")
            .arg("infinity")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let child = crate::child::ReapChild(&mut child);
        let stopped = AtomicBool::new(false);
        let mut waited = false;
        let res = run_started_waiting(
            child.0,
            password.as_deref(),
            &mut |_| panic!("silent engine"),
            &stopped,
            &mut Reserve::unmeasured(),
            &mut |fds| {
                waited = true;
                stopped.store(true, Ordering::Relaxed);
                engine_ready(fds)
            },
        )
        .unwrap();
        assert!(
            res.is_none() && waited && child.0.try_wait().unwrap().unwrap().signal() == Some(9)
        );
    }

    let mut child = Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import os, signal; os.close(1); os.close(2); signal.pause()",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let child = crate::child::ReapChild(&mut child);
    let stopped = AtomicBool::new(false);
    let mut exit_wait = false;
    let res = run_started_waiting(
        child.0,
        None,
        &mut crate::ignore_progress,
        &stopped,
        &mut Reserve::unmeasured(),
        &mut |fds| {
            if fds.len() == 1 {
                exit_wait = true;
                stopped.store(true, Ordering::Relaxed);
                engine_ready(fds)
            } else {
                crate::wait::first_ready(fds, &crate::wait::Forever)
            }
        },
    )
    .unwrap();
    assert!(exit_wait && res.is_none() && child.0.try_wait().unwrap().is_some());

    let mut child = Command::new("/bin/sh")
        .args(["-c", "printf '%s' ' 1%'; exec /usr/bin/sleep infinity"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let child = crate::child::ReapChild(&mut child);
    let stopped = AtomicBool::new(false);
    let mut seen = Vec::new();
    let res = run_started(
        child.0,
        None,
        &mut |pct| {
            seen.push(pct);
            stopped.store(true, Ordering::Relaxed);
        },
        &stopped,
        &mut Reserve::unmeasured(),
    )
    .unwrap();
    assert!(res.is_none() && seen == [1] && child.0.try_wait().unwrap().is_some());
}

#[test]
fn reserve_enforcement_at_admission_mid_stage_wake_and_completion() {
    for extracting in [false, true] {
        let dir = TestDirectory::new(&format!("reserve-admission-{extracting}"));
        let src = dir.path.join("source.zip");
        put(&src, b"original");
        let (readings, clock) = (
            std::cell::Cell::new(FULL),
            std::cell::Cell::new(std::time::Instant::now()),
        );
        let dest = dir
            .path
            .join(if extracting { "extracted" } else { "made.zip" });
        let err = op_err(
            extracting,
            &src,
            &dest,
            watching(&readings, &clock),
            |_, _, _| panic!("no engine runs on a filesystem at its reserve"),
        );
        assert_eq!(err.text, "There is not enough free space to finish.");
        assert_eq!(dir.path.read_dir().unwrap().count(), 1);

        for (suffix, stages) in [("zip", 1), ("tar.gz", 2)] {
            for full_during in 1..=stages {
                let dir =
                    TestDirectory::new(&format!("reserve-{extracting}-{suffix}-{full_during}"));
                let src = dir.path.join(format!("source.{suffix}"));
                put(&src, b"original");
                let dest = dir.path.join(if extracting {
                    "extracted".into()
                } else {
                    format!("made.{suffix}")
                });
                let (readings, clock) = (
                    std::cell::Cell::new(ROOMY),
                    std::cell::Cell::new(std::time::Instant::now()),
                );
                let mut seen = Vec::new();
                let err = op_err(
                    extracting,
                    &src,
                    &dest,
                    watching(&readings, &clock),
                    |cmd, _, reserve| {
                        let ws = workspace_of(&cmd);
                        assert!(is_recorded(&ws));
                        seen.push(ws);
                        complete_stage(&cmd);
                        if seen.len() == full_during {
                            readings.set(FULL);
                        }
                        Ok(if reserve.check().is_err() {
                            None
                        } else {
                            success()
                        })
                    },
                );
                assert_eq!(
                    (err.text.as_str(), seen.len()),
                    ("There is not enough free space to finish.", full_during)
                );
                assert!(fs::read(&src).unwrap() == b"original" && !dest.exists());
                assert_no_staging(&dir.path);
                assert!(seen.iter().all(|ws| !ws.exists() && !is_recorded(ws)));
            }
        }
    }

    let dir = TestDirectory::new("reserve-finished");
    let (src, dest) = (dir.path.join("source.zip"), dir.path.join("extracted"));
    put(&src, b"original");
    let stopped = AtomicBool::new(false);
    let mut seen = Vec::new();
    let mut invoke = |cmd: Command,
                      _: Option<&str>,
                      _: &mut crate::Progress<'_>,
                      _: &AtomicBool,
                      _: &mut Reserve<'_>| {
        seen.push(workspace_of(&cmd));
        complete_stage(&cmd);
        Ok(success())
    };
    let mut engine = Engine {
        cancelled: &stopped,
        invoke: &mut invoke,
        reserve: Reserve::unmeasured(),
    };
    assert_eq!(
        extract_using(
            &src,
            &dest,
            &hold(&dir.path),
            None,
            &mut crate::ignore_progress,
            &mut engine
        )
        .unwrap(),
        Extraction::Done(dest.clone())
    );
    drop(engine);
    assert_no_staging(&dir.path);
    let [ws] = seen.try_into().unwrap();
    assert!(!ws.exists() && !is_recorded(&ws));

    let mut child = Command::new("/usr/bin/sleep")
        .arg("infinity")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let child = crate::child::ReapChild(&mut child);
    let (readings, clock) = (
        std::cell::Cell::new(FULL),
        std::cell::Cell::new(std::time::Instant::now()),
    );
    let mut reserve = watching(&readings, &clock);
    let mut wakes = 0;
    let res = run_started_waiting(
        child.0,
        None,
        &mut |_| panic!("silent engine"),
        &AtomicBool::new(false),
        &mut reserve,
        &mut |_| {
            wakes += 1;
            Ok(None)
        },
    )
    .unwrap();
    assert!(res.is_none() && wakes == 1 && reserve.reached());
    assert_eq!(child.0.try_wait().unwrap().unwrap().signal(), Some(9));
}

#[test]
fn sandboxed_descendants_and_checked_output_publication() {
    for reserve_reached in [false, true] {
        let dir = TestDirectory::new(&format!("sandboxed-descendants-{reserve_reached}"));
        let scratch = Scratch::beside(&hold(&dir.path), &dir.path, "extract").unwrap();
        let mut sandbox = engine_sandbox(Path::new("/usr/bin/python3"), &scratch).unwrap();
        sandbox.args(["-c", "import subprocess, sys, signal; subprocess.Popen(['/usr/bin/sleep', 'infinity']); sys.stdout.write(' 1%'); sys.stdout.flush(); signal.pause()"]);
        let mut command = sandbox.command().unwrap();
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = fs::File::from(
            child
                .stdout
                .as_ref()
                .unwrap()
                .as_fd()
                .try_clone_to_owned()
                .unwrap(),
        );
        let child = crate::child::ReapChild(&mut child);
        let (readings, clock) = (
            std::cell::Cell::new(ROOMY),
            std::cell::Cell::new(std::time::Instant::now()),
        );
        let mut reserve = watching(&readings, &clock);
        let stopped = AtomicBool::new(false);
        let mut seen = Vec::new();
        let res = run_started(
            child.0,
            None,
            &mut |pct| {
                seen.push(pct);
                if reserve_reached {
                    readings.set(FULL);
                } else {
                    stopped.store(true, Ordering::Relaxed);
                }
            },
            &stopped,
            &mut reserve,
        )
        .unwrap();
        assert!(
            res.is_none()
                && seen == [1]
                && reserve.reached() == reserve_reached
                && child.0.try_wait().unwrap().is_some()
        );
        assert!(crate::wait::ready(
            &output,
            crate::wait::Interest::Readable,
            &crate::wait::Forever
        )
        .unwrap());
        assert!(!read_chunk(&mut output, |_| panic!("unexpected bytes")).unwrap());
        drop(command);
        drop(scratch);
        assert_no_staging(&dir.path);
    }

    for extracting in [false, true] {
        let dir = TestDirectory::new(&format!("replaced-output-{extracting}"));
        let elsewhere = dir.path.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        put(elsewhere.join("private.txt"), b"private");
        let src = dir.path.join("source.zip");
        put(&src, b"original");
        let dest = dir
            .path
            .join(if extracting { "extracted" } else { "made.zip" });
        let err = op_err(
            extracting,
            &src,
            &dest,
            Reserve::unmeasured(),
            |cmd, _, _| {
                let ws = workspace_of(&cmd);
                if extracting {
                    fs::remove_dir(ws.join("contents")).unwrap();
                    std::os::unix::fs::symlink(&elsewhere, ws.join("contents")).unwrap();
                } else {
                    std::os::unix::fs::symlink(elsewhere.join("private.txt"), ws.join("made.zip"))
                        .unwrap();
                }
                Ok(success())
            },
        );
        let expected = if extracting {
            "Could not check the files extracted from source.zip before finishing."
        } else {
            "Could not finish made.zip. 7-Zip did not leave a finished archive."
        };
        assert_eq!(err.text, expected);
        assert!(
            dest.symlink_metadata().is_err()
                && fs::read(elsewhere.join("private.txt")).unwrap() == b"private"
        );
        assert_no_staging(&dir.path);
    }

    let dir = TestDirectory::new("replaced-after-check");
    let folder = hold(&dir.path);
    let scratch = Scratch::beside(&folder, &dir.path, "extract").unwrap();
    fs::create_dir(scratch.path.join("contents")).unwrap();
    let checked = scratch.take("contents", Made::Directory).unwrap();
    fs::rename(scratch.path.join("contents"), scratch.path.join("moved")).unwrap();
    fs::create_dir(scratch.path.join("contents")).unwrap();
    let dest = dir.path.join("extracted");
    let refusal = scratch
        .publish("contents", &checked, &folder, "extracted", || {
            ui::Presented::from("replaced")
        })
        .unwrap_err();
    assert!(refusal.text == "replaced" && !dest.exists());
    fs::remove_dir(scratch.path.join("contents")).unwrap();
    fs::rename(scratch.path.join("moved"), scratch.path.join("contents")).unwrap();
    scratch
        .publish("contents", &checked, &folder, "extracted", || {
            ui::Presented::from("replaced")
        })
        .unwrap();
    assert!(dest.is_dir());
}

fn identity_of(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path).unwrap();
    (metadata.dev(), metadata.ino())
}

#[test]
fn a_chosen_link_is_refused_and_a_folder_renamed_during_the_run_receives_the_result() {
    // An archive chosen as a link is refused before any workspace or engine,
    // and nothing appears beside the link or where it points.
    let dir = TestDirectory::new("chosen-link");
    let (folder, elsewhere) = (dir.path.join("folder"), dir.path.join("elsewhere"));
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    put(elsewhere.join("real.zip"), b"a real archive");
    std::os::unix::fs::symlink(elsewhere.join("real.zip"), folder.join("photos.zip")).unwrap();
    let refusal = op_err(
        true,
        &folder.join("photos.zip"),
        &folder.join("photos"),
        Reserve::unmeasured(),
        |_, _, _| panic!("no engine runs on a chosen link"),
    );
    assert_eq!(
        refusal.text,
        "photos.zip is a link. Open the folder it points to and extract the archive there."
    );
    for (place, only) in [(&folder, "photos.zip"), (&elsewhere, "real.zip")] {
        let names: Vec<_> = place
            .read_dir()
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [only], "{}", place.display());
    }

    // The operation folder renamed while the engine runs, with a link to
    // another folder put at its old name: every later step still reaches
    // the held folder, and the other folder receives nothing.
    for extracting in [true, false] {
        let dir = TestDirectory::new(&format!("renamed-during-run-{extracting}"));
        let (folder, real, other) = (
            dir.path.join("F"),
            dir.path.join("F.real"),
            dir.path.join("other"),
        );
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&other).unwrap();
        let src = folder.join(if extracting { "photos.zip" } else { "a" });
        put(&src, b"original");
        let dest = folder.join(if extracting { "photos" } else { "made.zip" });
        let mut runs = 0;
        let stopped = AtomicBool::new(false);
        let mut invoke = |cmd: Command,
                          _: Option<&str>,
                          _: &mut crate::Progress<'_>,
                          _: &AtomicBool,
                          _: &mut Reserve<'_>| {
            runs += 1;
            fs::rename(&folder, &real).unwrap();
            std::os::unix::fs::symlink(&other, &folder).unwrap();
            if !extracting {
                let arguments: Vec<_> = cmd.get_args().collect();
                let [number] = arguments
                    .windows(3)
                    .filter(|b| {
                        b[0] == "--ro-bind-fd"
                            && b[2] == OsStr::new(&format!("/input/{COMPRESSED_FOLDER}"))
                    })
                    .map(|b| b[1].to_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap();
                // descriptor-path: in-process the test reads the identity of the command's own held folder descriptor
                let handed = identity_of(Path::new(&format!("/proc/self/fd/{number}")));
                assert_eq!(handed, identity_of(&real));
                assert_ne!(handed, identity_of(&other));
            }
            complete_stage(&cmd);
            Ok(success())
        };
        let mut engine = Engine {
            cancelled: &stopped,
            invoke: &mut invoke,
            reserve: Reserve::unmeasured(),
        };
        run_op(
            extracting,
            &src,
            &dest,
            &mut crate::ignore_progress,
            &mut engine,
        )
        .unwrap_or_else(|error| panic!("{extracting}: {}", error.text));
        drop(engine);
        assert_eq!(runs, 1);
        if extracting {
            assert_eq!(
                fs::read(real.join("photos").join("entry.tar")).unwrap(),
                b"completed contents"
            );
        } else {
            assert_eq!(
                fs::read(real.join("made.zip")).unwrap(),
                b"completed archive"
            );
        }
        assert_eq!(other.read_dir().unwrap().count(), 0, "{extracting}");
        assert_no_staging(&real);
    }
}
