use super::*;
use std::os::unix::fs::symlink;

#[test]
fn hunt_jobs_cannot_read_personal_files_or_forge_automatic_claims() {
    seeddesk_test_seal::seal_test!();
    let home = tempfile::tempdir().unwrap();
    let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
    let common = home.path().join("project/.git");
    let hunt = common.join("seeddesk/flake-hunt");
    let claims = hunt.join("claims");
    let repositories = home.path().join(".local/share/repositories");
    fs::create_dir_all(&claims).unwrap();
    fs::create_dir_all(&repositories).unwrap();
    fs::create_dir_all(home.path().join(".rustup/toolchains")).unwrap();
    let provider = home.path().join(".rustup/provider-state");
    fs::create_dir_all(&provider).unwrap();
    seeddesk_atomic_file::write(provider.join("credentials"), b"private credentials").unwrap();
    seeddesk_atomic_file::write(home.path().join("personal"), b"secret").unwrap();
    seeddesk_atomic_file::write(claims.join("job.json"), b"trusted claim").unwrap();
    seeddesk_atomic_file::write(common.join("config"), b"git metadata").unwrap();
    seeddesk_atomic_file::write(repositories.join("source"), b"configured app source").unwrap();
    seeddesk_atomic_file::write(home.path().join(".rustup/toolchains/compiler"), b"compiler")
        .unwrap();
    let output = protected_host_command_with_mounts_for("/usr/bin/python3", Some(layout),
        std::slice::from_ref(&hunt),
        &[common.clone(), claims.clone(), repositories.clone(), home.path().join(".rustup")],
        |command| { command.arg("--tmpfs").arg(&provider).arg("--remount-ro").arg(&provider); }).unwrap()
        .args(["-c", r#"
import errno,pathlib,sys
home,common,hunt,claims,repositories=map(pathlib.Path,sys.argv[1:])
assert not (home/'personal').exists()
assert not (home/'.rustup/provider-state/credentials').exists()
assert (home/'.rustup/toolchains/compiler').read_bytes()==b'compiler'
assert (common/'config').read_bytes()==b'git metadata'
assert (repositories/'source').read_bytes()==b'configured app source'
assert (claims/'job.json').read_bytes()==b'trusted claim'
(hunt/'output').mkdir()
for path in [claims/'job.json',claims/'forged.json',common/'config',repositories/'source']:
 try: path.write_bytes(b'forged automatic claim') # atomic-write: exempt negative security probe attempts writes through the real mounts
 except OSError as e: assert e.errno==errno.EROFS,e
 else: raise AssertionError(path)
try: claims.rename(hunt/'replaced')
except OSError as e: assert e.errno in [errno.EBUSY,errno.EROFS],e
else: raise AssertionError('claims directory replaced')
"#]).arg(home.path()).arg(&common).arg(&hunt).arg(&claims).arg(&repositories).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(hunt.join("output").is_dir());
    assert_eq!(fs::read(claims.join("job.json")).unwrap(), b"trusted claim");
}

#[test]
fn hunt_enrolls_before_entering_the_private_run_namespace() {
    const CHILD: &str = "SEEDDESK_TEST_HUNT_ENROLLMENT";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime_trust::tests::hunt_enrolls_before_entering_the_private_run_namespace",
            ])
            .env(CHILD, "1")
            .env(
                crate::resource_control::BACKGROUND_WORK_SOCKET_ENV,
                crate::locations::BACKGROUND_WORK_SOCKET_PATH,
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    seeddesk_test_seal::seal_test!();
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
    crate::runtime_installation::prepare_storage(&layout).unwrap();
    let controller = layout.resolve(crate::locations::TRUSTED_CONTROLLER_PATH);
    fs::create_dir_all(controller.parent().unwrap()).unwrap();
    fs::set_permissions(
        controller.parent().unwrap(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    seeddesk_atomic_file::write(&controller, b"fixture").unwrap();
    fs::set_permissions(&controller, fs::Permissions::from_mode(0o700)).unwrap();
    let command = crate::gate_priority::with_test_background_layout(&layout, || {
        protected_host_command_for("/bin/true", None, &[], &[])
    })
    .unwrap();
    assert_eq!(command.get_program(), controller.as_os_str());
    let args = command.get_args().collect::<Vec<_>>();
    assert_eq!(args[0], "run-background");
    assert_eq!(args[1], "--");
    let sandbox = args
        .iter()
        .position(|arg| *arg == "/usr/bin/bwrap")
        .unwrap();
    let private_run = args
        .windows(2)
        .position(|pair| pair == ["--tmpfs", "/run"])
        .unwrap();
    assert!(sandbox < private_run);
}

#[test]
fn existing_runtime_fails_closed_without_an_account_layout_selector() {
    let home = tempfile::tempdir().unwrap();
    let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
    crate::runtime_installation::prepare_storage(&layout).unwrap();
    fs::set_permissions(layout.private_root(), fs::Permissions::from_mode(0o770)).unwrap();
    assert!(protected_host_command_for("/bin/true", Some(layout.clone()), &[], &[]).is_err());
    fs::set_permissions(layout.private_root(), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn hunt_host_base_is_read_only_outside_the_explicit_grants() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let output = protected_host_command_for("/usr/bin/python3", None, &[directory.path().to_path_buf()], &[]).unwrap()
        .args(["-c", "import errno,pathlib,sys; work=pathlib.Path(sys.argv[1]); staged=work/'build.new'; staged.write_bytes(b'build'); staged.replace(work/'build'); pathlib.Path('/run/seeddesk-private-probe').mkdir()\nfor path in ['/etc/seeddesk-write-probe','/usr/lib/seeddesk-write-probe','/var/lib/seeddesk-write-probe']:\n try: pathlib.Path(path).mkdir()\n except OSError as e: assert e.errno == errno.EROFS,e\n else: raise AssertionError(path)"])
        .arg(directory.path()).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(directory.path().join("build")).unwrap(), b"build");
    assert!(!Path::new("/run/seeddesk-private-probe").exists());
}

#[test]
fn account_trust_requires_the_resolved_tree_owner_modes_and_real_components() {
    let home = tempfile::tempdir().unwrap();
    let uid = unsafe { libc::geteuid() };
    // The test namespace can map its account to zero; production never does.
    let layout = RuntimeLocations::test_account(uid, home.path());
    let directory = layout.private_root();
    crate::runtime_installation::prepare_storage(&layout).unwrap();
    let executable = directory.join("controller");
    seeddesk_atomic_file::write(&executable, b"fixture").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(verify_entry(&layout, &executable, RuntimeEntry::Executable).is_ok());
    assert!(verify_entry(&layout, &executable, RuntimeEntry::Directory).is_err());
    assert!(!owner_matches(&layout, uid.saturating_add(1)));
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o720)).unwrap();
    assert!(verify_entry(&layout, &executable, RuntimeEntry::Executable).is_err());
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(verify_entry(&layout, &executable, RuntimeEntry::Executable).is_err());
    let alias = directory.join("alias");
    symlink(&executable, &alias).unwrap();
    assert!(verify_entry(&layout, &alias, RuntimeEntry::RegularFile).is_err());
    assert!(verify_entry(
        &layout,
        &home.path().join("other"),
        RuntimeEntry::RegularFile
    )
    .is_err());
    fs::set_permissions(directory, fs::Permissions::from_mode(0o770)).unwrap();
    assert!(verify_entry(&layout, &executable, RuntimeEntry::RegularFile).is_err());
}

#[test]
fn every_desktop_authority_uses_the_same_layout_owner_and_path_rules() {
    let home = tempfile::tempdir().unwrap();
    let account = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
    crate::runtime_installation::prepare_storage(&account).unwrap();
    // The same home under another account is the wrong layout for every entry.
    let foreign = RuntimeLocations::test_account(unsafe { libc::geteuid() } + 1, home.path());
    // These are the executable, store, catalog and crash entry shapes used by
    // Mutator/chat hosts, merge validation, diagnostic launchers and the broker.
    for default in [
        crate::locations::TRUSTED_CONTROLLER_PATH,
        crate::locations::BROKER_PATH,
        crate::locations::DESKTOP_WORKER_PATH,
        crate::locations::X_SERVER_PATH,
        crate::locations::SESSION_PROGRAM_PATH,
    ] {
        let path = account.resolve(default);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        seeddesk_atomic_file::write(&path, b"installed fixture").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(verify_entry(&account, &path, RuntimeEntry::Executable).is_ok());
        assert!(!owner_matches(&foreign, unsafe { libc::geteuid() }));
        assert!(verify_entry(&foreign, &path, RuntimeEntry::Executable).is_err());
        let alias = path.with_extension("alias");
        symlink(&path, &alias).unwrap();
        for layout in [&foreign, &account] {
            assert!(verify_entry(layout, &alias, RuntimeEntry::Executable).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
            assert!(verify_entry(layout, &path, RuntimeEntry::Executable).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let external = home.path().join("external-link");
        fs::hard_link(&path, &external).unwrap();
        assert!(verify_entry(&account, &path, RuntimeEntry::Executable).is_err());
        fs::remove_file(external).unwrap();
    }
    for default in [
        crate::locations::STATE_DIRECTORY,
        crate::locations::GENERATION_CATALOG_DIRECTORY,
        crate::locations::APPLICATION_CRASH_DIRECTORY,
        crate::locations::PERFORMANCE_DIRECTORY,
    ] {
        let path = account.resolve(default);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(verify_entry(&account, &path, RuntimeEntry::Directory).is_ok());
        assert!(verify_entry(&foreign, &path, RuntimeEntry::Directory).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o770)).unwrap();
        for layout in [&foreign, &account] {
            assert!(verify_entry(layout, &path, RuntimeEntry::Directory).is_err());
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert!(verify_entry(
        &account,
        Path::new("/usr/bin/true"),
        RuntimeEntry::Executable
    )
    .is_err());
    for default in [
        crate::locations::LOGIN_SESSION_PATH,
        crate::locations::PRIVILEGED_SERVICE_SOCKET_PATH,
    ] {
        assert_eq!(account.resolve(default), Path::new(default));
    }
}
#[test]
fn flake_worktree_namespace_refuses_writes_aliases_and_ancestor_replacement() {
    seeddesk_test_seal::seal_test!();
    let home = tempfile::tempdir().unwrap();
    let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
    crate::runtime_installation::prepare_storage(&layout).unwrap();
    let performance = layout
        .resolve(crate::locations::PERFORMANCE_DIRECTORY)
        .join("fixture.json");
    seeddesk_atomic_file::write(&performance, b"readable performance").unwrap();
    for relative in [
        "root-helpers/spawner/fixture",
        "root-helpers/spawner/rustup/toolchains/fixture/bin",
    ] {
        fs::create_dir_all(layout.private_root().join(relative)).unwrap();
    }
    seeddesk_atomic_file::write(
        layout
            .private_root()
            .join("root-helpers/spawner/fixture/seeddesk-spawner"),
        b"trusted helper",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        layout
            .private_root()
            .join("root-helpers/spawner/rustup/toolchains/fixture/bin/rustc"),
        b"trusted compiler",
    )
    .unwrap();
    let worktree = home.path().join("worktree");
    fs::create_dir(&worktree).unwrap();
    let mut command = protected_host_command_for(
        "/usr/bin/python3",
        Some(layout.clone()),
        &[home.path().to_path_buf()],
        &[],
    )
    .unwrap();
    let output = command.arg("-c").arg("import errno,pathlib,sys; root=pathlib.Path(sys.argv[1]); perf=pathlib.Path(sys.argv[2]); work=pathlib.Path(sys.argv[3]); assert perf.read_bytes()==b'readable performance'; target=work/'build'; staged=target.with_name(target.name+'.new'); staged.write_bytes(b'fast build'); staged.replace(target); (work.parent/'new-cache').mkdir(); (root.parent/'new-unrelated').mkdir()
for p in [root/'injected',perf,root/'root-helpers/spawner/fixture/seeddesk-spawner',root/'root-helpers/spawner/rustup/toolchains/fixture/bin/rustc']:
 try: p.parent.mkdir(parents=True,exist_ok=True); p.write_bytes(b'injected') # atomic-write: exempt negative security probe must attempt an in-place write and assert its refusal
 except OSError as e: assert e.errno==errno.EROFS, e
 else: raise AssertionError(p)
for ancestor in [root.parent,root.parent.parent,work.parent]:
 try: ancestor.rename(ancestor.with_name('replaced'))
 except OSError as e: assert e.errno in [errno.EROFS,errno.EBUSY], e
 else: raise AssertionError('ancestor replaced')
assert pathlib.Path('/proc/self/ns/pid').stat().st_ino != int(sys.argv[4])
for proc in pathlib.Path('/proc').iterdir():
 if not proc.name.isdecimal(): continue
 try: (proc/'root'/str(root).lstrip('/')/'injected').write_bytes(b'injected') # atomic-write: exempt negative security probe must attempt an in-place write through each process-root alias
 except OSError as e: assert e.errno in [errno.EROFS,errno.ENOENT,errno.EACCES,errno.EPERM], e
 else: raise AssertionError('writable process-root alias')").arg(layout.private_root()).arg(&performance).arg(&worktree).arg(fs::metadata("/proc/self/ns/pid").unwrap().ino().to_string()).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(worktree.join("build")).unwrap(), b"fast build");
    assert_eq!(fs::read(performance).unwrap(), b"readable performance");
    let alias = home.path().join("runtime-alias");
    fs::create_dir(&alias).unwrap();
    let mut command = crate::sandbox::namespace_command("/usr/bin/bwrap");
    command
        .args([
            "--unshare-user-try",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/",
            "/",
        ])
        .arg("--bind")
        .arg(layout.private_root())
        .arg(&alias);
    protect_sandbox(&mut command, &layout, false).unwrap();
    let output = command
        .args([
            "--",
            "/usr/bin/python3",
            "-c",
            "import errno,pathlib,sys
try: pathlib.Path(sys.argv[1]).joinpath('injected').write_text('bad') # atomic-write: exempt negative security probe must attempt an in-place write through the bound alias
except OSError as e: assert e.errno==errno.EROFS,e
else: raise AssertionError('alias writable')",
        ])
        .arg(&alias)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
