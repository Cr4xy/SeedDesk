//! The compiler store only the host manager writes. No candidate program runs
//! while preparing it; rustup itself checks the HTTPS manifest and downloads.

use super::*;

const TOOLCHAIN_ENV: &str = "SEEDDESK_MERGE_TOOLCHAIN_ROOT";
const MAX_PIN_BYTES: u64 = 16 * 1024;
pub(super) const SYSTEM_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

// The selector list and its verified choice are shared with the controller's
// preflight in the core.
pub(super) use seeddesk_core::rust_toolchain_selector::{protected_rustup, RustupSelector};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ToolchainPin {
    pub(super) channel: String,
    #[serde(default = "minimal_profile")]
    profile: String,
    #[serde(default)]
    components: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) targets: Vec<String>,
}

fn minimal_profile() -> String {
    "minimal".into()
}

fn is_valid_target_name(name: &str) -> bool {
    // rustup treats "all" as a wildcard installing every available target.
    !name.is_empty()
        && name.len() <= 64
        && name != "all"
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !matches!(name.as_bytes()[0], b'-' | b'_')
}

impl ToolchainPin {
    fn validate(&mut self) -> Result<()> {
        let parts = self.channel.split('.').collect::<Vec<_>>();
        ensure!(
            parts.len() == 3
                && parts
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
            "rust-toolchain.toml must pin an exact Rust release"
        );
        ensure!(
            matches!(self.profile.as_str(), "minimal" | "default" | "complete"),
            "rust-toolchain.toml names an unsupported profile"
        );
        ensure!(
            self.components.iter().all(|name| {
                !name.is_empty()
                    && name.len() <= 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && name.as_bytes()[0] != b'-'
            }),
            "rust-toolchain.toml names an invalid component"
        );
        ensure!(
            self.targets.iter().all(|name| is_valid_target_name(name)),
            "rust-toolchain.toml names an invalid target"
        );
        // These tools are needed even if a candidate accidentally omits one.
        self.components
            .extend(["clippy".into(), "rustfmt".into(), "llvm-tools".into()]);
        self.components.sort();
        self.components.dedup();
        self.targets.sort();
        self.targets.dedup();
        Ok(())
    }
}

pub(super) fn read_toolchain_pin(worktree: &Path) -> Result<ToolchainPin> {
    let mut bytes = Vec::new();
    // The candidate wrote the pin: opened without waiting, through no link.
    let (file, _) =
        seeddesk_core::beneath::open_regular_file(worktree, Path::new("rust-toolchain.toml"))
            .context("read the candidate's pinned Rust toolchain")?;
    file.take(MAX_PIN_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PIN_BYTES,
        "the toolchain pin is too large"
    );
    type CachedPin = (Vec<u8>, ToolchainPin);
    static CACHE: std::sync::OnceLock<Mutex<Option<CachedPin>>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Some((content, pin)) = &*cache
        .lock()
        .map_err(|_| anyhow!("toolchain pin cache lock failed"))?
    {
        if content == &bytes {
            return Ok(pin.clone());
        }
    }
    // Parse with system python3 -I; candidate checkout scripts must not run outside the sandbox.
    let mut command = Command::new("/usr/bin/python3");
    command.env_clear().current_dir("/").env("PATH", SYSTEM_PATH).args([
        "-I", "-c",
        "import json,sys,tomllib; d=tomllib.loads(sys.stdin.buffer.read().decode()); assert set(d)=={'toolchain'}; print(json.dumps(d['toolchain']))",
    ]);
    let output = run_bounded_command_with_input(
        &mut command,
        Some(bytes.clone()),
        CONTROLLER_TIMEOUT,
        MAX_PIN_BYTES as usize,
        "read the Rust toolchain pin",
    )?;
    ensure!(
        output.status.success(),
        "rust-toolchain.toml could not be parsed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut pin: ToolchainPin = serde_json::from_slice(&output.stdout)
        .context("rust-toolchain.toml contains unsupported settings")?;
    ensure!(
        String::from_utf8(bytes.clone())?
            .lines()
            .filter(|line| { *line == format!("channel = {:?}", pin.channel) })
            .count()
            == 1,
        "the pinned release must be on one channel line of its own"
    );
    pin.validate()?;
    *cache
        .lock()
        .map_err(|_| anyhow!("toolchain pin cache lock failed"))? = Some((bytes, pin.clone()));
    Ok(pin)
}

/// Anchored under git_common_directory (ignoring --state-dir) so sandboxes mask it consistently.
pub(super) fn toolchain_store(paths: &ManagerPaths) -> PathBuf {
    paths
        .git_common_directory
        .join("seeddesk/merge-manager/toolchains")
}

#[derive(Clone, Debug)]
pub(super) struct ProtectedToolchain {
    pub(super) root: PathBuf,
    pub(super) bin: PathBuf,
    channel: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolchainReceipt {
    schema: u32,
    pin: ToolchainPin,
    name: String,
}

pub(super) fn pin_directory(store: &Path, pin: &ToolchainPin) -> Result<PathBuf> {
    let digest = seeddesk_core::digest::hex(Sha256::digest(serde_json::to_vec(pin)?));
    Ok(store.join(digest))
}

pub(super) fn installed_toolchain(root: &Path, pin: &ToolchainPin) -> Result<ProtectedToolchain> {
    require_owned_real_directory(root, "protected Rust installation")?;
    let receipt_path = root.join("ready.json");
    #[allow(clippy::disallowed_methods)]
    // host-open: the protected toolchain store, which every sandbox masks or sees read-only
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&receipt_path)
        .context("the protected Rust toolchain has no completed installation")?;
    ensure!(
        file.metadata()?.is_file(),
        "the Rust installation receipt is not a file"
    );
    let receipt: ToolchainReceipt = serde_json::from_reader(file.take(MAX_PIN_BYTES))?;
    ensure!(
        receipt.schema == 1 && receipt.pin == *pin,
        "the protected Rust toolchain does not match the pin"
    );
    ensure!(
        receipt.name.starts_with(&format!("{}-", pin.channel))
            && receipt
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.'),
        "the installed toolchain has an invalid name"
    );
    let rustup = root.join("rustup");
    let tools = rustup.join("toolchains");
    let toolchain = tools.join(&receipt.name);
    let bin = toolchain.join("bin");
    for directory in [&rustup, &tools, &toolchain, &bin, &root.join("cargo")] {
        require_owned_real_directory(directory, "protected toolchain directory")?;
    }
    for name in ["cargo", "rustc", "rustfmt", "clippy-driver"] {
        let metadata = fs::symlink_metadata(bin.join(name))?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.permissions().mode() & 0o111 != 0,
            "the protected toolchain is missing {name}"
        );
    }
    if !pin.targets.is_empty() {
        let lib = toolchain.join("lib");
        let rustlib = lib.join("rustlib");
        for directory in [&lib, &rustlib] {
            require_owned_real_directory(directory, "protected toolchain directory")?;
        }
        for target in &pin.targets {
            ensure!(
                is_valid_target_name(target),
                "the protected toolchain pin names an invalid target"
            );
            let target_dir = rustlib.join(target);
            let target_lib = target_dir.join("lib");
            for directory in [&target_dir, &target_lib] {
                require_owned_real_directory(directory, "protected toolchain target directory")?;
            }
        }
    }
    Ok(ProtectedToolchain {
        root: root.to_path_buf(),
        bin,
        channel: pin.channel.clone(),
    })
}

pub(super) fn selected_toolchain(paths: &ManagerPaths) -> Result<ProtectedToolchain> {
    let pin = read_toolchain_pin(&paths.scratch_worktree)?;
    installed_toolchain(&pin_directory(&toolchain_store(paths), &pin)?, &pin)
        .context("validation refused: the pinned protected Rust toolchain is unavailable; no account toolchain is used")
}

/// Installation is transactional: failed downloads leave no usable receipt.
/// The injected installer makes pin changes and refusals deterministic to test.
pub(super) fn prepare_toolchain_with(
    paths: &ManagerPaths,
    pin: &ToolchainPin,
    install: impl FnOnce(&ToolchainPin, &Path) -> Result<String>,
) -> Result<ProtectedToolchain> {
    let store = toolchain_store(paths);
    // Validate each ancestor rather than following a symlink into chat storage.
    for directory in [
        &paths.git_common_directory,
        &paths.shared_state_directory,
        &paths.shared_state_directory.join("merge-manager"),
        &store,
    ] {
        fs::create_dir_all(directory)?;
        require_owned_real_directory(directory, "protected Rust toolchain store")?;
    }
    let root = pin_directory(&store, pin)?;
    if installed_toolchain(&root, pin).is_ok() {
        prune_toolchains(&store, &root)?;
        return installed_toolchain(&root, pin);
    }
    let staging = store.join(format!("install-{}", Uuid::new_v4()));
    fs::create_dir(&staging)?;
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o700))?;
    let result = (|| {
        let name = install(pin, &staging)?;
        seeddesk_atomic_file::write(
            staging.join("ready.json"),
            serde_json::to_vec(&ToolchainReceipt {
                schema: 1,
                pin: pin.clone(),
                name,
            })?,
        )?;
        installed_toolchain(&staging, pin)?;
        if fs::symlink_metadata(&root).is_ok() {
            remove_toolchain_entry(&root)?;
        }
        fs::rename(&staging, &root)?;
        prune_toolchains(&store, &root)?;
        installed_toolchain(&root, pin)
    })();
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    result.context(
        "validation refused: protected Rust installation failed; no account toolchain is used",
    )
}

fn remove_toolchain_entry(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn prune_toolchains(store: &Path, keep: &Path) -> Result<()> {
    for entry in fs::read_dir(store)? {
        let path = entry?.path();
        if path != keep {
            remove_toolchain_entry(&path)?;
        }
    }
    Ok(())
}

pub(super) fn toolchain_install_command(
    rustup: &RustupSelector,
    pin: &ToolchainPin,
    root: &Path,
) -> Command {
    let mut command = rustup.command();
    configure_parent_death(&mut command);
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .env("HOME", root)
        .env("PATH", "/usr/bin:/bin")
        .env("CARGO_HOME", root.join("cargo"))
        .env("RUSTUP_HOME", root.join("rustup"))
        .env("RUSTUP_DIST_SERVER", "https://static.rust-lang.org")
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .args([
            "toolchain",
            "install",
            &pin.channel,
            "--profile",
            &pin.profile,
            "--no-self-update",
        ]);
    for component in &pin.components {
        command.arg("--component").arg(component);
    }
    for target in &pin.targets {
        command.arg("--target").arg(target);
    }
    command
}

pub(super) fn prepare_protected_toolchain(shared: &Shared, oid: &str, attempt: u32) -> Result<()> {
    if shared.validation_command.unsandboxed {
        return Ok(());
    }
    let pin = read_toolchain_pin(&shared.paths.scratch_worktree)?;
    prepare_toolchain_with(&shared.paths, &pin, |pin, root| {
        let rustup = protected_rustup()?;
        for directory in [root.join("cargo"), root.join("rustup")] {
            fs::create_dir(&directory)?;
        }
        let log = shared
            .paths
            .validation_directory
            .join(format!("{oid}-{attempt}-toolchain.log"));
        let mut command = toolchain_install_command(&rustup, pin, root);
        let (mut child, writers) = spawn_with_observed_log(&mut command, &log, None, None)?;
        let waited = wait_for_child_deadline(
            shared,
            &mut child,
            None,
            "protected Rust installation",
            Some(&ValidationRun {
                oid: oid.into(),
                attempt,
            }),
        );
        if waited.is_err() {
            let _ = terminate_child_process_group(&mut child, "protected Rust installation");
        }
        join_log_threads(writers)?;
        let result = waited?;
        ensure!(
            result.status.success() && !result.cancelled && !result.shutdown,
            "Rust {} installation did not finish successfully; details are in {}",
            pin.channel,
            log.display()
        );
        let names = fs::read_dir(root.join("rustup/toolchains"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        ensure!(
            names.len() == 1,
            "the installer did not produce exactly one pinned toolchain"
        );
        names[0]
            .to_str()
            .map(str::to_owned)
            .context("the installed toolchain name is not UTF-8")
    })?;
    Ok(())
}

pub(super) fn configure_protected_toolchain(
    command: &mut Command,
    tools: &ProtectedToolchain,
) -> Result<()> {
    command.arg("--ro-bind").arg(&tools.root).arg(&tools.root);
    command
        .env(TOOLCHAIN_ENV, &tools.root)
        .env("RUSTUP_HOME", tools.root.join("rustup"))
        .env("CARGO_HOME", tools.root.join("cargo"))
        .env("RUSTUP_TOOLCHAIN", &tools.channel)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env(
            "PATH",
            env::join_paths(
                std::iter::once(tools.bin.clone()).chain(env::split_paths(SYSTEM_PATH)),
            )?,
        );
    Ok(())
}

#[cfg(test)]
pub(super) fn fixture_toolchain_install(pin: &ToolchainPin, root: &Path) -> Result<String> {
    let name = format!(
        "{}-{}-unknown-linux-gnu",
        pin.channel,
        std::env::consts::ARCH
    );
    let bin = root.join("rustup/toolchains").join(&name).join("bin");
    fs::create_dir_all(&bin)?;
    fs::create_dir_all(root.join("cargo"))?;
    for program in ["cargo", "rustc", "rustfmt", "clippy-driver"] {
        let path = bin.join(program);
        seeddesk_atomic_file::write(&path, "#!/bin/sh\nprintf 'protected-toolchain\\n'\n")?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    for target in &pin.targets {
        fs::create_dir_all(
            root.join("rustup/toolchains")
                .join(&name)
                .join("lib/rustlib")
                .join(target)
                .join("lib"),
        )?;
    }
    Ok(name)
}
