//! Interactive launch-plan decoding and artifact preparation.

use seeddesk_core::host_repairs::repair;

use std::{
    ffi::OsStr,
    fmt,
    fs::{self, OpenOptions},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;

use super::process::bounded;
use super::process::{run_with_descriptors_timeout, run_with_own_proc_timeout, run_with_timeout};
use crate::vm_bridge::VmProfile;
use crate::workspace::{VmLabImages, VmLabPlaces};

pub(super) const PLAN_SCHEMA: u32 = 3;
pub(super) const PLAN_TIMEOUT: Duration = Duration::from_secs(120);

/// Line prefix for a JSON plan-failure payload (`message`, retry verdict, compared values). Written
/// by `tests/vm/vm_substrate.py` and kept in sync by `test_vm_interactive.py`.
pub(super) const PLAN_FAILURE_MARKER: &str = "SEEDDESK_VM_PLAN_FAILURE";
const PLAN_FAILURE_SCHEMA: u32 = 1;
const PLAN_RETRY_VERDICTS: [&str; 3] = ["expected", "not_expected", "unknown"];

/// Substrate failure; Python prints tracebacks first and messages last, so leading with stderr head
/// hides the error. Leads with the failure message and retry verdict while retaining full stderr
/// for chat reports.
#[derive(Debug)]
pub(super) struct VmPlanFailure {
    message: String,
    retry: Option<PlanRetry>,
    pub(super) output: String,
}

#[derive(Debug, PartialEq, Eq)]
struct PlanRetry {
    verdict: &'static str,
    reason: String,
}

#[derive(Deserialize)]
struct PlanFailureSummary {
    schema: u32,
    message: String,
    retry: String,
    retry_reason: String,
}

impl VmPlanFailure {
    pub(super) fn from_output(output: &str) -> Self {
        let summary = output.lines().find_map(|line| {
            let summary: PlanFailureSummary =
                serde_json::from_str(line.strip_prefix(PLAN_FAILURE_MARKER)?.strip_prefix(' ')?)
                    .ok()?;
            let verdict = PLAN_RETRY_VERDICTS
                .into_iter()
                .find(|verdict| *verdict == summary.retry)?;
            (summary.schema == PLAN_FAILURE_SCHEMA && !summary.message.trim().is_empty())
                .then_some((summary, verdict))
        });
        match summary {
            Some((summary, verdict)) => Self {
                message: summary.message.trim().to_owned(),
                retry: Some(PlanRetry {
                    verdict,
                    reason: summary.retry_reason.trim().to_owned(),
                }),
                output: output.to_owned(),
            },
            None => Self {
                message: final_python_exception(output),
                retry: None,
                output: output.to_owned(),
            },
        }
    }
}

/// The exception a Python traceback ends with, or the whole text when it is
/// not one. A substrate from before the summary line wrote only this.
fn final_python_exception(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let Some(last_frame) = lines.iter().rposition(|line| line.starts_with("  File \"")) else {
        return output.trim().to_owned();
    };
    let exception = lines[last_frame + 1..]
        .iter()
        .skip_while(|line| line.starts_with(' ') || line.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if exception.trim().is_empty() {
        output.trim().to_owned()
    } else {
        exception.trim().to_owned()
    }
}

impl fmt::Display for VmPlanFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = self.message.trim_end_matches('.');
        write!(
            formatter,
            "the VM substrate could not describe a guest boot: {message}."
        )?;
        let Some(retry) = &self.retry else {
            return Ok(());
        };
        let advice = match retry.verdict {
            "expected" => "Booting again is expected to work",
            "not_expected" => "Booting again is not expected to help",
            _ => "It is not known whether booting again helps",
        };
        let reason = retry.reason.trim_end_matches('.');
        if reason.is_empty() {
            write!(formatter, " {advice}.")
        } else {
            write!(formatter, " {advice}: {reason}.")
        }
    }
}

impl std::error::Error for VmPlanFailure {}

pub(super) const VM_IMAGE_CHANGED: &str =
    "A VM image changed while the lab was starting, so the guest was not started. Start the \
     lab again.";

/// Tail of emulator/sandbox stderr when the emulator exits before the guest answers. Shown in full
/// in the lab failure report, while the chat message only points to its location.
#[derive(Debug)]
pub(super) struct EmulatorStderr(pub(super) String);

impl fmt::Display for EmulatorStderr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the emulator's standard error is in the lab's failure report")
    }
}

impl std::error::Error for EmulatorStderr {}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VmLaunchPlan {
    pub(super) schema: u32,
    pub(super) cache_key: String,
    pub(super) provisioned_image: PathBuf,
    pub(super) base_image: PathBuf,
    pub(super) cache_marker: String,
    pub(super) ssh_key: PathBuf,
    #[allow(dead_code)]
    pub(super) ssh_public_key: String,
    /// The public half of the host key every guest presents, and the name
    /// the lab's client checks it under: a guest that answers with any other
    /// key is not this lab's guest.
    pub(super) guest_host_public_key: String,
    pub(super) guest_host_key_alias: String,
    pub(super) guest_user: String,
    pub(super) viewport: PlanViewport,
    /// The same layout the cheap `slots` query answers, repeated inside the
    /// whole plan. The slot is already held by the time a plan is asked for,
    /// so it is read back only to prove the two answers agree.
    pub(super) slot: PlanSlots,
    #[allow(dead_code)]
    pub(super) applications: Vec<String>,
    /// Files the guest installation reads from its medium and their in-guest names. Release outputs
    /// are named by the plan rather than resolved here so one module keeps the installer and list
    /// in sync.
    pub(super) medium: Vec<PlanMediumEntry>,
    pub(super) qemu: Vec<String>,
    pub(super) setup_command: String,
    pub(super) launch_command: String,
    pub(super) performance_directory: String,
    pub(super) source_root: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlanMediumEntry {
    /// A release output of this chat's exact accepted or diagnostic bundle.
    #[serde(default)]
    pub(super) artifact: Option<String>,
    /// A file of the canonical checkout's, by absolute path.
    #[serde(default)]
    pub(super) path: Option<PathBuf>,
    pub(super) name: String,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlanViewport {
    pub(super) width: u32,
    pub(super) height: u32,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlanSlots {
    pub(super) schema: u32,
    pub(super) count: usize,
    pub(super) lock_path: PathBuf,
    pub(super) port_base: u16,
    pub(super) port_span: u16,
}
/// Checks prerequisites before requesting a VM, ordered by actionability: `/dev/kvm` first
/// (conclusive on nested guests) before harness checks.
pub fn interactive_vm_preflight(canonical_root: &Path) -> Result<()> {
    let nested_lab = crate::running_inside_nested_vm();
    let kvm = Path::new("/dev/kvm");
    let usable = fs::symlink_metadata(kvm).is_ok_and(|metadata| {
        !metadata.file_type().is_symlink()
            && metadata.file_type().is_char_device()
            && OpenOptions::new().read(true).write(true).open(kvm).is_ok()
    });
    ensure!(
        usable || nested_lab,
        "this machine has no usable /dev/kvm, so no virtual machine can be started on it. \
         A SeedDesk running inside a VM itself is the ordinary reason. The bounded nested VM \
         profile may use software emulation, but ordinary hosts must provide KVM."
    );
    for (program, repair) in [
        (
            "qemu-system-x86_64",
            repair(&["acceptance-virtual-machine"], false),
        ),
        ("qemu-img", repair(&["virtual-machine-disks"], false)),
        ("ssh", repair(&["ssh-client"], false)),
    ] {
        ensure!(
            which(program).is_some(),
            "{program} is missing, so no virtual machine can be started. Repair: {repair}"
        );
    }
    let substrate = canonical_root.join("tests/vm/vm_substrate.py");
    ensure!(
        substrate.is_file(),
        "the VM substrate {} is missing, so there is nothing that knows how to boot a SeedDesk guest",
        substrate.display()
    );
    Ok(())
}

pub(super) fn which(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join(program))
            .find(|candidate| {
                fs::metadata(candidate)
                    .is_ok_and(|metadata| metadata.is_file() && metadata.mode() & 0o111 != 0)
            })
    })
}

pub const REQUIRED_BASE_ARTIFACTS: [&str; 9] = [
    "seeddesk",
    "seeddeskctl",
    "sdscheduler",
    "seeddesk-desktop",
    "seeddesk-renderer",
    "seeddesk-mutator",
    "seeddesk-app-catalog",
    "seeddesk_vm_wayland_probe",
    "Xwayland",
];

pub fn artifact_names(artifacts: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(artifacts)
        .with_context(|| format!("list the exact VM bundle {}", artifacts.display()))?
    {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.is_file() || metadata.mode() & 0o111 == 0 {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            if name != crate::gate::theme_preview::RETAINED
                && !name.starts_with(crate::gate::APP_PREVIEW_PREFIX)
            {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    for required in REQUIRED_BASE_ARTIFACTS {
        ensure!(
            names.iter().any(|name| name == required),
            "this chat's exact VM bundle has no {required} executable"
        );
    }
    Ok(names)
}

/// The explicit root-runtime twins a fault-profile guest must install. The
/// application catalog is included because the launch command derives its path
/// from the selected desktop executable just as it does for repository apps.
pub const REQUIRED_FAULT_ARTIFACTS: [&str; 5] = [
    "seeddesk-fault",
    "seeddeskctl-fault",
    "seeddesk-desktop-fault",
    "seeddesk-renderer-fault",
    "seeddesk-app-catalog-fault",
];

pub fn artifacts_support_fault_profile(artifacts: &Path) -> bool {
    artifact_names(artifacts).is_ok_and(|names| {
        REQUIRED_FAULT_ARTIFACTS
            .iter()
            .all(|required| names.iter().any(|name| name == required))
    })
}

/// Queries shared VM forwarding-port ranges without reading the ~1 GB provisioned image. Returns a
/// fixed count unaffected by settings.
pub(super) fn interactive_slot_layout(canonical_root: &Path) -> Result<PlanSlots> {
    let mut command = Command::new("/usr/bin/python3");
    command
        .current_dir(canonical_root)
        .arg(canonical_root.join("tests/vm/vm_substrate.py"))
        .arg("slots");
    let output = run_with_timeout(
        command,
        PLAN_TIMEOUT,
        "read the shared VM acceptance slot layout",
    )?;
    if !output.status.success() {
        bail!(
            "the VM substrate could not describe this repository's VM slots: {}",
            bounded(&String::from_utf8_lossy(&output.stderr), 1024)
        );
    }
    let layout: PlanSlots =
        serde_json::from_slice(&output.stdout).context("decode the VM slot layout")?;
    ensure!(
        layout.schema == PLAN_SCHEMA,
        "the VM substrate produced slot layout schema {}, which this Mutator does not \
         understand",
        layout.schema
    );
    Ok(layout)
}

pub(super) struct VmPlanPlaces<'a> {
    /// The lab's work folder: overlay, serial log and share.
    pub(super) work: &'a Path,
    pub(super) qmp: &'a Path,
}

pub(super) struct VmPlanSource<'a> {
    pub(super) source_bundle: &'a Path,
    pub(super) fixture_root: &'a Path,
}

pub(super) fn plan_interactive_guest(
    canonical_root: &Path,
    places: VmPlanPlaces<'_>,
    port: u16,
    names: &[String],
    source: VmPlanSource<'_>,
    revision_oid: &str,
    profile: VmProfile,
) -> Result<VmLaunchPlan> {
    let VmPlanPlaces { work, qmp } = places;
    let mut command = Command::new("/usr/bin/python3");
    command
        .current_dir(canonical_root)
        .arg(canonical_root.join("tests/vm/vm_substrate.py"))
        .arg("plan")
        .arg("--progress")
        .arg("--overlay")
        .arg(work.join("guest.qcow2"))
        .arg("--artifact-source")
        .arg(work.join("artifact-source"))
        .arg("--qmp")
        .arg(qmp)
        .arg("--serial")
        .arg(work.join("serial.log"))
        .arg("--port")
        .arg(port.to_string())
        .arg("--source-bundle")
        .arg(source.source_bundle)
        .arg("--fixture-root")
        .arg(source.fixture_root)
        .arg("--revision")
        .arg(revision_oid)
        .arg("--profile")
        .arg(profile.wire());
    for name in names {
        command.arg("--artifact").arg(name);
    }
    let output =
        run_with_own_proc_timeout(command, PLAN_TIMEOUT, "plan an interactive guest boot")?;
    if !output.status.success() {
        return Err(VmPlanFailure::from_output(&String::from_utf8_lossy(&output.stderr)).into());
    }
    let plan: VmLaunchPlan =
        serde_json::from_slice(&output.stdout).context("decode the interactive guest plan")?;
    ensure!(
        plan.schema == PLAN_SCHEMA,
        "the VM substrate produced plan schema {}, which this Mutator does not understand",
        plan.schema
    );
    super::guest::guest_known_hosts(&plan.guest_host_key_alias, &plan.guest_host_public_key)
        .context("read the guests' host key from the interactive guest plan")?;
    Ok(plan)
}

/// Freeze the exact committed source into a Git-native bundle for the guest.
/// Git writes only objects reachable from the requested commit; dirty files,
/// sibling worktrees, and unrelated chat refs never enter it.
pub(super) fn create_source_bundle(
    objects: &Path,
    revision_oid: &str,
    output: &Path,
) -> Result<()> {
    crate::vm_experiment::exact_revision(revision_oid)?;
    let objects = std::path::absolute(objects).context("resolve the repository objects folder")?;
    // A retained baseline can differ from HEAD. Give Git a private ref in the
    // guest run directory; never change any worktree, shared ref or source file.
    let temporary = output.with_extension("source-git");
    fs::create_dir(&temporary).context("create private guest source repository")?;
    struct RemoveSource(std::path::PathBuf);
    impl Drop for RemoveSource {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveSource(temporary.clone());
    let git = |args: &[&str]| -> Result<std::process::Output> {
        let mut command = Command::new("git");
        command.arg("-C").arg(&temporary).args(args);
        let result = run_with_timeout(
            command,
            Duration::from_secs(30),
            "prepare exact guest source",
        )?;
        ensure!(
            result.status.success(),
            "could not prepare exact guest source"
        );
        Ok(result)
    };
    git(&["init", "--bare", "--quiet"])?;
    let mut alternates = objects.as_os_str().as_bytes().to_vec();
    alternates.push(b'\n');
    seeddesk_atomic_file::write(temporary.join("objects/info/alternates"), &alternates)?;
    let resolved = git(&[
        "rev-parse",
        "--verify",
        &format!("{revision_oid}^{{commit}}"),
    ])?;
    ensure!(
        String::from_utf8_lossy(&resolved.stdout).trim() == revision_oid,
        "guest source is not the exact selected commit"
    );
    git(&["update-ref", "HEAD", revision_oid])?;
    let _ = fs::remove_file(output);
    let bundled = run_with_timeout(
        {
            let mut command = Command::new("git");
            command
                .args(["-C"])
                .arg(&temporary)
                .args(["bundle", "create"])
                .arg(output)
                .arg("HEAD");
            command
        },
        Duration::from_secs(120),
        "bundle the exact guest source",
    )?;
    ensure!(
        bundled.status.success(),
        "Git could not bundle the exact guest source: {}",
        bounded(&String::from_utf8_lossy(&bundled.stderr), 512)
    );
    let metadata = fs::symlink_metadata(output).context("inspect the guest source bundle")?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink() && metadata.len() > 0,
        "Git did not produce a regular guest source bundle"
    );
    Ok(())
}

const QMP_FOLDER_PREFIX: &str = "seeddesk-vm-";
pub(super) const QMP_SOCKET_NAME: &str = "qmp.sock";
/// The most address bytes `AF_UNIX` admits.
const MAX_SOCKET_PATH_BYTES: usize = 107;

pub(super) const NO_PRIVATE_RUNTIME_FOLDER: &str =
    "The VM lab needs this account's private runtime folder, which the desktop session \
     provides. Open the Mutator from your SeedDesk session and start the lab again.";

/// The account's private runtime folder, `XDG_RUNTIME_DIR`: an absolute, real
/// folder of this account's that no group or other account may enter, as
/// logind makes `/run/user/<uid>`.
pub(super) fn private_runtime_folder() -> Result<PathBuf> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .context(NO_PRIVATE_RUNTIME_FOLDER)?;
    require_private_runtime_folder(&folder)?;
    Ok(folder)
}

fn require_private_runtime_folder(folder: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    ensure!(folder.is_absolute(), NO_PRIVATE_RUNTIME_FOLDER);
    crate::require_owned_real_directory(folder, "the account's runtime folder")
        .context(NO_PRIVATE_RUNTIME_FOLDER)?;
    let mode = fs::symlink_metadata(folder)
        .context(NO_PRIVATE_RUNTIME_FOLDER)?
        .permissions()
        .mode();
    ensure!(mode & 0o077 == 0, NO_PRIVATE_RUNTIME_FOLDER);
    Ok(())
}

fn chat_identity(identity: &str) -> bool {
    identity.len() == 32
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Returns `RUNTIME/seeddesk-vm-<chat>` for the lab's QMP socket. Sandboxes hide `/run` and bind
/// only this folder for cross-lab and cross-account isolation; deterministic naming lets crash
/// cleanup find it from the run record.
pub(super) fn lab_qmp_folder(runtime: &Path, work: &Path) -> Result<PathBuf> {
    require_private_runtime_folder(runtime)?;
    let identity = work
        .file_name()
        .and_then(|leaf| leaf.to_str())
        .filter(|leaf| chat_identity(leaf))
        .with_context(|| {
            format!(
                "the VM lab's work folder {} is not named by a chat identity",
                work.display()
            )
        })?;
    let folder = runtime.join(format!("{QMP_FOLDER_PREFIX}{identity}"));
    let socket = folder.join(QMP_SOCKET_NAME);
    ensure!(
        socket.as_os_str().len() <= MAX_SOCKET_PATH_BYTES,
        "the VM lab's control socket {} is longer than the {MAX_SOCKET_PATH_BYTES} bytes a \
         socket address holds",
        socket.display()
    );
    Ok(folder)
}

fn owned_real_folder(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.file_type().is_dir() && metadata.uid() == unsafe { libc::geteuid() }
}

/// Make the lab's control folder afresh, right before the emulator starts.
/// A folder left at its name by a host of this chat that ended is removed
/// first; anything else there is refused.
pub(super) fn create_lab_qmp_folder(folder: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match fs::symlink_metadata(folder) {
        Ok(metadata) if owned_real_folder(&metadata) => {
            fs::remove_dir_all(folder).with_context(|| {
                format!(
                    "remove the stale VM lab control folder {}",
                    folder.display()
                )
            })?
        }
        Ok(_) => bail!(
            "{} is not a folder of this account's, so the VM lab cannot keep its control socket \
             there",
            folder.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect the VM lab control folder {}", folder.display()))
        }
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(folder)
        .with_context(|| format!("create the VM lab control folder {}", folder.display()))?;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restrict the VM lab control folder {}", folder.display()))?;
    crate::require_owned_real_directory(folder, "the VM lab control folder")
}

/// Removes the QMP socket and, if inside a real owned `lab_qmp_folder`, removes that folder too.
/// Symlinks at the folder path are left untouched; sockets elsewhere are removed alone.
pub(super) fn remove_lab_qmp_socket(socket: &Path) -> Result<()> {
    let folder = socket.parent().filter(|folder| {
        folder
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(QMP_FOLDER_PREFIX))
            .is_some_and(chat_identity)
    });
    let Some(folder) = folder else {
        return match fs::remove_file(socket) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    };
    match fs::symlink_metadata(folder) {
        Ok(metadata) if owned_real_folder(&metadata) => fs::remove_dir_all(folder)
            .with_context(|| format!("remove the VM lab control folder {}", folder.display())),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn recorded_lab_qmp_socket(runtime: &Path, chat: &str) -> PathBuf {
    runtime
        .join(format!("{QMP_FOLDER_PREFIX}{chat}"))
        .join(QMP_SOCKET_NAME)
}

/// Hard-links staged artifacts (copy across FS); non-executable scripts are copied so chmod +x does
/// not mutate source.
pub(super) fn stage_artifact_share(
    artifacts: &Path,
    medium: &[PlanMediumEntry],
    work: &Path,
) -> Result<PathBuf> {
    let staging = work.join("artifact-source");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).context("stage the guest's artifact share")?;
    for entry in medium {
        ensure!(
            !entry.name.is_empty()
                && !entry.name.contains('/')
                && entry.name != "."
                && entry.name != "..",
            "the guest medium named an unusable file {:?}",
            entry.name
        );
        let source = match (&entry.artifact, &entry.path) {
            (Some(artifact), None) => artifacts.join(artifact),
            (None, Some(path)) => path.clone(),
            _ => bail!(
                "the guest medium entry {:?} names neither exactly one release output nor \
                 exactly one file",
                entry.name
            ),
        };
        stage_file(&source, &staging.join(&entry.name))
            .with_context(|| format!("stage {} for the guest", entry.name))?;
    }
    Ok(staging)
}

fn stage_file(source: &Path, target: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let executable = fs::metadata(source)?.permissions().mode() & 0o111 != 0;
    if executable && fs::hard_link(source, target).is_ok() {
        return Ok(());
    }
    fs::copy(source, target)?;
    if !executable {
        fs::set_permissions(target, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Creates the guest overlay with `qemu-img` inside the lab sandbox. Only the two
/// pre-opened/checked images (for backing-chain size), the work folder, and the share are exposed.
pub(super) fn create_overlay(
    places: &VmLabPlaces<'_>,
    images: &VmLabImages,
    provisioned: &Path,
    overlay: &Path,
) -> Result<()> {
    let _ = fs::remove_file(overlay);
    let program = [
        OsStr::new("qemu-img"),
        OsStr::new("create"),
        OsStr::new("-q"),
        OsStr::new("-f"),
        OsStr::new("qcow2"),
        OsStr::new("-F"),
        OsStr::new("qcow2"),
        OsStr::new("-b"),
        provisioned.as_os_str(),
        overlay.as_os_str(),
    ];
    let output = run_in_lab_sandbox(
        places,
        images,
        &program,
        "create the guest's private overlay",
    )?;
    ensure!(
        !seeddesk_tool_sandbox::changed(output.status),
        VM_IMAGE_CHANGED
    );
    ensure!(
        output.status.success(),
        "qemu-img could not create the guest overlay: {}",
        bounded(&String::from_utf8_lossy(&output.stderr), 512)
    );
    Ok(())
}

/// Run `program` to its end in a lab's sandbox without a control folder,
/// within the stall bound every host helper of the lab has.
pub(super) fn run_in_lab_sandbox(
    places: &VmLabPlaces<'_>,
    images: &VmLabImages,
    program: &[impl AsRef<OsStr>],
    what: &str,
) -> Result<std::process::Output> {
    let places = VmLabPlaces {
        qmp_folder: None,
        ..*places
    };
    let command = crate::workspace::vm_lab_sandbox(&places, images, program)?;
    run_with_descriptors_timeout(command, &images.at_slots()?, OVERLAY_TIMEOUT, what)
}

const OVERLAY_TIMEOUT: Duration = Duration::from_secs(120);

#[cfg(test)]
mod experiment_tests {
    use super::*;

    #[test]
    fn baseline_source_bundle_names_exact_commit_without_switching_or_copying_dirty_source() {
        let temporary = tempfile::tempdir().unwrap();
        let checkout = temporary.path().join("checkout");
        fs::create_dir(&checkout).unwrap();
        let git = |root: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&checkout, &["init", "--quiet"]);
        git(&checkout, &["config", "user.email", "test@example.invalid"]);
        git(&checkout, &["config", "user.name", "Test"]);
        seeddesk_atomic_file::write(checkout.join("fixture"), "base").unwrap();
        git(&checkout, &["add", "."]);
        git(&checkout, &["commit", "--quiet", "-m", "base"]);
        let base = git(&checkout, &["rev-parse", "HEAD"]);
        seeddesk_atomic_file::write(checkout.join("fixture"), "candidate").unwrap();
        git(&checkout, &["commit", "--quiet", "-am", "candidate"]);
        let refs = git(&checkout, &["show-ref"]);
        seeddesk_atomic_file::write(checkout.join("fixture"), "dirty").unwrap();
        let output = temporary.path().join("source.bundle");
        create_source_bundle(&checkout.join(".git/objects"), &base, &output).unwrap();
        assert_eq!(git(&checkout, &["show-ref"]), refs);
        assert_eq!(
            fs::read_to_string(checkout.join("fixture")).unwrap(),
            "dirty"
        );
        let clone = temporary.path().join("guest-source");
        git(
            temporary.path(),
            &[
                "clone",
                "--quiet",
                output.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        assert_eq!(git(&clone, &["rev-parse", "HEAD"]), base);
        assert_eq!(fs::read_to_string(clone.join("fixture")).unwrap(), "base");
        assert!(!output.with_extension("source-git").exists());
    }

    #[test]
    fn the_guest_share_links_executables_and_copies_a_script_as_executable() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        let artifacts = temporary.path().join("bundle");
        fs::create_dir(&artifacts).unwrap();
        seeddesk_atomic_file::write(artifacts.join("seeddesk"), "binary").unwrap();
        fs::set_permissions(
            artifacts.join("seeddesk"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let script = temporary.path().join("portal_client.py");
        seeddesk_atomic_file::write(&script, "print()").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        let work = temporary.path().join("work");
        fs::create_dir(&work).unwrap();
        let medium = [
            PlanMediumEntry {
                artifact: Some("seeddesk".to_owned()),
                path: None,
                name: "seeddesk".to_owned(),
            },
            PlanMediumEntry {
                artifact: None,
                path: Some(script.clone()),
                name: "portal-client".to_owned(),
            },
        ];
        let share = stage_artifact_share(&artifacts, &medium, &work).unwrap();
        assert_eq!(share, work.join("artifact-source"));
        let linked = fs::metadata(share.join("seeddesk")).unwrap();
        assert_eq!(
            linked.ino(),
            fs::metadata(artifacts.join("seeddesk")).unwrap().ino()
        );
        let copied = fs::metadata(share.join("portal-client")).unwrap();
        assert_eq!(copied.permissions().mode() & 0o777, 0o755);
        assert_ne!(copied.ino(), fs::metadata(&script).unwrap().ino());
        assert_eq!(
            fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o644,
            "staging never changes the file it came from"
        );
        assert!(!work.join("artifacts.iso").exists());
    }
}

#[cfg(test)]
mod plan_failure_tests {
    use super::*;
    use crate::vm_controller::failure_report::{
        chat_reason, report_text, FailedGuest, MAX_CHAT_REASON_BYTES,
    };

    /// Real `tests/vm/vm_substrate.py` error when a concurrent janitor alters a sealed image's
    /// timestamps mid-validation, which originally surfaced to chats as only the first kilobyte of
    /// a traceback.
    const INTEGRITY_FAILURE: &str = "the validated provisioned VM cache image was modified \
        while it was validated: modification time 2026-10-04T05:19:29.811023417Z became \
        2026-10-04T05:19:30.452290913Z; status-change time 2026-10-04T05:19:29.811023417Z \
        became 2026-10-04T05:19:30.452290913Z. Its size, mode and owner are unchanged, so its \
        bytes were most likely untouched: another process marked or linked the sealed file \
        while it was validated. Repair: validate it again once that operation has finished. \
        Verify: stat tests/vm/cache/provisioned-424ae181edee.qcow2";
    const RETRY_REASON: &str = "the shared VM cache changed while this boot validated it, in \
        a way that leaves the sealed image as it was";

    /// A traceback longer than everything a chat is given, as the real one was.
    fn traceback(exception: &str) -> String {
        let mut text = String::from("Traceback (most recent call last):\n");
        for depth in 0..24 {
            text.push_str(&format!(
                "  File \"/srv/checkout/tests/vm/vm_acceptance/module_{depth}.py\", line \
                 {depth}, in frame_{depth}\n    call_{depth}(arguments)\n"
            ));
        }
        text.push_str(exception);
        text.push('\n');
        text
    }

    fn reported_integrity_failure() -> String {
        let summary = serde_json::json!({
            "schema": PLAN_FAILURE_SCHEMA,
            "message": INTEGRITY_FAILURE,
            "exception": "CacheFileChanged",
            "retry": "expected",
            "retry_reason": RETRY_REASON,
            "compared": {"file": "provisioned VM cache image"},
        });
        format!(
            "{INTEGRITY_FAILURE}\nBooting again is expected to work: {RETRY_REASON}.\n\
             {PLAN_FAILURE_MARKER} {summary}\n{}",
            traceback(&format!(
                "vm_acceptance.core.CacheFileChanged: {INTEGRITY_FAILURE}"
            ))
        )
    }

    fn failed_plan(stderr: &str) -> anyhow::Error {
        failed_plan_with_script(
            "import sys\n\
             sys.stderr.write(open(__file__[:-3] + '.stderr').read())\n\
             sys.exit(1)\n",
            stderr,
        )
    }

    fn failed_plan_with_script(script: &str, stderr: &str) -> anyhow::Error {
        let temporary = tempfile::tempdir().unwrap();
        let substrate = temporary.path().join("tests/vm/vm_substrate.py");
        fs::create_dir_all(substrate.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(substrate.with_extension("stderr"), stderr).unwrap();
        seeddesk_atomic_file::write(&substrate, script).unwrap();
        let work = temporary.path().join("work");
        fs::create_dir(&work).unwrap();
        plan_interactive_guest(
            temporary.path(),
            VmPlanPlaces {
                work: &work,
                qmp: &work.join(QMP_SOCKET_NAME),
            },
            40_000,
            &[],
            VmPlanSource {
                source_bundle: &work.join("seeddesk-source.bundle"),
                fixture_root: temporary.path(),
            },
            "dc4e304b4e016d0d34373acd3cfc6b1ca313c956",
            VmProfile::Normal,
        )
        .expect_err("the stand-in substrate fails")
    }

    #[test]
    fn interactive_planning_can_read_its_own_descriptor_references() {
        let error = failed_plan_with_script(
            r#"import os
import sys
with open(__file__, 'rb') as held:
    with open(f'/proc/{os.getpid()}/fd/{held.fileno()}', 'rb') as reference:
        expected = os.fstat(held.fileno())
        actual = os.fstat(reference.fileno())
        if (actual.st_dev, actual.st_ino) != (expected.st_dev, expected.st_ino):
            raise RuntimeError('descriptor reference selected another file')
        if reference.read() != held.read():
            raise RuntimeError('descriptor reference changed the held bytes')
sys.stderr.write('own descriptor reference validated\n')
sys.exit(1)
"#,
            "",
        );
        assert!(
            error
                .to_string()
                .contains("own descriptor reference validated"),
            "the planner must resolve the PID its namespace actually returned: {error:#}"
        );
    }

    #[test]
    fn a_failed_integrity_check_reaches_the_chat_with_its_message_intact() {
        let stderr = reported_integrity_failure();
        assert!(stderr.len() > MAX_CHAT_REASON_BYTES);
        let error = failed_plan(&stderr);
        let report = ".artifacts/vm-lab-failures/1791091171000-incarnation-26.log";
        let reason = chat_reason(&error, Some(report), true);

        assert!(reason.len() <= MAX_CHAT_REASON_BYTES, "{}", reason.len());
        assert!(
            reason.starts_with(&format!(
                "the VM substrate could not describe a guest boot: {INTEGRITY_FAILURE}."
            )),
            "{reason}"
        );
        assert!(
            reason.contains(&format!(
                "Booting again is expected to work: {RETRY_REASON}."
            )),
            "{reason}"
        );
        assert!(reason.contains(report), "{reason}");
        assert!(!reason.contains("Traceback"), "{reason}");

        let kept = report_text(
            &FailedGuest {
                chat: "00000000000000000000000000000008",
                epoch: 1,
                incarnation: 26,
                revision: "dc4e304b4e016d0d34373acd3cfc6b1ca313c956",
                profile: "normal",
                failed_unix_ms: 1_791_091_171_000,
            },
            &error,
        );
        assert!(
            kept.contains("File \"<path>\", line 23, in frame_23"),
            "the whole traceback is kept: {kept}"
        );
        assert!(kept.contains(PLAN_FAILURE_MARKER), "{kept}");
        assert!(
            kept.ends_with(&format!(
                "vm_acceptance.core.CacheFileChanged: {INTEGRITY_FAILURE}\n"
            )),
            "{kept}"
        );
    }

    #[test]
    fn an_older_substrates_traceback_still_names_its_failure_first() {
        let exception = "RuntimeError: the validated provisioned VM cache image was modified. \
            Repair: stop every guest using this cache entry and rebuild it. Verify: stat \
            /srv/checkout/tests/vm/cache/provisioned-424ae181edee.qcow2";
        let failure = VmPlanFailure::from_output(&traceback(exception));
        let reason = chat_reason(&anyhow::Error::new(failure), None, true);
        assert!(
            reason.starts_with(
                "the VM substrate could not describe a guest boot: RuntimeError: the validated \
                 provisioned VM cache image was modified. Repair: stop every guest using this \
                 cache entry and rebuild it. Verify: stat <path>"
            ),
            "{reason}"
        );
        assert!(
            reason.ends_with("(everything the guest wrote was kept)"),
            "{reason}"
        );
    }

    #[test]
    fn a_summary_this_controller_cannot_read_falls_back_to_the_traceback() {
        for summary in [
            serde_json::json!({"schema": 2, "message": "new", "retry": "expected", "retry_reason": ""}),
            serde_json::json!({"schema": 1, "message": "odd", "retry": "maybe", "retry_reason": ""}),
            serde_json::json!({"schema": 1, "message": " ", "retry": "expected", "retry_reason": ""}),
        ] {
            let failure = VmPlanFailure::from_output(&format!(
                "{PLAN_FAILURE_MARKER} {summary}\n{}",
                traceback("OSError: the cache disk is gone")
            ));
            assert_eq!(
                failure.to_string(),
                "the VM substrate could not describe a guest boot: OSError: the cache disk is gone."
            );
        }
    }

    #[test]
    fn a_failure_without_a_traceback_is_reported_whole() {
        let failure = VmPlanFailure::from_output(
            "no provisioned VM image matches this checkout's guest environment (424ae181). The \
             acceptance gate builds it: run make check once.\n",
        );
        assert_eq!(
            failure.to_string(),
            "the VM substrate could not describe a guest boot: no provisioned VM image matches \
             this checkout's guest environment (424ae181). The acceptance gate builds it: run \
             make check once."
        );
    }
}

#[cfg(test)]
mod artifact_completeness_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn normal_and_fault_profiles_require_sdscheduler_and_fault_artifacts() {
        let directory = tempfile::tempdir().unwrap();
        let artifacts = directory.path();
        let write = |name: &str| {
            let path = artifacts.join(name);
            seeddesk_atomic_file::write(&path, b"fixture executable").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        };
        for name in REQUIRED_BASE_ARTIFACTS {
            if name != "sdscheduler" {
                write(name);
            }
        }
        assert!(format!("{:#}", artifact_names(artifacts).unwrap_err()).contains("sdscheduler"));
        write("sdscheduler");
        artifact_names(artifacts).unwrap();
        for name in [
            "seeddesk-fault",
            "seeddeskctl-fault",
            "seeddesk-desktop-fault",
            "seeddesk-renderer-fault",
        ] {
            write(name);
        }
        assert!(!artifacts_support_fault_profile(artifacts));
        write("seeddesk-app-catalog-fault");
        assert!(artifacts_support_fault_profile(artifacts));
    }
}

#[cfg(test)]
mod lab_tests {
    use super::*;
    use crate::workspace::vm_lab_sandbox_fixture::{LabFixture, CHAT};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let runtime = temporary.path().join("runtime");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let work = temporary.path().join("vm").join(CHAT);
        (temporary, runtime, work)
    }

    #[test]
    fn a_labs_control_folder_is_named_by_its_chat_in_the_private_runtime_folder() {
        let (_temporary, runtime, work) = folders();
        assert_eq!(
            lab_qmp_folder(&runtime, &work).unwrap(),
            runtime.join(format!("seeddesk-vm-{CHAT}"))
        );
        let longest_session_socket = format!("/run/user/{}/seeddesk-vm-{CHAT}/qmp.sock", u32::MAX);
        assert!(longest_session_socket.len() <= MAX_SOCKET_PATH_BYTES);
    }

    #[test]
    fn a_control_folder_is_refused_without_a_private_runtime_folder_or_a_chat() {
        let (temporary, runtime, work) = folders();
        let refused = |runtime: &Path, work: &Path| {
            format!("{:#}", lab_qmp_folder(runtime, work).unwrap_err())
        };
        assert!(refused(&temporary.path().join("missing"), &work)
            .starts_with(NO_PRIVATE_RUNTIME_FOLDER));
        let link = temporary.path().join("link");
        std::os::unix::fs::symlink(&runtime, &link).unwrap();
        assert!(refused(&link, &work).starts_with(NO_PRIVATE_RUNTIME_FOLDER));
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(refused(&runtime, &work).starts_with(NO_PRIVATE_RUNTIME_FOLDER));
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        for leaf in [
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef",
            "0123456789abcdef0123456789abcdeg",
        ] {
            assert!(
                refused(&runtime, &work.with_file_name(leaf)).contains("is not named by a chat"),
                "{leaf}"
            );
        }
        let deep = runtime.join("a".repeat(60));
        fs::create_dir(&deep).unwrap();
        fs::set_permissions(&deep, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(refused(&deep, &work).contains("is longer than the 107 bytes"));
    }

    #[test]
    fn creating_a_control_folder_replaces_a_stale_one_and_refuses_a_link() {
        let (temporary, runtime, work) = folders();
        let folder = lab_qmp_folder(&runtime, &work).unwrap();
        fs::create_dir(&folder).unwrap();
        seeddesk_atomic_file::write(folder.join(QMP_SOCKET_NAME), b"stale").unwrap();
        create_lab_qmp_folder(&folder).unwrap();
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        let metadata = fs::symlink_metadata(&folder).unwrap();
        assert!(metadata.is_dir());
        assert_eq!(metadata.mode() & 0o777, 0o700);

        fs::remove_dir(&folder).unwrap();
        let target = temporary.path().join("target");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &folder).unwrap();
        assert!(create_lab_qmp_folder(&folder).is_err());
        assert!(fs::symlink_metadata(&folder)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn removing_a_control_socket_removes_its_folder_but_never_through_a_link() {
        let (temporary, runtime, work) = folders();
        let folder = lab_qmp_folder(&runtime, &work).unwrap();
        create_lab_qmp_folder(&folder).unwrap();
        seeddesk_atomic_file::write(folder.join(QMP_SOCKET_NAME), b"socket").unwrap();
        remove_lab_qmp_socket(&folder.join(QMP_SOCKET_NAME)).unwrap();
        assert!(!folder.exists());

        let target = temporary.path().join("target");
        fs::create_dir(&target).unwrap();
        seeddesk_atomic_file::write(target.join(QMP_SOCKET_NAME), b"kept").unwrap();
        std::os::unix::fs::symlink(&target, &folder).unwrap();
        remove_lab_qmp_socket(&folder.join(QMP_SOCKET_NAME)).unwrap();
        assert!(fs::symlink_metadata(&folder)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(target.join(QMP_SOCKET_NAME)).unwrap(), b"kept");

        let elsewhere = temporary.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        seeddesk_atomic_file::write(elsewhere.join(QMP_SOCKET_NAME), b"socket").unwrap();
        remove_lab_qmp_socket(&elsewhere.join(QMP_SOCKET_NAME)).unwrap();
        assert!(elsewhere.is_dir());
        assert!(!elsewhere.join(QMP_SOCKET_NAME).exists());
    }

    /// The overlay's `qemu-img` runs through this same runner, in a user and
    /// PID namespace of the runner's own, where Bubblewrap needs a `/proc` of
    /// that namespace. A shell stands in for `qemu-img`.
    #[test]
    fn the_overlays_runner_starts_the_labs_sandbox_and_refuses_a_changed_image() {
        let fixture = LabFixture::new();
        let images = fixture.images();
        let output = run_in_lab_sandbox(
            &fixture.places(true),
            &images,
            &[
                OsStr::new("/usr/bin/sh"),
                OsStr::new("-c"),
                OsStr::new("cat \"$1\" \"$2\" && echo made > \"$3\""), // atomic-write: exempt read only after the sandbox has ended
                OsStr::new("overlay-test"),
                fixture.provisioned.as_os_str(),
                fixture.base.as_os_str(),
                fixture.work.join("guest.qcow2").as_os_str(),
            ],
            "run a stand-in for qemu-img",
        )
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"provisioned image\nbase image\n");
        assert_eq!(
            fs::read(fixture.work.join("guest.qcow2")).unwrap(),
            b"made\n"
        );

        let images = fixture
            .images()
            .with_identity_of(0, fs::File::open(&fixture.third).unwrap());
        let refusal = create_overlay(
            &fixture.places(false),
            &images,
            &fixture.provisioned,
            &fixture.work.join("guest.qcow2"),
        )
        .unwrap_err();
        assert_eq!(refusal.to_string(), VM_IMAGE_CHANGED);
    }
}
