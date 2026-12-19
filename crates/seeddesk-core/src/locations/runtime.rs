//! Account runtime selection.
use super::*;
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
mod selection;

// Session processes pin their verified layout across installations; host daemons use from_host.
#[derive(Default)]
struct SessionLayout {
    value: std::sync::OnceLock<RuntimeLocations>,
    resolution: std::sync::Mutex<()>,
}
impl SessionLayout {
    fn resolve(
        &self,
        verify: impl FnOnce() -> Result<RuntimeLocations>,
    ) -> Result<RuntimeLocations> {
        if let Some(value) = self.value.get() {
            return Ok(value.clone());
        }
        // Serialize under Mutex and cache only Ok in OnceLock so transient failures retry.
        let _resolution = self
            .resolution
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(value) = self.value.get() {
            return Ok(value.clone());
        }
        let value = verify()?;
        Ok(self.value.get_or_init(|| value).clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeLocations {
    uid: u32,
    home: PathBuf,
    root: PathBuf,
    runtime: PathBuf,
    xdg_runtime: PathBuf,
}

impl RuntimeLocations {
    /// A shared command entry may be launched by either the desktop or an
    /// outside-session daemon. The broker supplies the protected declaration
    /// to every child; only its absence selects the host-daemon route here.
    pub fn from_session_or_host() -> Result<Self> {
        if std::env::var_os("SEEDDESK_RUNTIME_LAYOUT").is_some() {
            Self::from_session()
        } else {
            Self::session_or_host_selection(Self::from_host()?, None)
        }
    }

    fn session_or_host_selection(selected: Self, declaration: Option<&str>) -> Result<Self> {
        match declaration {
            None => Ok(selected),
            Some(_) => Self::session_selection(selected, declaration),
        }
    }

    /// The home must be the account's NSS home. No environment override is read.
    pub fn for_account(uid: u32, home: impl AsRef<Path>) -> Result<Self> {
        let home = home.as_ref();
        ensure!(uid != 0, "SeedDesk's account runtime cannot belong to root");
        normal_absolute(home)?;
        let mut ancestor = PathBuf::from("/");
        for component in home.components().skip(1) {
            ancestor.push(component);
            let metadata =
                fs::symlink_metadata(&ancestor).context("inspect the account home ancestry")?;
            ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "the account home ancestry must contain only real directories"
            );
        }
        let metadata = fs::symlink_metadata(home).context("inspect the account runtime home")?;
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink() && metadata.uid() == uid,
            "the account runtime home must be a real directory owned by the account"
        );
        ensure!(
            metadata.mode() & 0o300 == 0o300,
            "the account runtime home must be writable and searchable by the account"
        );
        ensure!(
            local_directory(home)?,
            "the account runtime home must be on a local filesystem"
        );
        Ok(Self::account_paths(uid, home))
    }

    pub fn for_uid(uid: u32) -> Result<Self> {
        Self::for_account(uid, crate::authentication::identity::by_uid(uid)?.home)
    }

    /// Caches this process's first verified session (retrying failures) so the retained value never
    /// switches during an installation or NSS outage. Requires the account declaration;
    /// disagreement with activation is an installation error.
    pub fn from_session() -> Result<Self> {
        static SESSION: SessionLayout = SessionLayout {
            value: std::sync::OnceLock::new(),
            resolution: std::sync::Mutex::new(()),
        };
        SESSION.resolve(|| {
            #[cfg(any(test, feature = "harness-clock"))]
            if let Some(layout) = Self::harness_account()? {
                return Ok(layout);
            }
            let declaration = std::env::var_os("SEEDDESK_RUNTIME_LAYOUT");
            let declaration = declaration
                .as_deref()
                .map(|value| value.to_str().context("unknown SeedDesk runtime layout"))
                .transpose()?;
            Self::session_selection(Self::from_host()?, declaration)
        })
    }

    /// Only checked test builds can select the sealed headless account. Its
    /// manual clock, private home, runtime and activation still must verify.
    #[cfg(any(test, feature = "harness-clock"))]
    fn harness_account() -> Result<Option<Self>> {
        let Some(home) = std::env::var_os("SEEDDESK_TEST_RUNTIME_HOME") else {
            return Ok(None);
        };
        ensure!(
            !crate::clock::behaviour_is_real(),
            "the test runtime requires its manual clock"
        );
        let runtime = std::env::var_os("SEEDDESK_TEST_RUNTIME_DIRECTORY")
            .context("the test runtime directory is missing")?;
        let uid = unsafe { libc::geteuid() };
        Self::for_account(uid, &home)?;
        normal_absolute(Path::new(&runtime))?;
        let layout = Self::test_account_at(uid, Path::new(&home), Path::new(&runtime));
        crate::runtime_trust::verify_entry(
            &layout,
            layout.runtime_directory(),
            crate::runtime_trust::RuntimeEntry::Directory,
        )?;
        layout.verify_activation()?;
        let declaration = std::env::var_os("SEEDDESK_RUNTIME_LAYOUT");
        let declaration = declaration
            .as_deref()
            .map(|value| value.to_str().context("unknown test runtime layout"))
            .transpose()?;
        Ok(Some(Self::session_selection(layout, declaration)?))
    }

    fn session_selection(selected: Self, declaration: Option<&str>) -> Result<Self> {
        match declaration {
            Some("account-v1") => Ok(selected),
            None => anyhow::bail!("SeedDesk's session layout disagrees with the verified runtime activation receipt; repair the installation before starting this session"),
            Some(_) => anyhow::bail!("unknown SeedDesk runtime layout"),
        }
    }

    fn account_paths(uid: u32, home: &Path) -> Self {
        let xdg_runtime = PathBuf::from(format!("/run/user/{uid}"));
        Self {
            uid,
            home: home.into(),
            root: home.join(ACCOUNT_RUNTIME_ROOT_RELATIVE),
            runtime: xdg_runtime.join(ACCOUNT_RUNTIME_NAME),
            xdg_runtime,
        }
    }

    /// Prepare a private socket parent for sandbox fixtures. Production uses
    /// for_uid and the NSS/logind paths, without creating a substitute parent.
    #[doc(hidden)]
    pub fn test_account(uid: u32, home: &Path) -> Self {
        let mut layout = Self::account_paths(uid, home);
        let runtime = home.join("test-xdg-runtime");
        match fs::DirBuilder::new().mode(0o700).create(&runtime) {
            Ok(()) => fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))
                .expect("private fixture runtime mode"),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("prepare private fixture runtime: {error}"),
        }
        layout.xdg_runtime = runtime.clone();
        layout.runtime = runtime.join(ACCOUNT_RUNTIME_NAME);
        layout
    }

    #[cfg(any(test, feature = "harness-clock"))]
    #[doc(hidden)]
    pub fn test_account_at(uid: u32, home: &Path, runtime: &Path) -> Self {
        let mut layout = Self::account_paths(uid, home);
        layout.runtime = runtime.into();
        layout.xdg_runtime = runtime.parent().expect("fixture runtime parent").into();
        layout
    }

    pub fn uid(&self) -> u32 {
        self.uid
    }
    pub fn home(&self) -> &Path {
        &self.home
    }
    pub fn private_root(&self) -> &Path {
        &self.root
    }
    pub fn runtime_directory(&self) -> &Path {
        &self.runtime
    }
    pub fn xdg_runtime_directory(&self) -> &Path {
        &self.xdg_runtime
    }

    /// Only desktop runtime locations move. Fixed root package, PAM, enrollment,
    /// launcher and frozen restart locations keep their existing authority.
    pub fn resolve(&self, default: &str) -> PathBuf {
        if movable(default) {
            if [
                STATE_DIRECTORY,
                DESKTOP_STATE_PATH,
                PERFORMANCE_DIRECTORY,
                APPLICATION_CRASH_DIRECTORY,
                REPORT_DIRECTORY,
            ]
            .contains(&default)
            {
                return self.root.join(ACCOUNT_DATA_DIRECTORY_NAME).join(
                    Path::new(default)
                        .strip_prefix(PRIVATE_ROOT)
                        .expect("persistent data location"),
                );
            }
            if default == SESSION_PROGRAM_DIRECTORY {
                return self.root.join(ACCOUNT_SESSION_DIRECTORY_RELATIVE);
            }
            if default == SESSION_PROGRAM_PATH {
                return self.root.join(ACCOUNT_SESSION_DIRECTORY_RELATIVE).join(
                    Path::new(SESSION_PROGRAM_PATH)
                        .file_name()
                        .expect("session program name"),
                );
            }
            let path = Path::new(default);
            if let Ok(relative) = path.strip_prefix(PRIVATE_ROOT) {
                return self.root.join(relative);
            }
            if let Ok(relative) = path.strip_prefix(RUNTIME_DIRECTORY) {
                return self.runtime.join(relative);
            }
        }
        default.into()
    }

    pub fn user_applications_directory(&self) -> PathBuf {
        self.resolve(STATE_DIRECTORY)
            .join(USER_APPLICATION_STORE_NAME)
    }

    pub fn data_directory(&self) -> PathBuf {
        self.root.join(ACCOUNT_DATA_DIRECTORY_NAME)
    }

    pub fn contains(&self, path: &Path) -> bool {
        normal_absolute(path).is_ok()
            && (path.starts_with(&self.root) || path.starts_with(&self.runtime))
    }
}

fn movable(path: &str) -> bool {
    [
        PRIVATE_ROOT,
        ARTIFACT_DIRECTORY,
        PREVIOUS_ARTIFACT_DIRECTORY,
        TRUSTED_CONTROLLER_PATH,
        BROKER_PATH,
        DESKTOP_WORKER_PATH,
        SDSCHEDULER_PATH,
        INITIAL_APPLICATIONS_DIRECTORY,
        ACTIVE_APPLICATIONS_DIRECTORY,
        GENERATION_SNAPSHOTS_DIRECTORY,
        X_SERVER_DIRECTORY,
        X_SERVER_PATH,
        STATE_DIRECTORY,
        DESKTOP_STATE_PATH,
        PERFORMANCE_DIRECTORY,
        APPLICATION_CRASH_DIRECTORY,
        REPORT_DIRECTORY,
        STAGED_DIRECTORY,
        GENERATION_CATALOG_DIRECTORY,
        CANONICAL_GENERATION_PATH,
        RUNTIME_DIRECTORY,
        APPLICATION_RUNTIME_DIRECTORY,
        PROCESS_PRIORITY_SOCKET_PATH,
        GENERATION_CONTROL_PATH,
        ARTIFACT_QUARANTINE_PATH,
        APP_REPOSITORY_HOST_INPUT_MOUNT,
        APPLICATION_NETWORK_ACCOUNTING_PATH,
        SESSION_PROGRAM_DIRECTORY,
        SESSION_PROGRAM_PATH,
        SAVED_BUILDS_DIRECTORY,
        LOADED_BUILD_PATH,
        SUPPRESS_READY_RECORD_PATH,
    ]
    .contains(&path)
}

pub(super) fn normal_absolute(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && path != Path::new("/"),
        "a runtime location must be absolute and below the filesystem root"
    );
    ensure!(
        path.components()
            .skip(1)
            .all(|part| matches!(part, Component::Normal(_))),
        "a runtime location contains an unsafe component"
    );
    Ok(())
}

fn local_directory(path: &Path) -> Result<bool> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        bail!(
            "inspect the account home filesystem: {}",
            std::io::Error::last_os_error()
        );
    }
    // Network and userspace-backed homes cannot provide the local installed
    // runtime contract. Ordinary local disk, overlay and tmpfs fixtures can.
    let kind = unsafe { stat.assume_init() }.f_type as u64;
    Ok(![
        0x6969, 0xff534d42, 0xfe534d42, 0x73757245, 0x5346414f, 0x65735546,
    ]
    .contains(&kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_undeclared_controller_uses_the_verified_host_layout() {
        let home = tempfile::tempdir().unwrap();
        let account = RuntimeLocations::test_account(1000, home.path());
        assert_eq!(
            RuntimeLocations::session_or_host_selection(account.clone(), None).unwrap(),
            account
        );
        assert!(RuntimeLocations::session_selection(account, None).is_err());
    }

    #[test]
    fn a_declared_controller_layout_must_agree_with_the_verified_host() {
        let home = tempfile::tempdir().unwrap();
        let account = RuntimeLocations::test_account(1000, home.path());
        let error = RuntimeLocations::session_selection(account.clone(), None).unwrap_err();
        assert!(error
            .to_string()
            .contains("session layout disagrees with the verified runtime activation receipt"));
        let error =
            RuntimeLocations::session_selection(account.clone(), Some("legacy")).unwrap_err();
        assert!(error
            .to_string()
            .contains("unknown SeedDesk runtime layout"));
        assert_eq!(
            RuntimeLocations::session_selection(account.clone(), Some("account-v1")).unwrap(),
            account
        );
    }

    #[test]
    fn a_session_resolves_once_and_never_follows_a_new_receipt_or_nss_failure() {
        let home = tempfile::tempdir().unwrap();
        let account = RuntimeLocations::test_account(1000, home.path());
        let other_home = tempfile::tempdir().unwrap();
        let other = RuntimeLocations::test_account(1001, other_home.path());
        for layout in [other, account.clone()] {
            let session = SessionLayout::default();
            assert_eq!(session.resolve(|| Ok(layout.clone())).unwrap(), layout);
            assert_eq!(
                session
                    .resolve(|| anyhow::bail!("NSS unavailable"))
                    .unwrap(),
                layout
            );
            assert_eq!(session.resolve(|| Ok(account.clone())).unwrap(), layout);
        }
        assert!(RuntimeLocations::session_selection(account.clone(), None).is_err());
        assert!(RuntimeLocations::session_selection(account.clone(), Some("legacy")).is_err());
        let refused = SessionLayout::default();
        let calls = std::cell::Cell::new(0);
        for _ in 0..2 {
            assert!(refused
                .resolve(|| {
                    calls.set(calls.get() + 1);
                    anyhow::bail!("NSS unavailable")
                })
                .is_err());
        }
        assert_eq!(
            refused
                .resolve(|| {
                    calls.set(calls.get() + 1);
                    Ok(account.clone())
                })
                .unwrap(),
            account
        );
        assert_eq!(
            refused
                .resolve(|| panic!("cached success was reverified"))
                .unwrap(),
            account
        );
        assert_eq!(calls.get(), 3);
    }
    #[test]
    fn the_account_layout_resolves_every_runtime_location_without_moving_root_components() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let account = RuntimeLocations::account_paths(uid, home.path());
        assert_eq!(
            account.resolve(SDSCHEDULER_PATH),
            home.path()
                .join(".local/share/seeddesk/runtime/artifact/sdscheduler")
        );
        for (_, value) in ALL {
            let resolved = account.resolve(value);
            if movable(value) {
                assert!(account.contains(&resolved), "{value}");
            } else {
                assert_eq!(resolved, Path::new(value));
            }
        }
        let python = std::process::Command::new("python3").args(["-B", "-c", "import json,sys; sys.path.insert(0,'scripts'); import seeddesk_locations as l; r=l.RuntimeLocations(int(sys.argv[1]), __import__('pathlib').Path(sys.argv[2])); print(json.dumps({k:r.resolve(k) for k in l._LOCATIONS}))"]).arg(uid.to_string()).arg(home.path()).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).output().unwrap();
        assert!(
            python.status.success(),
            "{}",
            String::from_utf8_lossy(&python.stderr)
        );
        let python: std::collections::BTreeMap<String, PathBuf> =
            serde_json::from_slice(&python.stdout).unwrap();
        for (name, value) in ALL {
            assert_eq!(account.resolve(value), python[*name], "{name}");
        }
        assert_eq!(
            account.xdg_runtime_directory(),
            Path::new(&format!("/run/user/{uid}"))
        );
        assert_eq!(
            account.resolve(GENERATION_CONTROL_PATH),
            account.runtime_directory().join("generation-control.sock")
        );
        assert_eq!(
            account.user_applications_directory(),
            account
                .resolve(STATE_DIRECTORY)
                .join(USER_APPLICATION_STORE_NAME)
        );
        assert!(!account.contains(&home.path().join("other")));
        assert!(!account.contains(&account.private_root().join("../other")));
    }
    #[test]
    fn account_layout_refuses_missing_foreign_and_symlink_homes() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        assert!(RuntimeLocations::for_account(0, home.path()).is_err());
        assert!(RuntimeLocations::for_account(uid.saturating_add(1), home.path()).is_err());
        assert!(RuntimeLocations::for_account(uid, home.path().join("absent")).is_err());
        let alias = home.path().join("alias");
        symlink(home.path(), &alias).unwrap();
        assert!(RuntimeLocations::for_account(uid, alias).is_err());
        if uid != 0 {
            assert!(RuntimeLocations::for_account(uid, home.path()).is_ok());
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(home.path(), fs::Permissions::from_mode(0o500)).unwrap();
            assert!(RuntimeLocations::for_account(uid, home.path()).is_err());
            fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
}
