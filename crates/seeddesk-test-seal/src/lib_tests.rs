//! Host isolation and the directory a person names for pictures.

use super::*;

const OUTSIDE: &str = "SEAL_FRAMES_OUTSIDE";

#[test]
fn retained_compilers_select_one_exact_runner_release_without_rustup_state() {
    let directory = tempfile::tempdir().unwrap();
    for name in [
        "1.99.1-x86_64-unknown-linux-gnu",
        "1.98.0-x86_64-unknown-linux-gnu",
        "stable",
    ] {
        let bin = directory.path().join("toolchains").join(name).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for executable in ["rustc", "rustfmt"] {
            seeddesk_atomic_file::write(bin.join(executable), "fixture").unwrap();
        }
    }
    seeddesk_atomic_file::write(directory.path().join("settings.toml"), "private settings")
        .unwrap();
    let chosen = runner_toolchain(directory.path(), "1.99.1").unwrap();
    assert_eq!(
        chosen.directory,
        directory
            .path()
            .join("toolchains/1.99.1-x86_64-unknown-linux-gnu")
    );
    assert_eq!(chosen.name, "1.99.1-x86_64-unknown-linux-gnu");
    // A read-only compiler mounted under an unrelated name remains installed
    // under the runner's selected release in the test's fresh rustup home.
    let alias = directory.path().join("compiler-mount");
    std::fs::rename(&chosen.directory, &alias).unwrap();
    std::os::unix::fs::symlink(&alias, &chosen.directory).unwrap();
    let mounted = runner_toolchain(directory.path(), "1.99.1").unwrap();
    assert_eq!(mounted.directory, alias);
    assert_eq!(mounted.name, "1.99.1-x86_64-unknown-linux-gnu");
    for invalid in ["stable", "1.99", "../1.99.1", "1.99.2"] {
        assert!(
            runner_toolchain(directory.path(), invalid).is_err(),
            "{invalid}"
        );
    }
    let extra = directory
        .path()
        .join("toolchains/1.99.1-aarch64-unknown-linux-gnu/bin");
    std::fs::create_dir_all(&extra).unwrap();
    for executable in ["rustc", "rustfmt"] {
        seeddesk_atomic_file::write(extra.join(executable), "fixture").unwrap();
    }
    assert!(
        runner_toolchain(directory.path(), "1.99.1").is_err(),
        "an ambiguous release must be refused"
    );
}

#[test]
fn git_fixture_survives_a_seal_with_ordinary_git() {
    git_fixture_through_seals(
        "tests::git_fixture_survives_a_seal_with_ordinary_git",
        false,
    );
}

#[test]
fn git_fixture_survives_an_inherited_adapter_and_nested_seals() {
    git_fixture_through_seals(
        "tests::git_fixture_survives_an_inherited_adapter_and_nested_seals",
        true,
    );
}

/// Reproduce the executable mounts inherited from a Mutator sandbox without
/// depending on its package or its private-worktree cleanup policy.
fn git_fixture_through_seals(name: &str, adapter: bool) {
    const STAGE: &str = "SEAL_GIT_STAGE";
    const NATIVE: &str = "/run/seeddesk-native-git";
    match std::env::var(STAGE).ok().as_deref() {
        None => {
            admission::require_admission(name);
            let fixture = below_tmp();
            let wrapper = fixture.path().join("git-adapter");
            descriptors::write_executable(
                &wrapper,
                b"#!/bin/sh\nexec /run/seeddesk-native-git \"$@\"\n",
            )
            .unwrap();
            // A real enclosing Mutator sandbox already has an adapter. Use
            // its native pin rather than pinning that adapter recursively.
            let native = if Path::new(NATIVE).is_file() {
                NATIVE
            } else {
                "/usr/bin/git"
            };
            let native = path_cstring(Path::new(native)).unwrap();
            let wrapper = path_cstring(&wrapper).unwrap();
            // Prepare every value before fork, as Seal::enter does.
            // SAFETY: getuid/getgid cannot fail.
            let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
            let uid_map = format!("{uid} {uid} 1\n").into_bytes();
            let gid_map = format!("{gid} {gid} 1\n").into_bytes();
            let mut command = Command::new(std::env::current_exe().unwrap());
            // SAFETY: only the existing seal's async-signal-safe kernel
            // helpers run here, with all strings prepared before fork.
            unsafe {
                command.pre_exec(move || {
                    die_with_parent()?;
                    check(libc::unshare(
                        libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_NEWPID,
                    ))?;
                    write_process_file(c"/proc/self/setgroups", b"deny")?;
                    write_process_file(c"/proc/self/uid_map", &uid_map)?;
                    write_process_file(c"/proc/self/gid_map", &gid_map)?;
                    // Run the fixture as PID 1, so exiting or losing the
                    // outer test ends every descendant, even before sealing.
                    let child = libc::fork();
                    if child < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if child > 0 {
                        close_inherited();
                        libc::_exit(exit_code_of(wait_for(child)));
                    }
                    die_with_parent()?;
                    check(libc::mount(
                        std::ptr::null(),
                        c"/".as_ptr(),
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    ))?;
                    check(libc::mount(
                        c"proc".as_ptr(),
                        c"/proc".as_ptr(),
                        c"proc".as_ptr(),
                        libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                        std::ptr::null(),
                    ))?;
                    let git = clone_tree(&native)?;
                    let wrapper = clone_tree(&wrapper)?;
                    empty(c"/run", c"mode=0755")?;
                    if adapter {
                        create_file(c"/run/seeddesk-native-git")?;
                        attach_tree(git, c"/run/seeddesk-native-git")?;
                        attach_tree(wrapper, c"/usr/bin/git")?;
                    } else {
                        attach_tree(git, c"/usr/bin/git")?;
                        libc::close(wrapper);
                    }
                    reaper::drop_capabilities()
                });
            }
            let output = command
                .args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(STAGE, "inherited")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "inherited Git fixture failed: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Some("inherited") => {
            assert!(!is_sealed());
            assert_eq!(Path::new(NATIVE).is_file(), adapter);
            git_fixture(); // The inherited adapter works before /run is hidden.
            let witness = proof::HostWitness::open();
            let mut environment = witness.environment();
            environment.push((STAGE, OsString::from("sealed")));
            run_sealed(name, &environment);
        }
        Some(stage @ ("sealed" | "nested")) => {
            assert!(is_sealed());
            assert!(!Path::new(NATIVE).exists(), "/run must not retain the pin");
            git_fixture();
            assert_eq!(proof::host_reach_in_process(), Vec::<String>::new());
            assert_eq!(proof::host_reach_in_child(), Vec::<String>::new());
            if stage == "sealed" {
                let witness = proof::HostWitness::open();
                let mut environment = witness.environment();
                environment.push((STAGE, OsString::from("nested")));
                run_sealed(name, &environment);
            }
        }
        Some(stage) => panic!("unknown Git fixture stage {stage}"),
    }
}

fn git_fixture() {
    let fixture = tempfile::tempdir().unwrap();
    let git = |arguments: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .current_dir(fixture.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(arguments)
            .output()
            .expect("start Git in the fixture");
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Seal fixture"]);
    git(&["config", "user.email", "seal@example.invalid"]);
    seeddesk_atomic_file::write(fixture.path().join("owned"), b"fixture\n").unwrap();
    git(&["add", "owned"]);
    git(&["commit", "-qm", "fixture"]);
    assert_eq!(git(&["show", "HEAD:owned"]), b"fixture\n");
    assert!(git(&["status", "--porcelain"]).is_empty());
}

#[test]
fn persistent_filesystem_has_real_mount_custody_and_shared_helper_view() {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    crate::seal_test!(persistent_filesystem);
    let directory = crate::persistent_filesystem();
    assert!(!directory.starts_with("/tmp"));
    assert_eq!(
        std::fs::metadata(&directory).unwrap().mode() & 0o7777,
        0o700
    );
    let source = directory.join("owned");
    let mut held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&source)
        .unwrap();
    held.write_all(b"fixture bytes").unwrap();
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", held.as_raw_fd())).unwrap();
    let mount = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:").map(str::trim))
        .unwrap();
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    let actual = mounts
        .lines()
        .find(|line| line.split_whitespace().next() == Some(mount))
        .unwrap();
    assert!(
        !actual.contains(" - tmpfs ")
            && !actual.contains(" - overlay ")
            && !actual.contains(" - ramfs ")
    );
    let helper = Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-B",
            "-c",
            r#"
import os, sys
with open(sys.argv[1], 'rb') as source:
    assert source.read() == b'fixture bytes'
    info = open('/proc/self/fdinfo/' + str(source.fileno())).read()
    assert ('mnt_id:\t' + sys.argv[2] + '\n') in info
assert os.stat('/proc/self/ns/mnt').st_ino == int(sys.argv[3])
"#,
        ])
        .arg(&source)
        .arg(mount)
        .arg(
            std::fs::metadata("/proc/self/ns/mnt")
                .unwrap()
                .ino()
                .to_string(),
        )
        .output()
        .unwrap();
    assert!(
        helper.status.success(),
        "{}",
        String::from_utf8_lossy(&helper.stderr)
    );
    assert!(!account_home().unwrap().join(".codex").exists());
    assert!(std::fs::OpenOptions::new()
        .write(true)
        .open(checkout().join("AGENTS.md"))
        .is_err());
    let storage = checkout().join(".artifacts/test-filesystems");
    assert!(
        std::fs::read_dir(storage).unwrap().next().is_none(),
        "other fixtures remain hidden"
    );
}

fn variables(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect()
}

fn below_tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("seeddesk-seal-frames-")
        .tempdir_in("/tmp")
        .expect("make a directory below /tmp")
}

#[test]
fn the_frame_directory_reaches_a_sealed_copy_and_no_other_session_variable_does() {
    let kept = sealed_environment(
        variables(&[
            (FRAME_DIRECTORY, "/somewhere/frames"),
            ("SEEDDESK_BUILD_ID", "build"),
            ("SEEDDESK_MUTATOR_WORKTREE", "/a/worktree"),
            ("SEEDTERM_SOCKET", "/run/seedterm"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("PATH", "/usr/bin"),
        ])
        .into_iter(),
    );
    assert_eq!(
        kept,
        variables(&[
            (FRAME_DIRECTORY, "/somewhere/frames"),
            ("SEEDDESK_BUILD_ID", "build"),
            ("PATH", "/usr/bin"),
        ])
    );
}

#[test]
fn only_absolute_existing_frame_paths_are_bind_candidates() {
    let fixture = below_tmp();
    let frames = fixture.path().join("frames");
    fs_create(&frames);
    let executable = std::env::current_exe().expect("the test executable");
    let named =
        |value: OsString| move |name: &str| (name == FRAME_DIRECTORY).then(|| value.clone());
    let kept = kept_paths_with(&executable, &named(frames.clone().into_os_string()));
    assert!(kept.contains(&frames), "{kept:?}");
    let unnamed = kept_paths_with(&executable, &|_: &str| None);
    assert!(!unnamed.contains(&frames));
    let relative = kept_paths_with(&executable, &named(OsString::from("frames")));
    assert_eq!(relative, unnamed, "a relative directory keeps nothing more");
}

#[test]
fn frame_directories_are_confined_to_checkout_artifacts() {
    let fixture = below_tmp();
    let root = fixture.path();
    let frames = root.join(".artifacts/frames/new");
    prepare_frame_directory(Some(&frames), root).unwrap();
    assert!(frames.is_dir());
    for refused in [
        PathBuf::from("crates"),
        root.join("crates"),
        root.join(".artifacts"),
        PathBuf::from("/tmp/.X11-unix"),
        PathBuf::from("/var/tmp/state"),
        root.join("home/.config"),
        root.join(".artifacts/../../escaped"),
        root.join(".artifacts/link/../frames"),
    ] {
        let error = prepare_frame_directory(Some(&refused), root).unwrap_err();
        assert!(error
            .to_string()
            .contains("below the checkout's .artifacts/"));
    }
    std::os::unix::fs::symlink(root.join("home"), root.join(".artifacts/link")).unwrap();
    assert!(prepare_frame_directory(Some(&root.join(".artifacts/link/frames")), root).is_err());
    assert!(!root.join("home").exists());
    prepare_frame_directory(None, root).unwrap();
}

#[test]
fn frame_names_are_distinct_bounded_and_repeatable() {
    let names: std::collections::BTreeSet<_> = ["open/wide", "open wide", "open_wide"]
        .into_iter()
        .map(|label| frame_file_name(Some("a::test"), label))
        .collect();
    assert_eq!(names.len(), 3);
    let long = frame_file_name(Some(&"a".repeat(1000)), &"ä".repeat(1000));
    assert!(long.len() < 255);
    assert_eq!(
        long,
        frame_file_name(Some(&"a".repeat(1000)), &"ä".repeat(1000))
    );
    assert_ne!(
        long,
        frame_file_name(Some(&"a".repeat(1001)), &"ä".repeat(1000))
    );
}

/// A fixture checkout keeps only its artifact frames writable in the seal;
/// a witness elsewhere in the host's `/tmp` stays hidden.
#[test]
fn a_frame_directory_below_artifacts_stays_writable_in_a_sealed_copy() {
    const NAME: &str = "tests::a_frame_directory_below_artifacts_stays_writable_in_a_sealed_copy";
    if is_sealed() {
        let outside = PathBuf::from(std::env::var_os(OUTSIDE).expect("the outside witness"));
        assert!(
            !outside.exists(),
            "{} beside the frame directory is not kept",
            outside.display()
        );
        let frames = PathBuf::from(std::env::var_os(FRAME_DIRECTORY).expect("the frame directory"));
        seeddesk_atomic_file::write(frames.join("kept"), "written inside the seal")
            .expect("the frame directory is writable inside the seal");
        return;
    }
    admission::require_admission(NAME);
    let fixture = below_tmp();
    let root = fixture.path();
    let frames = root.join(".artifacts/frames");
    let outside_fixture = below_tmp();
    let outside = outside_fixture.path().join("outside");
    seeddesk_atomic_file::write(&outside, "the host's").expect("write the witness");
    prepare_frame_directory(Some(frames.as_path()), root).expect("make the directory");
    let executable = std::env::current_exe().expect("the test executable");
    let value = frames.clone().into_os_string();
    let kept = kept_paths_with(&executable, &|name: &str| {
        (name == FRAME_DIRECTORY).then(|| value.clone())
    });
    let seal = Seal::plan_with_paths(root, &kept).expect("plan the seal");
    run_planned(
        NAME,
        &[
            (FRAME_DIRECTORY, frames.clone().into_os_string()),
            (OUTSIDE, outside.into_os_string()),
        ],
        &executable,
        seal,
    );
    assert_eq!(
        std::fs::read_to_string(frames.join("kept")).expect("the picture reached the host"),
        "written inside the seal"
    );
}

fn fs_create(directory: &Path) {
    std::fs::create_dir_all(directory).expect("make a fixture directory");
}

#[test]
fn backend_metadata_keeps_every_existing_mask_and_no_extra_path() {
    use std::collections::BTreeSet;
    let directories = [
        "/etc/xdg",
        // Installed programs and their icons, which the Start menu, window marks
        // and the Mutator read.
        "/usr/share/applications",
        "/usr/local/share/applications",
        "/usr/share/icons",
        "/usr/local/share/icons",
        "/usr/share/pixmaps",
        "/usr/share/mime",
        // Package state the warning collector reads.
        "/var/lib/apt",
        "/var/lib/dpkg",
        "/var/lib/pacman",
        "/etc/apt",
        "/etc/dpkg",
        "/etc/pacman.d",
        "/etc/dnf",
        "/etc/zypp",
        "/var/lib/rpm",
        "/usr/lib/sysimage/rpm",
        "/var/lib/dnf",
        "/var/lib/zypp",
        "/var/cache/apt",
        "/var/cache/pacman",
        "/var/cache/dnf",
        "/var/cache/libdnf5",
        "/usr/lib/sysimage/libdnf5",
        "/var/cache/zypp",
        "/var/lib/PackageKit",
        // The live SeedDesk session's own state: its performance records, its
        // generation catalog and its runtime.
        "/var/lib/seeddesk",
        // The installed SeedDesk's private host-package files (the root spawner
        // and its markers), which a test must never mistake for its own.
        "/usr/lib/seeddesk",
        // Host persistent journal and logs (readable whole via adm/systemd-journal or
        // journalctl/coredumpctl); volatile journal is under /run, already empty.
        "/var/log",
        "/var/lib/systemd/coredump",
    ];
    let programs = [
        "/usr/bin/apt",
        "/usr/bin/apt-get",
        "/usr/bin/apt-cache",
        "/usr/bin/apt-mark",
        "/usr/bin/dpkg",
        "/usr/bin/dpkg-query",
        "/usr/bin/pacman",
        "/usr/bin/pacman-conf",
        "/usr/bin/checkupdates",
        "/usr/bin/rpm",
        "/usr/bin/dnf",
        "/usr/bin/dnf5",
        "/usr/bin/zypper",
        "/usr/bin/pkcon",
    ];
    assert_eq!(WITHHELD_HOST_DIRECTORIES.len(), directories.len());
    assert_eq!(WITHHELD_HOST_PROGRAMS.len(), programs.len());
    assert_eq!(
        WITHHELD_HOST_DIRECTORIES
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        directories.into_iter().collect()
    );
    assert_eq!(
        WITHHELD_HOST_PROGRAMS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        programs.into_iter().collect()
    );
    for paths in package_paths::all().iter().filter(|paths| paths.registered) {
        let database = paths.database.expect("registered backend has a database");
        assert!(WITHHELD_HOST_DIRECTORIES
            .iter()
            .any(|directory| { Path::new(database.path).starts_with(directory) }));
        assert!(package_paths::lookup(paths.id).is_some());
    }
    assert!(package_paths::lookup("unknown-fixture-backend").is_none());
}

#[test]
fn a_new_backend_is_masked_from_its_metadata() {
    let backend = package_paths::PackagePaths {
        id: "fixture",
        registered: true,
        database: Some(package_paths::Database {
            path: "/fixture/state/installed",
            directory: false,
        }),
        update_watched_paths: &[],
        directories: &["/fixture/state"],
        programs: &[
            package_paths::Program {
                path: "/fixture/query",
                withhold: true,
            },
            package_paths::Program {
                path: "/fixture/compare",
                withhold: false,
            },
        ],
    };
    assert!(withheld_directories(&[backend]).contains(&"/fixture/state"));
    assert_eq!(withheld_programs(&[backend]), ["/fixture/query"]);
    assert_eq!(backend.program("query"), "/fixture/query");
}

#[test]
fn installed_seeddesk_package_markers_are_hidden_from_a_sealed_copy() {
    seal_test!();
    assert!(WITHHELD_HOST_DIRECTORIES.contains(&"/usr/lib/seeddesk"));
    for marker in [
        "/usr/lib/seeddesk/spawner/protocol-v1",
        "/usr/lib/seeddesk/privileged_service/network/operations/groups/__init__.py",
    ] {
        assert!(
            !Path::new(marker).exists(),
            "the host's installed package marker {marker} must not select a test's route"
        );
    }
    match std::fs::read_dir("/usr/lib/seeddesk") {
        Ok(mut entries) => assert!(entries.next().is_none(), "the host package is hidden"),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
}

#[test]
fn frame_names_have_a_stable_digest_with_unambiguous_length_framing() {
    assert_eq!(
        frame_file_name(Some("a::test"), "open/wide"),
        "a.test-open_wide-bab7afd7544d4272.png"
    );
    assert_ne!(
        frame_file_name(Some("ab"), "c"),
        frame_file_name(Some("a"), "bc")
    );
}

#[test]
fn frame_directory_uses_the_same_real_checkout_as_a_relocatable_root() {
    let fixture = below_tmp();
    let root = fixture.path().join("checkout");
    fs_create(&root);
    let alias = fixture.path().join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    prepare_frame_directory(Some(&alias.join(".artifacts/frames/new")), &alias).unwrap();
    assert!(root.join(".artifacts/frames/new").is_dir());
    prepare_frame_directory(Some(&root.join(".artifacts/frames/real")), &alias).unwrap();
    prepare_frame_directory(Some(&alias.join(".artifacts/frames/alias")), &root).unwrap();
    assert!(root.join(".artifacts/frames/alias").is_dir());
    let outside = fixture.path().join("outside");
    fs_create(&outside);
    std::os::unix::fs::symlink(&outside, root.join(".artifacts/link")).unwrap();
    assert!(prepare_frame_directory(Some(&alias.join(".artifacts/link/frames")), &alias).is_err());
    assert!(!outside.join("frames").exists());
    std::os::unix::fs::symlink(&root, root.join(".artifacts/back-to-root")).unwrap();
    assert!(prepare_frame_directory(
        Some(&root.join(".artifacts/back-to-root/.artifacts/nested")),
        &root
    )
    .is_err());
}
