//! The chat-sandbox assembly: its arguments, and the real mount it makes
//! before Bubblewrap runs.

use super::*;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn strings(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

#[test]
fn the_chat_sandbox_assembly_refuses_arguments_it_does_not_know() {
    let parsed = parse_chat_sandbox_assembly(&strings(&[
        "--from",
        "--file",
        "--read-only",
        "/chat/worktree/.git",
        "1:2",
        "/chat/worktree",
        ".git",
        "--from",
        "--folder",
        "--writable",
        "/profile/store",
        "3:4",
        "/state/root",
        "seeddesk/store",
        "--",
        "/usr/bin/bwrap",
        "--unshare-user",
    ]))
    .unwrap();
    assert_eq!(
        parsed.entries,
        [
            AssemblyEntry {
                kind: Kind::File,
                writable: false,
                source: PathBuf::from("/chat/worktree/.git"),
                identity: Identity {
                    device: 1,
                    inode: 2,
                },
                folder: PathBuf::from("/chat/worktree"),
                place: PathBuf::from(".git"),
            },
            AssemblyEntry {
                kind: Kind::Folder,
                writable: true,
                source: PathBuf::from("/profile/store"),
                identity: Identity {
                    device: 3,
                    inode: 4,
                },
                folder: PathBuf::from("/state/root"),
                place: PathBuf::from("seeddesk/store"),
            },
        ]
    );
    assert_eq!(parsed.program, "/usr/bin/bwrap");
    assert_eq!(parsed.arguments, strings(&["--unshare-user"]));
    assert_eq!(
        assembly_arguments(&parsed.entries)
            .into_iter()
            .chain(strings(&["--", "/usr/bin/bwrap"]))
            .collect::<Vec<_>>(),
        strings(&[
            "--from",
            "--file",
            "--read-only",
            "/chat/worktree/.git",
            "1:2",
            "/chat/worktree",
            ".git",
            "--from",
            "--folder",
            "--writable",
            "/profile/store",
            "3:4",
            "/state/root",
            "seeddesk/store",
            "--",
            "/usr/bin/bwrap",
        ])
    );
    for refused in [
        // The retired `--in-place` form, and unknown flags, kinds, access flags or identities.
        &["--in-place", "/a", "b", "1:2", "--", "/p"][..],
        &["--bind", "/a", "b", "1:2", "--", "/p"],
        &[
            "--from",
            "--dir",
            "--read-only",
            "/a",
            "1:2",
            "/b",
            "c",
            "--",
            "/p",
        ],
        &[
            "--from", "--file", "--rw", "/a", "1:2", "/b", "c", "--", "/p",
        ],
        // Missing access flag.
        &["--from", "--file", "/a", "1:2", "/b", "c", "--", "/p"],
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "12",
            "/b",
            "c",
            "--",
            "/p",
        ],
        // No `--`, and no program after it.
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "1:2",
            "/b",
            "c",
            "/p",
        ],
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "1:2",
            "/b",
            "c",
            "--",
        ],
        // A relative source or folder.
        &[
            "--from",
            "--file",
            "--read-only",
            "a",
            "1:2",
            "/b",
            "c",
            "--",
            "/p",
        ],
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "1:2",
            "b",
            "c",
            "--",
            "/p",
        ],
        // Places that are absolute, empty, or hold `.` or `..`.
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "1:2",
            "/b",
            "/c",
            "--",
            "/p",
        ],
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "1:2",
            "/b",
            "",
            "--",
            "/p",
        ],
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "1:2",
            "/b",
            "../c",
            "--",
            "/p",
        ],
        &[
            "--from",
            "--file",
            "--read-only",
            "/a",
            "1:2",
            "/b",
            "c/./d",
            "--",
            "/p",
        ],
        // An incomplete entry.
        &["--from", "--file", "--read-only", "/a", "1:2", "/b"],
    ] {
        parse_chat_sandbox_assembly(&strings(refused))
            .expect_err(&format!("{refused:?} is refused"));
    }
    // Refused before any namespace is entered.
    assert_eq!(chat_sandbox_assembly_main(&[]), 1);
}

fn minimal_bwrap(folder: &Path) -> Vec<OsString> {
    let mut arguments = strings(&[
        "/usr/bin/bwrap",
        "--die-with-parent",
        "--unshare-user",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--ro-bind",
        "/usr",
        "/usr",
    ]);
    for alias in ["/bin", "/lib", "/lib64", "/sbin"] {
        if let Ok(target) = fs::read_link(alias) {
            arguments.extend([OsString::from("--symlink"), target.into(), alias.into()]);
        } else if Path::new(alias).is_dir() {
            arguments.extend(strings(&["--ro-bind", alias, alias]));
        }
    }
    arguments.extend([
        OsString::from("--bind"),
        folder.as_os_str().to_owned(),
        folder.as_os_str().to_owned(),
    ]);
    arguments
}

fn assembly_command(entries: &[AssemblyEntry], bwrap: &[OsString]) -> Command {
    let mut command = seeddesk_core::sandbox::namespace_command(std::env::current_exe().unwrap());
    command
        .arg(CHAT_SANDBOX_ASSEMBLY_ARGUMENT)
        .args(assembly_arguments(entries))
        .arg("--")
        .args(bwrap);
    command
}

/// Verifies read-only self-mount of a pointer file and that replacing it with a symlink refuses
/// startup without creating or modifying the symlink target.
#[test]
fn a_pointer_is_mounted_read_only_at_its_place_and_a_link_there_refuses_the_start() {
    let temporary = tempfile::tempdir().unwrap();
    let worktree = temporary.path().join("worktree");
    fs::create_dir(&worktree).unwrap();
    let pointer = worktree.join(".git");
    seeddesk_atomic_file::write(&pointer, b"gitdir: /private\n").unwrap();
    fs::set_permissions(&pointer, fs::Permissions::from_mode(0o644)).unwrap();
    let metadata = fs::metadata(&pointer).unwrap();
    let folder = fs::canonicalize(&worktree).unwrap();
    let entry = AssemblyEntry {
        kind: Kind::File,
        writable: false,
        source: folder.join(".git"),
        identity: Identity {
            device: metadata.dev(),
            inode: metadata.ino(),
        },
        folder,
        place: PathBuf::from(".git"),
    };
    let script = r#"
        set -u
        [ "$(cat "$1/.git")" = "gitdir: /private" ] || { echo POINTER_MISSING >&2; exit 70; }
        if (echo x > "$1/.git") 2>/dev/null; then echo POINTER_WRITABLE >&2; exit 71; fi # atomic-write: exempt a write the read-only mount must refuse
        echo ran > "$1/ran.new" && mv -- "$1/ran.new" "$1/ran"
    "#;
    let mut bwrap = minimal_bwrap(&worktree);
    bwrap.extend([
        OsString::from("--"),
        OsString::from("/usr/bin/sh"),
        OsString::from("-c"),
        OsString::from(script),
        OsString::from("sh"),
        worktree.clone().into_os_string(),
    ]);
    let output = assembly_command(std::slice::from_ref(&entry), &bwrap)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(worktree.join("ran")).unwrap(), b"ran\n");
    assert_eq!(fs::read(&pointer).unwrap(), b"gitdir: /private\n");
    fs::remove_file(worktree.join("ran")).unwrap();

    let target = temporary.path().join("outside");
    fs::remove_file(&pointer).unwrap();
    std::os::unix::fs::symlink(&target, &pointer).unwrap();
    let output = assembly_command(std::slice::from_ref(&entry), &bwrap)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr={stderr}");
    assert!(
        stderr.contains(&changed_while_starting(
            &fs::canonicalize(&worktree).unwrap().join(".git")
        )),
        "stderr={stderr}"
    );
    assert!(!target.exists(), "something was made where the link points");
    assert!(!worktree.join("ran").exists(), "the program ran");
}

fn folder_identity(path: &Path) -> Identity {
    let metadata = fs::metadata(path).unwrap();
    Identity {
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}

fn run_shell_in_assembly(
    entries: &[AssemblyEntry],
    bound_folder: &Path,
    script: &str,
    args: &[&Path],
) -> std::process::Output {
    let mut bwrap = minimal_bwrap(bound_folder);
    bwrap.extend([
        OsString::from("--"),
        OsString::from("/usr/bin/sh"),
        OsString::from("-c"),
        OsString::from(script),
        OsString::from("sh"),
    ]);
    for arg in args {
        bwrap.push(arg.as_os_str().to_owned());
    }
    assembly_command(entries, &bwrap).output().unwrap()
}

/// Real mount-namespace cases covering link replacement in chat-private
/// preparation, two-pass cloning before mounting for nested read-only and
/// writable folders, nested tool state below cache, later entries covering
/// earlier ones, and link swaps after planning.
#[test]
fn assembled_mounts_handle_links_nesting_writability_and_covering() {
    let temporary = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temporary.path()).unwrap();

    // 1. A link at an intermediate place in a held chat-private folder: the
    //    host replaces it without touching the link target, and the writable
    //    store mounted there is writable inside the sandbox.
    let cache = root.join("case1-cache");
    let outside = root.join("case1-outside");
    let store = root.join("case1-store");
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&store).unwrap();
    std::os::unix::fs::symlink(&outside, cache.join("seeddesk")).unwrap();
    let held_cache = HeldDirectory::open(&cache, "stand-in agent cache").unwrap();
    prepare_place(
        &held_cache,
        Path::new("seeddesk/dependency-records"),
        Kind::Folder,
    )
    .unwrap();
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    let entry = AssemblyEntry {
        kind: Kind::Folder,
        writable: true,
        source: store.clone(),
        identity: folder_identity(&store),
        folder: cache.clone(),
        place: PathBuf::from("seeddesk/dependency-records"),
    };
    let output = run_shell_in_assembly(
        &[entry],
        &cache,
        r#"
            set -eu
            echo ok > "$1/seeddesk/dependency-records/written.new"
            mv -- "$1/seeddesk/dependency-records/written.new" "$1/seeddesk/dependency-records/written"
        "#,
        &[&cache],
    );
    assert!(
        output.status.success(),
        "case 1: {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(fs::read(store.join("written")).unwrap(), b"ok\n");

    // 2. One real folder nested in another, outer mounted read-only onto
    //    itself, inner mounted writable from the nested folder itself (proving
    //    every source is cloned before the first mount).
    let outer2 = root.join("case2-outer");
    let inner2 = outer2.join("inner");
    fs::create_dir_all(&inner2).unwrap();
    seeddesk_atomic_file::write(outer2.join("note"), b"outer\n").unwrap();
    let entries2 = [
        AssemblyEntry {
            kind: Kind::Folder,
            writable: false,
            source: outer2.clone(),
            identity: folder_identity(&outer2),
            folder: root.clone(),
            place: PathBuf::from("case2-outer"),
        },
        AssemblyEntry {
            kind: Kind::Folder,
            writable: true,
            source: inner2.clone(),
            identity: folder_identity(&inner2),
            folder: outer2.clone(),
            place: PathBuf::from("inner"),
        },
    ];
    let output = run_shell_in_assembly(
        &entries2,
        &outer2,
        r#"
            set -u
            [ "$(cat "$1/note")" = "outer" ] || exit 70
            if (echo x > "$1/outer-write") 2>/dev/null; then exit 71; fi # atomic-write: exempt a write the read-only mount must refuse
            echo yes > "$1/inner/wrote.new" && mv -- "$1/inner/wrote.new" "$1/inner/wrote"
        "#,
        &[&outer2],
    );
    assert!(
        output.status.success(),
        "case 2: {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!outer2.join("outer-write").exists());
    assert_eq!(fs::read(inner2.join("wrote")).unwrap(), b"yes\n");

    // 3. The same two nested folders mounted at a place in a stand-in agent
    //    cache: cache writable, outer read-only, inner writable, and nothing
    //    left in the cache but the empty mount point `hf`.
    let cache3 = root.join("case3-cache");
    let outer3 = root.join("case3-outer");
    let inner3 = outer3.join("inner");
    fs::create_dir_all(&cache3).unwrap();
    fs::create_dir_all(&inner3).unwrap();
    seeddesk_atomic_file::write(outer3.join("note"), b"cached\n").unwrap();
    let held_cache3 = HeldDirectory::open(&cache3, "stand-in agent cache").unwrap();
    prepare_place(&held_cache3, Path::new("hf"), Kind::Folder).unwrap();
    let entries3 = [
        AssemblyEntry {
            kind: Kind::Folder,
            writable: false,
            source: outer3.clone(),
            identity: folder_identity(&outer3),
            folder: cache3.clone(),
            place: PathBuf::from("hf"),
        },
        AssemblyEntry {
            kind: Kind::Folder,
            writable: true,
            source: inner3.clone(),
            identity: folder_identity(&inner3),
            folder: cache3.clone(),
            place: PathBuf::from("hf/inner"),
        },
    ];
    let output = run_shell_in_assembly(
        &entries3,
        &cache3,
        r#"
            set -u
            [ "$(cat "$1/hf/note")" = "cached" ] || exit 70
            if (echo x > "$1/hf/outer-write") 2>/dev/null; then exit 71; fi # atomic-write: exempt a write the read-only mount must refuse
            echo in > "$1/hf/inner/wrote.new" && mv -- "$1/hf/inner/wrote.new" "$1/hf/inner/wrote"
            echo c > "$1/cache-ok.new" && mv -- "$1/cache-ok.new" "$1/cache-ok"
        "#,
        &[&cache3],
    );
    assert!(
        output.status.success(),
        "case 3: {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(inner3.join("wrote")).unwrap(), b"in\n");
    assert_eq!(fs::read(cache3.join("cache-ok")).unwrap(), b"c\n");
    assert_eq!(fs::read_dir(cache3.join("hf")).unwrap().count(), 0);

    // 4. A read-only folder inside a writable one (the opposite of case 2).
    let outer4 = root.join("case4-outer");
    let inner4 = outer4.join("inner");
    fs::create_dir_all(&inner4).unwrap();
    seeddesk_atomic_file::write(inner4.join("fixed"), b"ro\n").unwrap();
    let entries4 = [AssemblyEntry {
        kind: Kind::Folder,
        writable: false,
        source: inner4.clone(),
        identity: folder_identity(&inner4),
        folder: outer4.clone(),
        place: PathBuf::from("inner"),
    }];
    let output = run_shell_in_assembly(
        &entries4,
        &outer4,
        r#"
            set -u
            [ "$(cat "$1/inner/fixed")" = "ro" ] || exit 70
            if (echo x > "$1/inner/blocked") 2>/dev/null; then exit 71; fi # atomic-write: exempt a write the read-only mount must refuse
            echo ok > "$1/allowed.new" && mv -- "$1/allowed.new" "$1/allowed"
        "#,
        &[&outer4],
    );
    assert!(
        output.status.success(),
        "case 4: {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!inner4.join("blocked").exists());
    assert_eq!(fs::read(outer4.join("allowed")).unwrap(), b"ok\n");

    // 5. A writable folder entry with a read-only entry inside it, below a
    //    folder Bubblewrap binds (the `CARGO_HOME`-inside-`~/.cache` layout).
    let cache5 = root.join("case5-cache");
    let tool_state5 = root.join("case5-cargo-state");
    let input5 = root.join("case5-registry-src");
    fs::create_dir_all(&cache5).unwrap();
    fs::create_dir_all(&tool_state5).unwrap();
    fs::create_dir_all(&input5).unwrap();
    seeddesk_atomic_file::write(input5.join("crate.rs"), b"pub fn x() {}\n").unwrap();
    let held_cache5 = HeldDirectory::open(&cache5, "stand-in agent cache").unwrap();
    let held_tool5 = HeldDirectory::open(&tool_state5, "stand-in cargo state").unwrap();
    prepare_place(&held_cache5, Path::new("cargo"), Kind::Folder).unwrap();
    prepare_place(&held_tool5, Path::new("registry/src"), Kind::Folder).unwrap();
    let entries5 = [
        AssemblyEntry {
            kind: Kind::Folder,
            writable: true,
            source: tool_state5.clone(),
            identity: folder_identity(&tool_state5),
            folder: cache5.clone(),
            place: PathBuf::from("cargo"),
        },
        AssemblyEntry {
            kind: Kind::Folder,
            writable: false,
            source: input5.clone(),
            identity: folder_identity(&input5),
            folder: cache5.clone(),
            place: PathBuf::from("cargo/registry/src"),
        },
    ];
    let output = run_shell_in_assembly(
        &entries5,
        &cache5,
        r#"
            set -u
            [ "$(cat "$1/cargo/registry/src/crate.rs")" = "pub fn x() {}" ] || exit 70
            if (echo x > "$1/cargo/registry/src/blocked") 2>/dev/null; then exit 71; fi # atomic-write: exempt a write the read-only mount must refuse
            echo ok > "$1/cargo/state.new" && mv -- "$1/cargo/state.new" "$1/cargo/state"
        "#,
        &[&cache5],
    );
    assert!(
        output.status.success(),
        "case 5: {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!input5.join("blocked").exists());
    assert_eq!(fs::read(tool_state5.join("state")).unwrap(), b"ok\n");
    assert!(!cache5.join("cargo/registry").exists());

    // 6. A later entry at a folder above an earlier one: the sandbox shows the
    //    later entry's content.
    let cache6 = root.join("case6-cache");
    let early6 = root.join("case6-early");
    let later6 = root.join("case6-later");
    fs::create_dir_all(&cache6).unwrap();
    fs::create_dir_all(&early6).unwrap();
    fs::create_dir_all(later6.join("sub")).unwrap();
    seeddesk_atomic_file::write(early6.join("who"), b"early\n").unwrap();
    seeddesk_atomic_file::write(later6.join("sub/who"), b"later\n").unwrap();
    let held_cache6 = HeldDirectory::open(&cache6, "stand-in agent cache").unwrap();
    prepare_place(&held_cache6, Path::new("top/sub"), Kind::Folder).unwrap();
    let entries6 = [
        AssemblyEntry {
            kind: Kind::Folder,
            writable: false,
            source: early6.clone(),
            identity: folder_identity(&early6),
            folder: cache6.clone(),
            place: PathBuf::from("top/sub"),
        },
        AssemblyEntry {
            kind: Kind::Folder,
            writable: false,
            source: later6.clone(),
            identity: folder_identity(&later6),
            folder: cache6.clone(),
            place: PathBuf::from("top"),
        },
    ];
    let output = run_shell_in_assembly(
        &entries6,
        &cache6,
        r#"
            set -eu
            [ "$(cat "$1/top/sub/who")" = "later" ]
        "#,
        &[&cache6],
    );
    assert!(
        output.status.success(),
        "case 6: {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    // 7. An inner shared folder whose place became a link after planning:
    //    refused with the existing sentence, and nothing is made at the link's
    //    target (tested both when the source itself is swapped and when a
    //    separate source mounts onto a place that became a link).
    let outer7 = root.join("case7-outer");
    let inner7 = outer7.join("inner");
    let separate_source7 = root.join("case7-separate-source");
    fs::create_dir_all(&inner7).unwrap();
    fs::create_dir_all(&separate_source7).unwrap();
    let entry7_self = AssemblyEntry {
        kind: Kind::Folder,
        writable: true,
        source: inner7.clone(),
        identity: folder_identity(&inner7),
        folder: outer7.clone(),
        place: PathBuf::from("inner"),
    };
    let entry7_separate = AssemblyEntry {
        kind: Kind::Folder,
        writable: true,
        source: separate_source7.clone(),
        identity: folder_identity(&separate_source7),
        folder: outer7.clone(),
        place: PathBuf::from("inner"),
    };
    let target7 = root.join("case7-target");
    fs::remove_dir(&inner7).unwrap();
    std::os::unix::fs::symlink(&target7, &inner7).unwrap();
    for (label, entry) in [
        ("self-source", entry7_self),
        ("separate-source", entry7_separate),
    ] {
        let output = run_shell_in_assembly(&[entry], &outer7, "exit 0", &[]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "case 7 ({label}): stderr={stderr}"
        );
        assert!(
            stderr.contains(&changed_while_starting(&outer7.join("inner"))),
            "case 7 ({label}): stderr={stderr}"
        );
        assert!(
            !target7.exists(),
            "case 7 ({label}): something was made at the link's target"
        );
    }
}
