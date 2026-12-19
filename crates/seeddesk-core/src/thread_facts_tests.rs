use super::*;
use std::os::unix::fs::symlink;

struct Facts(tempfile::TempDir);
impl Facts {
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        seeddesk_atomic_file::write(fixture.0.path().join("namespace"), b"namespace fixture")
            .unwrap();
        fixture.process("1000", 1000, 1000, 10, 1234, &[1000, 41]);
        fixture.process("2000", 2000, 2000, 20, 1234, &[2000, 42]);
        fixture.process("2000/task/2001", 2001, 2000, 21, 1234, &[2001, 43]);
        fixture
    }
    fn process(&self, path: &str, pid: u32, tgid: u32, birth: u64, uid: u32, names: &[u32]) {
        let path = self.0.path().join(path);
        fs::create_dir_all(path.join("ns")).unwrap();
        let mut fields = vec!["0".to_owned(); 20];
        fields[0] = "S".into();
        fields[19] = birth.to_string();
        seeddesk_atomic_file::write(
            path.join("stat"),
            format!("{pid} (fixture) {}", fields.join(" ")),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            path.join("status"),
            format!(
                "Pid:\t{pid}\nTgid:\t{tgid}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nNSpid:\t{}\n",
                names
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join("\t")
            ),
        )
        .unwrap();
        let ns = path.join("ns/pid");
        if !ns.exists() {
            symlink(self.0.path().join("namespace"), ns).unwrap();
        }
    }
    fn caller(&self) -> Caller {
        capture_caller(
            self.0.path(),
            1234,
            ProcessReference {
                pid: 1000,
                start_ticks: 10,
            },
        )
        .unwrap()
    }
    fn resolve(&self, process: u64, thread: u64) -> io::Result<Thread> {
        resolve(
            self.0.path(),
            1234,
            &self.caller(),
            process,
            thread,
            |pid| pid == 2000,
        )
    }
}

#[test]
fn namespace_names_resolve_only_inside_the_authenticated_callers_namespace_and_launch() {
    let facts = Facts::new();
    let proof = facts.resolve(42, 43).unwrap();
    assert_eq!(proof.host_ids(), (2000, 2001));
    assert!(proof.same_target(&facts.resolve(42, 43).unwrap()));
    validate_thread(facts.0.path(), 1234, &facts.caller(), &proof, |pid| {
        pid == 2000
    })
    .unwrap();
    assert!(resolve(facts.0.path(), 1234, &facts.caller(), 42, 43, |_| false).is_err());
    for (process, thread) in [
        (2000, 2001),
        (42, 2001),
        (0, 43),
        (42, 0),
        (u64::MAX, 43),
        (42, u64::MAX),
    ] {
        assert!(
            facts.resolve(process, thread).is_err(),
            "{process}/{thread}"
        );
    }
}

#[test]
fn foreign_namespace_user_tgid_and_ambiguous_names_refuse() {
    let facts = Facts::new();
    seeddesk_atomic_file::write(facts.0.path().join("other_namespace"), b"other").unwrap();
    let target = facts.0.path().join("2000/ns/pid");
    fs::remove_file(&target).unwrap();
    symlink(facts.0.path().join("other_namespace"), &target).unwrap();
    assert!(facts.resolve(42, 43).is_err());
    fs::remove_file(&target).unwrap();
    symlink(facts.0.path().join("namespace"), &target).unwrap();
    facts.process("2000/task/2001", 2001, 999, 21, 1234, &[2001, 43]);
    assert!(facts.resolve(42, 43).is_err());
    facts.process("2000/task/2001", 2001, 2000, 21, 999, &[2001, 43]);
    assert!(facts.resolve(42, 43).is_err());
    facts.process("2000/task/2001", 2001, 2000, 21, 1234, &[2001, 43]);
    facts.process("3000", 3000, 3000, 30, 1234, &[3000, 42]);
    assert!(facts.resolve(42, 43).is_err());
}

#[test]
fn caller_process_and_thread_births_and_launch_membership_are_revalidated() {
    let facts = Facts::new();
    let caller = facts.caller();
    let proof = facts.resolve(42, 43).unwrap();
    assert!(validate_thread(facts.0.path(), 1234, &caller, &proof, |_| false).is_err());
    facts.process("2000/task/2001", 2001, 2000, 22, 1234, &[2001, 43]);
    assert!(validate_thread(facts.0.path(), 1234, &caller, &proof, |_| true).is_err());
    facts.process("2000/task/2001", 2001, 2000, 21, 1234, &[2001, 43]);
    facts.process("2000", 2000, 2000, 22, 1234, &[2000, 42]);
    assert!(validate_thread(facts.0.path(), 1234, &caller, &proof, |_| true).is_err());
    facts.process("2000", 2000, 2000, 20, 1234, &[2000, 42]);
    facts.process("1000", 1000, 1000, 11, 1234, &[1000, 41]);
    assert!(validate_thread(facts.0.path(), 1234, &caller, &proof, |_| true).is_err());
    fs::remove_dir_all(facts.0.path().join("1000")).unwrap();
    assert!(validate_caller(facts.0.path(), 1234, &caller).is_err());
}

#[test]
fn missing_namespace_mapping_and_unsupported_depth_never_become_host_ids() {
    let facts = Facts::new();
    for names in [vec![2000], vec![2000, 1, 42], vec![999, 42], vec![2000, 0]] {
        facts.process("2000", 2000, 2000, 20, 1234, &names);
        assert!(facts.resolve(42, 43).is_err());
    }
    seeddesk_atomic_file::write(
        facts.0.path().join("1000/status"),
        "Pid: 1000\nTgid: 1000\nUid: 1234 1234 1234 1234\n",
    )
    .unwrap();
    assert!(capture_caller(
        facts.0.path(),
        1234,
        ProcessReference {
            pid: 1000,
            start_ticks: 10
        }
    )
    .is_err());
}

#[test]
fn retained_task_directory_refuses_reuse_even_with_identical_start_ticks() {
    let facts = Facts::new();
    let caller = facts.caller();
    let proof = facts.resolve(42, 43).unwrap();
    fs::rename(
        facts.0.path().join("2000/task/2001"),
        facts.0.path().join("old_task"),
    )
    .unwrap();
    facts.process("2000/task/2001", 2001, 2000, 21, 1234, &[2001, 43]);
    assert!(!proof.same_target(&facts.resolve(42, 43).unwrap()));
    assert!(validate_thread(facts.0.path(), 1234, &caller, &proof, |_| true).is_err());
}

#[test]
fn retained_process_directory_refuses_reuse_even_with_identical_start_ticks() {
    let facts = Facts::new();
    let caller = facts.caller();
    let proof = facts.resolve(42, 43).unwrap();
    fs::rename(
        facts.0.path().join("2000"),
        facts.0.path().join("old_process"),
    )
    .unwrap();
    facts.process("2000", 2000, 2000, 20, 1234, &[2000, 42]);
    facts.process("2000/task/2001", 2001, 2000, 21, 1234, &[2001, 43]);
    assert!(!proof.same_target(&facts.resolve(42, 43).unwrap()));
    assert!(validate_thread(facts.0.path(), 1234, &caller, &proof, |_| true).is_err());
}
