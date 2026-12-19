//! Only the elected polling worker schedules probes. Each runs in a fresh
//! ToolSandbox with no host profiles, credentials, network routes or sockets.
use super::{probe, schema};
use anyhow::{ensure, Context, Result};
use seeddesk_tool_sandbox::{Resource, ToolSandbox};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub const CODEX_CHECK: &str = "--seeddesk-mutator-check-codex";
pub const CODEX_WORKER: &str = "--seeddesk-mutator-codex-worker";
const TIMEOUT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.codex_compatibility");

#[derive(Serialize, Deserialize)]
struct Report {
    version: String,
    failure: Option<String>,
}

fn npm_root(executable: &Path) -> Option<&Path> {
    let package = executable.parent()?.parent()?;
    (executable.ends_with("bin/codex.js")
        && package.ends_with("@openai/codex")
        && package.join("package.json").is_file())
    .then_some(package)
}

fn node(executable: &Path) -> Result<PathBuf> {
    std::env::split_paths(&crate::provider_search_path(executable)?)
        .map(|dir| dir.join("node"))
        .find(|path| path.is_file())
        .context("Codex launcher requires Node")
}

// Detect replacement in place, a changed symlink target and npm updates
// replacing only the nested native package, even at the same version.
fn fingerprint(executable: &Path) -> Result<String> {
    let real = executable.canonicalize()?;
    let mut digest = Sha256::new();
    digest.update(b"codex-adapter-v1");
    let mut add = |path: &Path| -> Result<()> {
        let metadata = path.metadata()?;
        digest.update(path.as_os_str().as_bytes());
        for part in [
            metadata.dev(),
            metadata.ino(),
            metadata.len(),
            metadata.ctime() as u64,
            metadata.ctime_nsec() as u64,
        ] {
            digest.update(part.to_le_bytes());
        }
        Ok(())
    };
    add(executable)?;
    add(&real)?;
    if let Some(root) = npm_root(&real) {
        add(&node(executable)?)?;
        add(&root.join("package.json"))?;
        let packages = root.join("node_modules/@openai");
        if packages.is_dir() {
            let mut paths = fs::read_dir(packages)?
                .map(|e| e.map(|e| e.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            paths.sort();
            for path in paths {
                let manifest = path.join("package.json");
                if manifest.is_file() {
                    add(&manifest)?;
                }
                let vendor = path.join("vendor");
                if vendor.is_dir() {
                    for entry in fs::read_dir(vendor)? {
                        let binary = entry?.path().join("bin/codex");
                        if binary.is_file() {
                            add(&binary)?;
                        }
                    }
                }
            }
        }
    }
    Ok(seeddesk_core::digest::hex(digest.finalize()))
}

fn isolated(executable: &Path, known: &str) -> Result<Report> {
    crate::verify_provider_executable(crate::Backend::Codex, executable)
        .context("Codex installation unavailable")?;
    let mut sandbox = ToolSandbox::new("/usr/bin/env");
    let worker = sandbox.input(&File::open(std::env::current_exe()?)?, "mutator")?;
    let real = executable.canonicalize()?;
    let cli = if let Some(package) = npm_root(&real) {
        sandbox.input(&File::open(node(executable)?)?, "node")?;
        sandbox.read_only_directory(&File::open(package)?, "/provider/codex")?;
        Path::new("/provider/codex").join(real.strip_prefix(package)?)
    } else {
        sandbox.input(&File::open(real)?, "codex")?
    };
    sandbox
        .scratch_limit(96 * 1024 * 1024)
        .limit(Resource::CoreDump, 0)
        .limit(Resource::FileSize, 32 * 1024 * 1024)
        .env("PATH", "/input:/usr/bin:/bin")
        .env("HOME", "/tmp")
        .env("LANG", "C.UTF-8")
        .env("TOKIO_WORKER_THREADS", "2")
        .env("RAYON_NUM_THREADS", "2")
        .arg(worker)
        .arg(CODEX_WORKER)
        .arg(cli)
        .arg(known);
    let mut child = sandbox
        .command()?
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let bound = TIMEOUT.within(crate::host_pressure::dilated(Duration::from_secs(45)));
    let status = match seeddesk_wait::child_exit(&mut child, &bound) {
        Ok(Some(status)) => status,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("isolated Codex check timed out")
        }
    };
    ensure!(status.success(), "could not run the isolated Codex check");
    let out = child
        .stdout
        .take()
        .context("missing Codex compatibility report")?;
    Ok(serde_json::from_reader(out.take(4096))?)
}

// Only entered inside the disposable namespace. Never return raw server
// errors, model input, environment values or output from the launcher.
pub fn codex_worker(cli: &Path, known: &str) -> Result<()> {
    ensure!(
        std::env::current_exe()? == Path::new("/input/mutator")
            && fs::read_dir("/sys/class/net").is_err(),
        "Codex worker requires its private sandbox"
    );
    let tmp = tempfile::tempdir_in("/tmp")?;
    let home = tmp.path();
    std::env::set_current_dir(home)?;
    let version = match cli_version(cli, home) {
        Ok(version) => version,
        Err(_) => {
            let report = Report {
                version: "CLI".into(),
                failure: Some(
                    "Isolated --version failed. Check that the selected CLI can run without a login profile.".into()
                ),
            };
            println!("{}", serde_json::to_string(&report)?);
            return Ok(());
        }
    };
    let mut report = Report {
        version,
        failure: None,
    };
    if report.version != known {
        let protocol = schema::check(cli, &home.join("wire"));
        let exchange = probe::exercise(cli, home);
        let mut failures = Vec::new();
        if let Err(error) = protocol {
            failures.push(format!("schema: {error:#}"));
        }
        if let Err(error) = exchange {
            failures.push(format!("app-server: {error:#}"));
        }
        if !failures.is_empty() {
            report.failure = Some(failures.join(". ").chars().take(1000).collect());
        }
    }
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

fn cli_version(cli: &Path, home: &Path) -> Result<String> {
    let mut child = Command::new(cli)
        .env("CODEX_HOME", home)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .context("no version stream")?
        .take(512)
        .read_to_end(&mut bytes)?;
    let status = child.wait()?;
    let version = std::str::from_utf8(&bytes)?
        .trim()
        .strip_prefix("codex-cli ")
        .context("invalid version")?;
    ensure!(
        status.success()
            && !version.is_empty()
            && version.len() <= 80
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)),
        "invalid version"
    );
    Ok(version.to_owned())
}

pub fn check_codex_installation(executable: &Path) -> Result<String> {
    let report = isolated(executable, "")?;
    if let Some(failure) = report.failure {
        anyhow::bail!("Codex {}: {failure}", report.version)
    }
    Ok(report.version)
}

pub(crate) const CODEX_WARNING_FILE: &str = "codex-compatibility-warning";
pub(crate) fn codex_warning(directory: &Path) -> Option<String> {
    seeddesk_workflow::credential_mirror::read_regular(&directory.join(CODEX_WARNING_FILE), 4096)
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

fn cached_check(
    directory: &Path,
    executable: &Path,
    run: impl FnOnce(&Path, &str) -> Result<Report>,
) -> Result<()> {
    let key = fingerprint(executable).context("Cannot inspect the selected Codex installation. Check its executable in Settings → Providers.")?;
    let cache = directory.join(format!("codex-{key}.checked"));
    let version = seeddesk_workflow::credential_mirror::read_regular(&cache, 128)?
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    let report = run(executable, &version)?;
    ensure!(
        fingerprint(executable)? == key,
        "installation changed during check"
    );
    if let Some(failure) = report.failure {
        anyhow::bail!("Codex {}: {failure}", report.version);
    }
    if report.version != version {
        seeddesk_atomic_file::write(cache, report.version)?;
    }
    Ok(())
}

// The usage poller is already elected across all windows. Give it only
// scheduling and selection work. A slow CLI cannot delay account readings.
#[derive(Default)]
pub(crate) struct Compatibility {
    in_flight: Option<std::thread::JoinHandle<()>>,
    last: Option<(Option<PathBuf>, String)>,
    pub next: Option<std::time::Instant>,
    version_due: Option<std::time::Instant>,
}

impl Compatibility {
    pub fn schedule(
        &mut self,
        directory: &Path,
        executables: &crate::AgentExecutables,
        settings: &crate::MutatorSettingsStore,
        changed: bool,
    ) {
        if cfg!(any(test, feature = "test-support")) {
            return;
        }
        let now = seeddesk_core::clock::behaviour();
        if !changed && self.next.is_some_and(|due| now < due) {
            return;
        }
        if self
            .in_flight
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            self.next = Some(now + Duration::from_secs(10));
            return;
        }
        self.next = Some(now + Duration::from_secs(60));
        let Ok(current) = settings.load() else { return };
        let path = if current.enabled_providers.contains(&crate::Backend::Codex) {
            let Ok(selected) = executables.selected(settings) else {
                return;
            };
            Some(selected.path(crate::Backend::Codex).to_path_buf())
        } else {
            None
        };
        let key = path
            .as_deref()
            .and_then(|cli| fingerprint(cli).ok())
            .unwrap_or_default();
        let selection = (path.clone(), key);
        // A launcher can switch its target without a visible file change.
        // Occasionally re-read --version inside the sandbox in that case.
        if self.last.as_ref() == Some(&selection)
            && (path.is_none() || self.version_due.is_some_and(|due| now < due))
        {
            return;
        }
        let directory = directory.to_owned();
        if let Ok(task) = std::thread::Builder::new()
            .name("codex-compatibility".into())
            .spawn(move || refresh_compatibility(&directory, path.as_deref()))
        {
            self.in_flight = Some(task);
            self.last = Some(selection);
            self.version_due = Some(now + Duration::from_secs(600));
        }
    }
}

fn refresh_compatibility(directory: &Path, executable: Option<&Path>) {
    // One poller owns this directory for the life of the process. Its
    // existing claim also serializes cache publication between windows.
    let failure = executable
        .and_then(|path| cached_check(directory, path, isolated).err())
        .map(|error| format!("{error}"));
    if codex_warning(directory) == failure {
        return;
    }
    let path = directory.join(CODEX_WARNING_FILE);
    if let Some(failure) = failure {
        let _ = crate::diagnostic_line(format!(
            "mutator_codex_compatibility_failed step={}\n",
            serde_json::to_string(&failure).unwrap_or_default()
        ));
        let _ = seeddesk_atomic_file::write(path, failure);
    } else {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_cache_covers_replacements_and_only_publishes_verified_successes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cli = root.join("codex");
        seeddesk_atomic_file::write(&cli, b"first").unwrap();
        let check = |expected: &str, failed: bool| {
            cached_check(root, &cli, |_, known| {
                assert_eq!(known, expected);
                Ok(Report {
                    version: "1".into(),
                    failure: failed.then(|| "incompatible".into()),
                })
            })
        };
        assert!(check("", true).is_err());
        check("", false).unwrap();
        check("1", false).unwrap();
        seeddesk_atomic_file::write(&cli, b"second").unwrap();
        assert!(cached_check(root, &cli, |_, known| {
            assert!(known.is_empty());
            seeddesk_atomic_file::write(&cli, b"third")?;
            Ok(Report {
                version: "2".into(),
                failure: None,
            })
        })
        .is_err());
        check("", false).unwrap();
    }
}
