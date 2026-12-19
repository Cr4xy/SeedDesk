//! Shared owned storage, finite work, and allocation admission for applications.
//! Nothing here draws: windowless helpers build on this and seeddesk-app-services without display,
//! font, or toolkit crates.
pub use seeddesk_host_paths::base_directories;
/// The exact revisions that produced this executable, stamped after linking.
pub mod build_identity;
pub mod child;
pub mod diagnostic;
pub mod drains;
pub mod formatting;
pub mod free_space;
pub mod guarded_stack;
pub mod homes;
pub mod lock;
pub mod memory;
pub mod owned_child;
pub mod owned_work;
/// Opt-in measurement support every application's own ignored workloads
/// share. Compiled into the ordinary build and called by nothing there.
pub mod performance;
pub mod queue;
pub mod retirement;
pub mod saved;
pub mod storage_admission;
pub mod wake_channel;
pub mod watch;
pub mod work_directory;
pub use seeddesk_wait as wait;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

/// Names a directory of the one test process's own, which
/// `scripts/rust_test_runtime.py` makes inside the private home it gives every
/// test process it starts and removes with that home when the process ends.
#[cfg(any(test, feature = "test-support"))]
pub const TEST_SCRATCH_ENV: &str = "SEEDDESK_TEST_SCRATCH_DIRECTORY";

/// Returns the process test-scratch base: SEEDDESK_TEST_SCRATCH_DIRECTORY if absolute, else
/// <temp>/seeddesk-test-scratch.
/// Never uses the build output directory, which concurrent test binaries share and the test runtime
/// mounts read-only.
#[cfg(any(test, feature = "test-support"))]
fn test_scratch_base(managed: Option<&std::ffi::OsStr>) -> std::path::PathBuf {
    match managed.map(std::path::Path::new) {
        Some(directory) if directory.is_absolute() => directory.to_owned(),
        _ => std::env::temp_dir().join("seeddesk-test-scratch"),
    }
}

#[cfg(any(test, feature = "test-support"))]
fn test_scratch_root_for(
    managed: Option<&std::ffi::OsStr>,
    category: &str,
    process_id: u32,
) -> std::path::PathBuf {
    test_scratch_base(managed)
        .join(process_id.to_string())
        .join(category)
}

/// Returns a test-output directory private to this binary invocation under the runtime's
/// auto-removed dir or the temp dir.
/// Keeps the PID path component even under the runtime dir so spawned sub-copies do not collide or
/// remove each other's fixtures.
#[cfg(any(test, feature = "test-support"))]
pub fn test_scratch_root(category: &str) -> std::path::PathBuf {
    test_scratch_root_for(
        std::env::var_os(TEST_SCRATCH_ENV).as_deref(),
        category,
        std::process::id(),
    )
}

/// Serializes making a test directory against removing the emptied
/// directories above one, so that a thread making `<category>/<name>` never
/// finds `<category>` removed under it by another thread's cleanup.
#[cfg(any(test, feature = "test-support"))]
static TEST_SCRATCH_PARENTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(any(test, feature = "test-support"))]
pub fn making_test_scratch<T>(make: impl FnOnce() -> T) -> T {
    let _held = TEST_SCRATCH_PARENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    make()
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_scratch_directory(category: &str, name: &str) -> std::path::PathBuf {
    let path = test_scratch_root(category).join(name);
    let _ = std::fs::remove_dir_all(&path);
    making_test_scratch(|| std::fs::create_dir_all(&path)).expect("a scratch directory");
    path
}

/// Removes a test directory and any emptied <category> and process-PID ancestor dirs up to the
/// scratch base so unmanaged runs leave nothing behind.
#[cfg(any(test, feature = "test-support"))]
pub fn remove_test_scratch(path: &std::path::Path) {
    let _ = std::fs::remove_dir_all(path);
    remove_emptied_parents(
        &test_scratch_base(std::env::var_os(TEST_SCRATCH_ENV).as_deref()),
        path,
    );
}

#[cfg(any(test, feature = "test-support"))]
fn remove_emptied_parents(base: &std::path::Path, path: &std::path::Path) {
    making_test_scratch(|| {
        for parent in path.ancestors().skip(1) {
            if parent == base || !parent.starts_with(base) || std::fs::remove_dir(parent).is_err() {
                break;
            }
        }
    });
}

#[cfg(test)]
mod test_scratch_tests {
    use super::{remove_emptied_parents, test_scratch_base, test_scratch_root_for};
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn concurrent_test_binaries_get_separate_fixture_roots() {
        for managed in [None, Some(OsStr::new("/run/test-home/scratch"))] {
            assert_ne!(
                test_scratch_root_for(managed, "browser", 41),
                test_scratch_root_for(managed, "browser", 42)
            );
            assert_ne!(
                test_scratch_root_for(managed, "browser", 41),
                test_scratch_root_for(managed, "chooser", 41)
            );
        }
    }

    #[test]
    fn a_directory_the_runtime_names_holds_every_test_directory() {
        let managed = OsStr::new("/run/test-home/scratch");
        assert_eq!(
            test_scratch_root_for(Some(managed), "browser", 41),
            Path::new("/run/test-home/scratch/41/browser")
        );
        let unmanaged = std::env::temp_dir().join("seeddesk-test-scratch");
        assert_eq!(
            test_scratch_root_for(None, "browser", 41),
            unmanaged.join("41/browser")
        );
        for unusable in ["", "scratch"] {
            assert_eq!(test_scratch_base(Some(OsStr::new(unusable))), unmanaged);
        }
        assert_eq!(
            super::test_scratch_root("browser"),
            test_scratch_root_for(
                std::env::var_os(super::TEST_SCRATCH_ENV).as_deref(),
                "browser",
                std::process::id()
            )
        );
    }

    /// Without the runtime, every test process used to leave its
    /// `<process>/<category>` directories behind for good, under `OUT_DIR`
    /// then: millions of them once each test ran in a process of its own.
    #[test]
    fn removing_the_last_test_directory_removes_the_emptied_directories_above_it() {
        let base = super::test_scratch_root("emptied-parents").join("base");
        let _ = std::fs::remove_dir_all(&base);
        let process = base.join("41");
        let first = process.join("browser").join("0");
        let second = process.join("browser").join("1");
        let other = process.join("chooser").join("0");
        for directory in [&first, &second, &other] {
            std::fs::create_dir_all(directory.join("inside")).unwrap();
        }
        let _ = std::fs::remove_dir_all(&first);
        remove_emptied_parents(&base, &first);
        assert!(second.is_dir(), "a sibling test directory is kept");
        let _ = std::fs::remove_dir_all(&second);
        remove_emptied_parents(&base, &second);
        assert!(
            !process.join("browser").exists(),
            "an emptied category is removed"
        );
        assert!(
            process.is_dir(),
            "a process directory another category uses is kept"
        );
        let _ = std::fs::remove_dir_all(&other);
        remove_emptied_parents(&base, &other);
        assert!(!process.exists(), "an emptied process directory is removed");
        assert!(base.is_dir(), "the base itself is never removed");
        super::remove_test_scratch(&base);
    }
}
