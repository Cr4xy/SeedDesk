use super::super::*;
use crate::native_packages::Backend;
use anyhow::bail;
use std::collections::BTreeMap;
use std::os::unix::fs::{symlink, PermissionsExt};

// Literal fixture expectations pin the shared native path table's contract.
pub(in crate::uninstall) const APT: &str = "/usr/bin/apt-get";
pub(in crate::uninstall) const PACMAN: &str = "/usr/bin/pacman";
pub(in crate::uninstall) const PACMAN_CONF: &str = "/usr/bin/pacman-conf";

pub(in crate::uninstall) const SESSION: &str = "/usr/share/wayland-sessions/seeddesk.desktop";
// A unit dependents discovery treats as SeedDesk's launcher: aliases of it and
// hard dependencies on it block uninstall.
pub(in crate::uninstall) const LAUNCHER_UNIT: &str = "/etc/systemd/system/seeddesk-launcher.socket";
pub(in crate::uninstall) const USER_NAMESPACE_EXEC: &str =
    "/usr/lib/seeddesk/userns/seeddesk-userns-exec";

pub(in crate::uninstall) const DPKG_STATUS: &str = "/var/lib/dpkg/status";
pub(in crate::uninstall) const DPKG_INSTALL_CLAIM: &str =
    "Package: seeddesk-host-install\nStatus: install ok installed\n";
pub(in crate::uninstall) const DPKG_INSTALL_CLAIM_V1: &str =
    "Package: seeddesk-host-install\nStatus: install ok installed\nVersion: 1\n";
pub(in crate::uninstall) const ACCOUNTS_FIXTURE: &str = "/var/lib/AccountsService/users/fixture";

pub(in crate::uninstall) fn owner(uid: u32) -> bool {
    uid == unsafe { libc::geteuid() }
}

pub(in crate::uninstall) fn root(path: &Path) -> Root<'_> {
    Root { path, owner }
}

pub(in crate::uninstall) fn root_any_owner(path: &Path) -> Root<'_> {
    Root {
        path,
        owner: |_| true,
    }
}

pub(in crate::uninstall) fn opts_dry_run() -> Options {
    Options {
        dry_run: true,
        ..Options::default()
    }
}

pub(in crate::uninstall) fn opts_purge() -> Options {
    Options {
        purge: true,
        ..Options::default()
    }
}

pub(in crate::uninstall) fn opts_disable() -> Options {
    Options {
        disable: true,
        ..Options::default()
    }
}

pub(in crate::uninstall) fn opts_keep_packages() -> Options {
    Options {
        keep_packages: true,
        ..Options::default()
    }
}

pub(in crate::uninstall) fn write(root: &Root<'_>, path: &str, bytes: impl AsRef<[u8]>) {
    let path = root.at(path).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_root_atomic_file::write(path, bytes).unwrap();
}

pub(in crate::uninstall) fn write_mode(
    root: &Root<'_>,
    path: &str,
    bytes: impl AsRef<[u8]>,
    mode: u32,
) {
    write(root, path, bytes);
    fs::set_permissions(root.at(path).unwrap(), fs::Permissions::from_mode(mode)).unwrap();
}

pub(in crate::uninstall) fn write_files(root: &Root<'_>, files: &[(&str, &[u8])]) {
    for &(path, bytes) in files {
        write(root, path, bytes);
    }
}

pub(in crate::uninstall) fn chmod(root: &Root<'_>, path: &str, mode: u32) {
    fs::set_permissions(root.at(path).unwrap(), fs::Permissions::from_mode(mode)).unwrap();
}

pub(in crate::uninstall) fn symlink_in(root: &Root<'_>, target: &str, link_path: &str) {
    let link = root.at(link_path).unwrap();
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(target, link).unwrap();
}

pub(in crate::uninstall) fn mkfifo_at(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

pub(in crate::uninstall) fn fixture_identity(path: &Path) {
    let r = root(path);
    if !r.at("/etc/os-release").unwrap().exists() {
        write(&r, "/etc/os-release", "ID=ubuntu\nVERSION_ID=24.04\n");
    }
}

pub(in crate::uninstall) fn install(path: &Path) {
    fixture_identity(path);
    let r = root(path);
    fs::create_dir_all(r.at("/run/lock").unwrap()).unwrap();
    footprint::check_directory(path, PRIVATE, owner, true).unwrap();
    let mut record = footprint::empty_record();
    record.entries.insert(
        PRIVATE.to_owned(),
        footprint::RecordedEntry {
            origin: Origin::Created,
            state: WriteState::Complete,
            sha256: None,
            build: "1".repeat(40),
        },
    );
    write_mode(
        &r,
        footprint::RECORD_PATH,
        serde_json::to_vec(&record).unwrap(),
        0o600,
    );
}

pub(in crate::uninstall) fn tree(root: &Root<'_>) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, path: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if entry.file_type().unwrap().is_symlink() {
                found.insert(
                    relative,
                    fs::read_link(path).unwrap().as_os_str().as_bytes().to_vec(),
                );
            } else if entry.file_type().unwrap().is_dir() {
                found.insert(format!("{relative}/"), Vec::new());
                walk(base, &path, found);
            } else {
                found.insert(relative, fs::read(path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root.path, root.path, &mut found);
    found
}

pub(in crate::uninstall) fn run_with_host(
    path: &Path,
    options: &Options,
    host: &mut impl Host,
) -> (i32, String) {
    let mut options = options.clone();
    options.yes = true;
    run_with_tty(&root(path), &options, host, false, b"")
}

pub(in crate::uninstall) fn run_with_tty(
    r: &Root<'_>,
    options: &Options,
    host: &mut impl Host,
    terminal: bool,
    input: &[u8],
) -> (i32, String) {
    let mut output = Vec::new();
    let status = run_with(
        r,
        options,
        host,
        terminal,
        &mut io::Cursor::new(input),
        &mut output,
        || Ok(()),
    );
    (status, String::from_utf8(output).unwrap())
}

pub(in crate::uninstall) fn alter_record(
    path: &Path,
    edit: impl FnOnce(&mut footprint::InstallRecord),
) {
    let r = root(path);
    let mut record = footprint::read_install_record(path, owner).unwrap();
    edit(&mut record);
    write_mode(&r, RECORD_PATH, serde_json::to_vec(&record).unwrap(), 0o600);
}

pub(in crate::uninstall) fn pacman_claim(
    root: &Root<'_>,
    database: &str,
    name: &str,
    version: &str,
) {
    write(
        root,
        &format!("{database}/local/{name}-{version}/desc"),
        format!("%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%REASON%\n0\n"),
    );
}

pub(in crate::uninstall) fn replacement_record(root: &Root<'_>, state: &str, automatic: bool) {
    let record = serde_json::json!({"version": 1, "entries": [{"provider": "systemd-coredump",
        "replaced": "apport-core-dump-handler", "automatic": automatic, "state": state}]});
    write_mode(
        root,
        providers::RECORD,
        serde_json::to_vec(&record).unwrap(),
        0o600,
    );
}

pub(in crate::uninstall) fn write_dependency_record(
    r: &Root<'_>,
    backend: &str,
    packages: &BTreeMap<&str, &str>,
) {
    write_mode(
        r,
        dependencies::RECORD,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "backend": backend,
            "packages": packages
        }))
        .unwrap(),
        0o600,
    );
}

pub(in crate::uninstall) fn hardware_fix_record(
    applied: &[(&str, &[(&str, String)])],
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for &(name, files) in applied {
        let file_map: serde_json::Map<String, serde_json::Value> = files
            .iter()
            .map(|(path, sha)| ((*path).to_owned(), serde_json::Value::String(sha.clone())))
            .collect();
        map.insert(
            name.to_owned(),
            serde_json::json!({
                "source_sha256": "00",
                "state": "complete",
                "files": file_map,
            }),
        );
    }
    serde_json::json!({"version": 1, "sources": {}, "applied": map})
}

pub(in crate::uninstall) fn write_hardware_fix_record(r: &Root<'_>, record: &serde_json::Value) {
    write(
        r,
        footprint::HARDWARE_FIXES_RECORD,
        serde_json::to_vec(record).unwrap(),
    );
}

#[track_caller]
pub(in crate::uninstall) fn plan_row<'a>(plan: &'a Plan, path: &str) -> &'a Row {
    plan.rows
        .iter()
        .find(|row| row.path == path)
        .unwrap_or_else(|| panic!("missing footprint row for {path}"))
}

pub(in crate::uninstall) struct UninstallFixture {
    pub(in crate::uninstall) tmp: tempfile::TempDir,
}

impl UninstallFixture {
    pub(in crate::uninstall) fn bare() -> Self {
        Self {
            tmp: tempfile::tempdir().unwrap(),
        }
    }

    pub(in crate::uninstall) fn installed() -> Self {
        let fx = Self::bare();
        install(fx.path());
        fx
    }

    pub(in crate::uninstall) fn arch_installed() -> Self {
        let fx = Self::installed();
        fx.write("/etc/os-release", "ID=arch\n");
        fx
    }

    pub(in crate::uninstall) fn path(&self) -> &Path {
        self.tmp.path()
    }

    pub(in crate::uninstall) fn root(&self) -> Root<'_> {
        root(self.path())
    }

    pub(in crate::uninstall) fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        write(&self.root(), path, bytes);
    }

    pub(in crate::uninstall) fn write_files(&self, files: &[(&str, &[u8])]) {
        write_files(&self.root(), files);
    }

    pub(in crate::uninstall) fn write_mode(&self, path: &str, bytes: impl AsRef<[u8]>, mode: u32) {
        write_mode(&self.root(), path, bytes, mode);
    }

    pub(in crate::uninstall) fn symlink(&self, target: &str, link_path: &str) {
        symlink_in(&self.root(), target, link_path);
    }

    pub(in crate::uninstall) fn chmod(&self, path: &str, mode: u32) {
        chmod(&self.root(), path, mode);
    }

    pub(in crate::uninstall) fn remove_file(&self, path: &str) {
        fs::remove_file(self.root().at(path).unwrap()).unwrap();
    }

    pub(in crate::uninstall) fn exists(&self, path: &str) -> bool {
        self.root().exists(path).unwrap()
    }

    pub(in crate::uninstall) fn at_exists(&self, path: &str) -> bool {
        self.root().at(path).unwrap().exists()
    }

    pub(in crate::uninstall) fn read(&self, path: &str) -> Vec<u8> {
        fs::read(self.root().at(path).unwrap()).unwrap()
    }

    pub(in crate::uninstall) fn tree(&self) -> BTreeMap<String, Vec<u8>> {
        tree(&self.root())
    }

    pub(in crate::uninstall) fn model(&self) -> Model<'_> {
        Model::new(self.path())
    }

    pub(in crate::uninstall) fn pacman_claim(&self, database: &str, name: &str, version: &str) {
        pacman_claim(&self.root(), database, name, version);
    }

    pub(in crate::uninstall) fn replacement_record(&self, state: &str, automatic: bool) {
        replacement_record(&self.root(), state, automatic);
    }

    pub(in crate::uninstall) fn run(
        &self,
        options: &Options,
        host: &mut impl Host,
    ) -> (i32, String) {
        run_with_host(self.path(), options, host)
    }

    pub(in crate::uninstall) fn run_fresh(&self, options: &Options) -> (i32, String) {
        run_with_host(self.path(), options, &mut self.model())
    }

    #[track_caller]
    pub(in crate::uninstall) fn assert_ok(
        &self,
        options: &Options,
        host: &mut impl Host,
    ) -> String {
        let (status, printed) = self.run(options, host);
        assert_eq!(status, 0, "{printed}");
        printed
    }

    #[track_caller]
    pub(in crate::uninstall) fn assert_refuses_unchanged(
        &self,
        options: &Options,
        host: &mut Model<'_>,
    ) -> String {
        let before = self.tree();
        let (status, printed) = self.run(options, host);
        assert_eq!(status, 75, "{printed}");
        assert_eq!(self.tree(), before);
        assert!(host.changes.is_empty());
        printed
    }
}

pub(in crate::uninstall) struct InactiveHost;
impl Host for InactiveHost {
    fn command(&mut self, program: &str, arguments: &[&str], _changes: bool) -> Result<String> {
        if program == crate::SYSTEMCTL_PATH && arguments.first() == Some(&"show") {
            return Ok("inactive\n".to_owned());
        }
        Ok(String::new())
    }
}

pub(in crate::uninstall) struct Model<'a> {
    pub(in crate::uninstall) root: Root<'a>,
    pub(in crate::uninstall) changes: Vec<String>,
    pub(in crate::uninstall) states: BTreeMap<String, String>,
    pub(in crate::uninstall) logins: String,
    pub(in crate::uninstall) login_detail: String,
    pub(in crate::uninstall) launchers: String,
    pub(in crate::uninstall) reverse: String,
    pub(in crate::uninstall) fail: Option<String>,
    pub(in crate::uninstall) simulation: String,
    pub(in crate::uninstall) provider_simulation: String,
    pub(in crate::uninstall) simulation_error: bool,
    pub(in crate::uninstall) dpkg_busy: bool,
    pub(in crate::uninstall) pacman_config: BTreeMap<String, String>,
    pub(in crate::uninstall) checks: usize,
    pub(in crate::uninstall) on_recheck: Option<Box<dyn FnOnce() + 'a>>,
}

impl<'a> Model<'a> {
    pub(in crate::uninstall) fn new(path: &'a Path) -> Self {
        fixture_identity(path);
        Self {
            root: root(path),
            changes: Vec::new(),
            states: BTreeMap::new(),
            logins: String::new(),
            login_detail: String::new(),
            launchers: String::new(),
            reverse: String::new(),
            fail: None,
            simulation: String::new(),
            provider_simulation: String::new(),
            simulation_error: false,
            dpkg_busy: false,
            pacman_config: BTreeMap::from([
                ("RootDir".to_owned(), "/\n".to_owned()),
                ("DBPath".to_owned(), "/var/lib/pacman/\n".to_owned()),
                ("HoldPkg".to_owned(), String::new()),
                ("IgnorePkg".to_owned(), String::new()),
                ("IgnoreGroup".to_owned(), String::new()),
            ]),
            checks: 0,
            on_recheck: None,
        }
    }

    fn remove_package_namespace(&mut self) -> Result<()> {
        let entry = self.root.at(SESSION)?;
        if entry.exists() {
            fs::remove_file(entry)?;
        }
        // The native package's prerm unloads its own profile before dpkg or
        // pacman removes payload files. This is not a controller deletion.
        let profile = crate::locations::USER_NAMESPACE_PROFILE_PATH;
        if self.root.exists(profile)? {
            let loaded = self
                .root
                .regular("/sys/kernel/security/apparmor/profiles", CONFIG_LIMIT)?;
            if loaded.is_some_and(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .any(|line| line.starts_with("seeddesk-host-userns ("))
            }) {
                self.command(
                    crate::system_executables::APPARMOR_PARSER_PATH,
                    &["--remove", "--skip-cache", profile],
                    true,
                )?;
                assert!(self.root.exists(profile)?);
            }
            fs::remove_file(self.root.at(profile)?)?;
        }
        let wrapper = self.root.at(USER_NAMESPACE_EXEC)?;
        if wrapper.exists() {
            fs::remove_file(wrapper)?;
        }
        let directory = self.root.at(crate::locations::USER_NAMESPACE_DIRECTORY)?;
        if directory.is_dir() && fs::read_dir(&directory)?.next().is_none() {
            fs::remove_dir(directory)?;
        }
        Ok(())
    }
}

impl Host for Model<'_> {
    fn command(&mut self, program: &str, args: &[&str], changes: bool) -> Result<String> {
        if !changes && args.last() == Some(&"seeddesk-background-work.service") {
            self.checks += 1;
            if self.checks == 2 {
                if let Some(action) = self.on_recheck.take() {
                    action();
                }
            }
        }
        if changes {
            let call = format!("{program} {}", args.join(" "));
            if self
                .fail
                .as_deref()
                .is_some_and(|needle| call.contains(needle))
            {
                bail!("injected command failure: {call}");
            }
            self.changes.push(call);
            if program == APT {
                if args.contains(&"install") {
                    ensure!(
                        self.root.exists(providers::RECORD)?,
                        "restoration evidence was removed before the package transaction"
                    );
                }
                ensure!(
                    !self.dpkg_busy
                        || args
                            .windows(2)
                            .any(|pair| pair == ["-o", "DPkg::Lock::Timeout=600"]),
                    "dpkg is busy and apt was not asked to wait"
                );
                if args.contains(&"seeddesk-host-install") {
                    self.remove_package_namespace()?;
                }
                write(&self.root, "/var/lib/dpkg/status", b"");
            }
            if program == PACMAN {
                if args.contains(&"seeddesk-host-install") {
                    self.remove_package_namespace()?;
                }
                let database = args.windows(2).find(|pair| pair[0] == "--dbpath").unwrap()[1];
                for directory in self.root.children(&format!("{database}/local"))? {
                    let name = Path::new(&directory).file_name().unwrap().to_string_lossy();
                    if CLAIMS
                        .iter()
                        .any(|claim| name.starts_with(&format!("{claim}-")))
                    {
                        fs::remove_dir_all(self.root.at(&directory)?)?;
                    }
                }
            }
            return Ok(String::new());
        }
        if program == PACMAN_CONF {
            return self
                .pacman_config
                .get(args[0])
                .cloned()
                .context("pacman configuration query failed");
        }
        if matches!(program, APT | PACMAN) {
            ensure!(!self.simulation_error, "apt simulation failed");
            return Ok(if args.contains(&"install") {
                self.provider_simulation.clone()
            } else {
                self.simulation.clone()
            });
        }
        match args[0] {
            "show" if args.contains(&"--property=Before") => {
                Ok("sockets.target shutdown.target\n".to_owned())
            }
            "show" if args.contains(&"--property=Requires") => {
                Ok(if *args.last().unwrap() == "other.service" {
                    "Requires=seeddesk-launcher.socket\n".to_owned()
                } else {
                    "Requires=sockets.target\nAfter=sockets.target seeddesk-launcher.socket\n"
                        .to_owned()
                })
            }
            "show" => Ok(self
                .states
                .get(*args.last().unwrap())
                .cloned()
                .unwrap_or_else(|| "inactive\n".to_owned())),
            "list-units" => Ok(self.launchers.clone()),
            "list-sessions" => Ok(self.logins.clone()),
            "show-session" => Ok(self.login_detail.clone()),
            "list-dependencies" => Ok(self.reverse.clone()),
            _ => bail!("unexpected command in test: {program} {args:?}"),
        }
    }
}

/// Exercise the real uninstall plan/apply against NSS identities and group
/// mutations, while the ordinary model supplies systemd/package observations.
pub(in crate::uninstall) struct GroupHost<'a> {
    pub(in crate::uninstall) base: Model<'a>,
    pub(in crate::uninstall) audio: bool,
    pub(in crate::uninstall) render: bool,
    pub(in crate::uninstall) gid: u32,
    pub(in crate::uninstall) account: String,
    pub(in crate::uninstall) fail_delete: bool,
}

impl Host for GroupHost<'_> {
    fn command(&mut self, program: &str, args: &[&str], changes: bool) -> Result<String> {
        if program == crate::device_groups::GETENT {
            assert!(!changes);
            return match args[0] {
                "passwd" => Ok(format!(
                    "{}:x:1000:1000:Fixture:/home/fixture:/bin/sh\n",
                    self.account
                )),
                "group" => Ok(format!(
                    "{}:x:{}:{}\n",
                    args[1],
                    if args[1] == "audio" { 29 } else { self.gid },
                    if (args[1] == "audio" && self.audio) || (args[1] == "render" && self.render) {
                        "fixture"
                    } else {
                        ""
                    }
                )),
                _ => bail!("unexpected NSS lookup"),
            };
        }
        if program == crate::device_groups::GPASSWD {
            assert!(changes);
            assert_eq!(&args[..3], &["--delete", "fixture", "--"]);
            let record = crate::device_groups::read_record(self.base.root.path, owner)?.unwrap();
            assert_eq!(
                record
                    .entries
                    .iter()
                    .find(|e| e.group == args[3])
                    .unwrap()
                    .state,
                crate::device_groups::State::Pending
            );
            ensure!(!self.fail_delete, "injected group deletion failure");
            if args[3] == "audio" {
                self.audio = false;
            } else {
                self.render = false;
            }
            self.base
                .changes
                .push(format!("{program} {}", args.join(" ")));
            return Ok(String::new());
        }
        self.base.command(program, args, changes)
    }
}

pub(in crate::uninstall) fn group_entry(
    group: &str,
    state: crate::device_groups::State,
) -> crate::device_groups::Entry {
    crate::device_groups::Entry {
        user: "fixture".to_owned(),
        uid: 1000,
        group: group.to_owned(),
        gid: if group == "audio" { 29 } else { 107 },
        state,
        boot_id: "fixture-boot".to_owned(),
    }
}

pub(in crate::uninstall) fn group_fixture(
    path: &Path,
    entries: Vec<crate::device_groups::Entry>,
) -> GroupHost<'_> {
    install(path);
    let record = crate::device_groups::Record {
        version: 1,
        entries,
    };
    write_mode(
        &root(path),
        crate::device_groups::RECORD,
        serde_json::to_vec(&record).unwrap(),
        0o600,
    );
    GroupHost {
        base: Model::new(path),
        audio: true,
        render: true,
        gid: 107,
        account: "fixture".to_owned(),
        fail_delete: false,
    }
}

// Both native fixture formats run the same scenarios on every host.
pub(in crate::uninstall) type DependencyPackages = BTreeMap<String, (String, bool, bool)>;

#[derive(Clone, Copy)]
pub(in crate::uninstall) struct DependencyFixture {
    pub(in crate::uninstall) backend: Backend,
    pub(in crate::uninstall) id: &'static str,
    pub(in crate::uninstall) tool: &'static str,
    pub(in crate::uninstall) prefix: &'static str,
    pub(in crate::uninstall) publish: fn(&Root<'_>, &DependencyPackages),
}

pub(in crate::uninstall) fn dependency_fixtures() -> [DependencyFixture; 2] {
    [
        DependencyFixture {
            backend: Backend::Dpkg,
            id: "dpkg",
            tool: APT,
            prefix: "Purg ",
            publish: dpkg_dependencies_fixture,
        },
        DependencyFixture {
            backend: Backend::Pacman,
            id: "pacman",
            tool: PACMAN,
            prefix: "",
            publish: pacman_dependencies_fixture,
        },
    ]
}

pub(in crate::uninstall) fn dpkg_fixture() -> DependencyFixture {
    dependency_fixtures()[0]
}

fn dpkg_dependencies_fixture(root: &Root<'_>, packages: &DependencyPackages) {
    let text: String = packages
        .iter()
        .map(|(name, (version, _, held))| {
            format!(
                "Package: {name}\nStatus: {} ok installed\nVersion: {version}\n\n",
                if *held { "hold" } else { "install" }
            )
        })
        .collect();
    write(root, "/var/lib/dpkg/status", text);
}

fn pacman_dependencies_fixture(root: &Root<'_>, packages: &DependencyPackages) {
    let local = root.at("/var/lib/pacman/local").unwrap();
    if local.exists() {
        fs::remove_dir_all(&local).unwrap();
    }
    fs::create_dir_all(&local).unwrap();
    for (name, (version, automatic, _)) in packages {
        write(
            root,
            &format!("/var/lib/pacman/local/{name}-{version}/desc"),
            format!(
                "%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%REASON%\n{}\n",
                u8::from(*automatic)
            ),
        );
    }
}

pub(in crate::uninstall) struct DependencyModel<'a> {
    pub(in crate::uninstall) model: Model<'a>,
    pub(in crate::uninstall) fixture: DependencyFixture,
    pub(in crate::uninstall) installed: DependencyPackages,
    // A consumer needs one member of each provider group.
    pub(in crate::uninstall) requirements: BTreeMap<String, Vec<Vec<String>>>,
    pub(in crate::uninstall) extra_removal: bool,
    pub(in crate::uninstall) projection_extra: String,
    pub(in crate::uninstall) calls: Vec<Vec<String>>,
    // The root controller this uninstall runs as.
    pub(in crate::uninstall) controller: &'static str,
}

impl<'a> DependencyModel<'a> {
    pub(in crate::uninstall) fn new(path: &'a Path, fixture: DependencyFixture) -> Self {
        let mut model = Model::new(path);
        model
            .pacman_config
            .insert("HoldPkg".to_owned(), "held\n".to_owned());
        Self {
            model,
            fixture,
            installed: BTreeMap::new(),
            requirements: BTreeMap::new(),
            extra_removal: false,
            projection_extra: String::new(),
            calls: Vec::new(),
            controller: TRUSTED_CONTROLLER_PATH,
        }
    }

    pub(in crate::uninstall) fn publish(&self) {
        (self.fixture.publish)(&self.model.root, &self.installed);
    }

    pub(in crate::uninstall) fn record(&self, names: &[&str]) {
        let packages: BTreeMap<_, _> = names.iter().map(|name| (*name, "1-1")).collect();
        self.record_versions(&packages);
    }

    pub(in crate::uninstall) fn record_versions(&self, packages: &BTreeMap<&str, &str>) {
        write_dependency_record(&self.model.root, self.fixture.id, packages);
    }

    pub(in crate::uninstall) fn add(
        &mut self,
        name: &str,
        version: &str,
        automatic: bool,
        held: bool,
    ) {
        self.installed
            .insert(name.to_owned(), (version.to_owned(), automatic, held));
    }

    pub(in crate::uninstall) fn requires(&mut self, consumer: &str, providers: &[&str]) {
        self.requirements
            .entry(consumer.to_owned())
            .or_default()
            .push(providers.iter().map(|name| (*name).to_owned()).collect());
    }

    pub(in crate::uninstall) fn inventory(&mut self) -> packages::Inventory {
        let r = root(self.model.root.path);
        packages::inventory(&r, self).unwrap().unwrap()
    }

    pub(in crate::uninstall) fn plan(
        &mut self,
        inventory: &packages::Inventory,
        claims: &[String],
        restoration: Option<(&providers::Replacement, &str)>,
    ) -> dependencies::Plan {
        let r = root(self.model.root.path);
        dependencies::plan(&r, inventory, claims, restoration, self)
    }

    pub(in crate::uninstall) fn apply_plan(
        &mut self,
        inventory: &packages::Inventory,
        plan: &dependencies::Plan,
    ) -> Result<Vec<String>> {
        let r = root(self.model.root.path);
        let mut completed = Vec::new();
        dependencies::apply(&r, inventory, plan, self, &mut completed)?;
        Ok(completed)
    }

    pub(in crate::uninstall) fn run_tty(
        &mut self,
        options: &Options,
        input: &[u8],
    ) -> (i32, String) {
        let r = root(self.model.root.path);
        run_with_tty(&r, options, self, true, input)
    }
}

impl Host for DependencyModel<'_> {
    fn controller(&self) -> Result<&'static str> {
        Ok(self.controller)
    }

    fn command(&mut self, program: &str, args: &[&str], changes: bool) -> Result<String> {
        if program == "/usr/bin/apt-mark" {
            assert_eq!(args, ["showauto"]);
            return Ok(self
                .installed
                .iter()
                .filter(|(_, (_, automatic, _))| *automatic)
                .map(|(name, _)| format!("{name}\n"))
                .collect());
        }
        if program != self.fixture.tool {
            return self.model.command(program, args, changes);
        }
        self.calls
            .push(args.iter().map(|arg| (*arg).to_owned()).collect());
        if changes
            && self
                .model
                .fail
                .as_deref()
                .is_some_and(|needle| args.join(" ").contains(needle))
        {
            bail!("injected package removal failure: {}", args.join(" "));
        }
        let restoring = args.contains(&"install");
        let arguments = &args[args.iter().position(|arg| *arg == "--").unwrap() + 1..];
        let targets: Vec<_> = arguments
            .iter()
            .filter_map(|name| {
                if restoring {
                    name.strip_suffix('-')
                } else {
                    Some(*name)
                }
            })
            .collect();
        let mut projected = self.installed.clone();
        for name in &targets {
            projected.remove(*name);
        }
        if restoring {
            projected.insert(
                "apport-core-dump-handler".to_owned(),
                ("1-1".to_owned(), args.contains(&"--mark-auto"), false),
            );
        }
        for (consumer, groups) in &self.requirements {
            if !projected.contains_key(consumer) {
                continue;
            }
            for group in groups {
                if group
                    .iter()
                    .any(|provider| projected.contains_key(provider))
                {
                    continue;
                }
                // Model APT's alternative-provider installation as well as a
                // native refusal. Neither may authorize dependency cleanup.
                if !changes
                    && self.fixture.backend == Backend::Dpkg
                    && group.iter().any(|name| name == "apport-core-dump-handler")
                {
                    return Ok(
                        "Inst apport-core-dump-handler (1-1)\nRemv systemd-coredump [1-1]\n"
                            .to_owned(),
                    );
                }
                bail!("removal breaks dependency required by {consumer}");
            }
        }
        if restoring {
            // The separate APT restoration owns the provider, while dependency
            // cleanup uses the same live fixture database afterward.
            assert_eq!(self.fixture.backend, Backend::Dpkg);
            let mut output = self.model.command(program, args, changes)?;
            if changes {
                self.installed = projected;
                self.publish();
            } else {
                for name in targets.iter().filter(|name| **name != "systemd-coredump") {
                    output.push_str(&format!("Purg {name}\n"));
                }
                if targets
                    .iter()
                    .any(|name| *name != "systemd-coredump" && !CLAIMS.contains(name))
                {
                    output.push_str(&self.projection_extra);
                }
            }
            return Ok(output);
        }
        if changes {
            self.installed = projected;
            self.publish();
            self.model
                .changes
                .push(format!("{program} {}", args.join(" ")));
            Ok(String::new())
        } else {
            let mut text: String = targets
                .iter()
                .map(|name| format!("{}{name}\n", self.fixture.prefix))
                .collect();
            if self.extra_removal {
                text.push_str(&format!("{}foreign\n", self.fixture.prefix));
            }
            Ok(text)
        }
    }
}

/// dnf answers every query through commands; the rpm database file is only
/// discovery evidence. Unexpected commands fail the fixture.
pub(in crate::uninstall) struct DnfHost {
    pub(in crate::uninstall) replies: BTreeMap<String, Result<String, String>>,
    pub(in crate::uninstall) calls: Vec<String>,
}

impl DnfHost {
    pub(in crate::uninstall) fn new(rows: &str, locks: &str, main: &str) -> Self {
        let mut replies = BTreeMap::new();
        let query =
            "/usr/bin/dnf --quiet repoquery --installed --queryformat=%{name}\t%{evr}\t%{reason}\n";
        replies.insert(format!("{query} {}", CLAIMS.join(" ")), Ok(rows.to_owned()));
        replies.insert(format!("{query} leaf"), Ok(rows.to_owned()));
        replies.insert(
            "/usr/bin/dnf --quiet versionlock list".to_owned(),
            Ok(locks.to_owned()),
        );
        replies.insert(
            "/usr/bin/dnf --dump-main-config".to_owned(),
            Ok(main.to_owned()),
        );
        Self {
            replies,
            calls: Vec::new(),
        }
    }
}

impl Host for DnfHost {
    fn command(&mut self, program: &str, args: &[&str], _changes: bool) -> Result<String> {
        let call = format!("{program} {}", args.join(" "));
        self.calls.push(call.clone());
        match self.replies.get(&call) {
            Some(Ok(output)) => Ok(output.clone()),
            Some(Err(error)) => bail!("{error}"),
            None => bail!("unexpected fixture command: {call:?}"),
        }
    }
}

/// dnf removes a package together with every installed package requiring it,
/// as "Removing dependent packages:", like Fedora's -devel cycles.
pub(in crate::uninstall) struct DnfDependencyHost {
    pub(in crate::uninstall) installed: BTreeMap<&'static str, &'static str>,
    pub(in crate::uninstall) requires: BTreeMap<&'static str, Vec<&'static str>>,
    pub(in crate::uninstall) removals: Vec<Vec<String>>,
}

impl DnfDependencyHost {
    fn dependents(&self, targets: &[&str]) -> BTreeSet<&'static str> {
        let mut removed: BTreeSet<&str> = targets.iter().copied().collect();
        loop {
            let more: Vec<_> = self
                .requires
                .iter()
                .filter(|(consumer, providers)| {
                    !removed.contains(*consumer)
                        && providers.iter().any(|name| removed.contains(name))
                })
                .map(|(consumer, _)| *consumer)
                .collect();
            if more.is_empty() {
                break;
            }
            removed.extend(more);
        }
        removed
            .into_iter()
            .filter(|name| !targets.contains(name))
            .filter_map(|name| self.installed.get_key_value(name).map(|(name, _)| *name))
            .collect()
    }
}

impl Host for DnfDependencyHost {
    fn command(&mut self, program: &str, args: &[&str], changes: bool) -> Result<String> {
        if program == "/usr/bin/ldconfig" {
            return Ok(String::new());
        }
        assert_eq!(program, "/usr/bin/dnf");
        match args {
            ["--quiet", "versionlock", "list"] | ["--dump-main-config"] => Ok(String::new()),
            ["--quiet", "repoquery", "--installed", _, names @ ..] => Ok(names
                .iter()
                .filter_map(|name| {
                    self.installed
                        .get(name)
                        .map(|reason| format!("{name}\t1-1\t{reason}\n"))
                })
                .collect()),
            ["--assumeyes", rest @ ..] => {
                let simulate = rest.first() == Some(&"--setopt=tsflags=test");
                let names: Vec<&str> = rest[if simulate { 3 } else { 2 }..].to_vec();
                let dependents = self.dependents(&names);
                if changes {
                    assert!(!simulate);
                    assert!(dependents.is_empty(), "a removal left out {dependents:?}");
                    for name in &names {
                        self.installed.remove(*name);
                    }
                    self.removals
                        .push(names.iter().map(|name| (*name).to_owned()).collect());
                    return Ok(String::new());
                }
                let mut text = "Package Arch Version Repository Size\nRemoving:\n".to_owned();
                for name in &names {
                    text.push_str(&format!(" {name} x86_64 1-1 fedora 1 KiB\n"));
                }
                if !dependents.is_empty() {
                    text.push_str("Removing dependent packages:\n");
                    for name in &dependents {
                        text.push_str(&format!(" {name} x86_64 1-1 fedora 1 KiB\n"));
                    }
                }
                text.push_str("\nTransaction Summary:\n");
                Ok(text)
            }
            _ => bail!("unexpected fixture command: {program} {args:?}"),
        }
    }
}

#[track_caller]
pub(in crate::uninstall) fn assert_symlink_replacement_never_traversed() -> String {
    let tmp = tempfile::tempdir().unwrap();
    let parent = File::open(tmp.path()).unwrap();
    fs::create_dir(tmp.path().join("tree")).unwrap();
    fs::create_dir(tmp.path().join("outside")).unwrap();
    seeddesk_root_atomic_file::write(tmp.path().join("outside/keep"), b"untouched").unwrap();
    let mut removed = Vec::new();
    let result = remove_at_with(
        &parent,
        std::ffi::OsStr::new("tree"),
        "/tree",
        &mut removed,
        &mut |_, _, _| {
            fs::rename(tmp.path().join("tree"), tmp.path().join("old-tree"))?;
            symlink(tmp.path().join("outside"), tmp.path().join("tree"))?;
            Ok(())
        },
    );
    let error = result.unwrap_err().to_string();
    assert!(removed.is_empty());
    assert_eq!(
        fs::read(tmp.path().join("outside/keep")).unwrap(),
        b"untouched"
    );
    error
}

#[track_caller]
pub(in crate::uninstall) fn assert_recorded_hardware_fix_drop_ins_behavior(
    r: &Root<'_>,
    check_disable_keep_record: bool,
) {
    let written = b"# SeedDesk hardware fix yoga\nblacklist clevo_xsm_wmi\n";
    write_files(
        r,
        &[
            ("/etc/modprobe.d/seeddesk-fix-yoga.conf", written),
            (
                "/etc/udev/rules.d/90-seeddesk-fix-yoga.rules",
                b"# edited\n",
            ),
        ],
    );
    let record = hardware_fix_record(&[(
        "yoga",
        &[
            (
                "etc/modprobe.d/seeddesk-fix-yoga.conf",
                footprint::sha256(written),
            ),
            (
                "etc/udev/rules.d/90-seeddesk-fix-yoga.rules",
                footprint::sha256(b"original\n"),
            ),
        ],
    )]);
    write_hardware_fix_record(r, &record);
    let options = Options::default();
    let mut plan = Plan::empty(&options);
    plan_hardware_fixes(r, &options, &mut plan).unwrap();
    let decided: Vec<(&str, bool)> = plan
        .rows
        .iter()
        .map(|row| (row.path.as_str(), row.remove))
        .collect();
    assert_eq!(
        decided,
        [
            ("/etc/modprobe.d/seeddesk-fix-yoga.conf", true),
            ("/etc/udev/rules.d/90-seeddesk-fix-yoga.rules", false),
        ]
    );
    assert!(
        plan.keep_fix_record,
        "retaining an edited hardware-fix drop-in must also retain hardware-fixes-v1.json"
    );

    // A record naming anything but a fix drop-in authorizes nothing.
    let forged = hardware_fix_record(&[("yoga", &[("etc/passwd", "00".to_owned())])]);
    write_hardware_fix_record(r, &forged);
    let mut plan = Plan::empty(&options);
    assert!(plan_hardware_fixes(r, &options, &mut plan).is_err());
    assert!(plan.rows.is_empty());

    let disabled = opts_disable();
    write_hardware_fix_record(r, &record);
    let mut plan = Plan::empty(&disabled);
    plan_hardware_fixes(r, &disabled, &mut plan).unwrap();
    assert!(plan.rows.iter().all(|row| !row.remove));
    if check_disable_keep_record {
        assert!(plan.keep_fix_record);
    }
}
