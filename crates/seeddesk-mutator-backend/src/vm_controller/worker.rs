//! Guest boot, readiness, request-loop ownership, and shutdown.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::{Child, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::system::VT_NUMBER;
use serde_json::{json, Value};

use super::calls::VmCallTicket;
use super::calls::VM_WORK_QUEUE_CAPACITY;
use super::display::visible_output_count;
use super::display::PointerLocation;
use super::display::PointerSize;
use super::display::PointerTopology;
use super::display::RELATIVE_POINTER_GUEST_NAME;
use super::failure_report::{chat_reason, report_name, report_text, retain_report, FailedGuest};
use super::guest::Guest;
use super::guest::GUEST_COMMAND_TIMEOUT;
use super::input::{input_delivery_failure, InputCancellation};
use super::operations::apps::{launchable_applications, GuestCatalogApplication};
use super::planning::artifact_names;
use super::planning::create_lab_qmp_folder;
use super::planning::create_overlay;
use super::planning::create_source_bundle;
use super::planning::interactive_slot_layout;
use super::planning::interactive_vm_preflight;
use super::planning::lab_qmp_folder;
use super::planning::plan_interactive_guest;
use super::planning::private_runtime_folder;
use super::planning::remove_lab_qmp_socket;
use super::planning::stage_artifact_share;
use super::planning::EmulatorStderr;
use super::planning::VmPlanPlaces;
use super::planning::VmPlanSource;
use super::planning::QMP_SOCKET_NAME;
use super::planning::VM_IMAGE_CHANGED;
use super::process::bounded;
use super::process::one_line;
use super::process::without_host_paths;
use super::request::VmRequestStop;
use super::run_record::process_start_ticks;
use super::run_record::vm_run_paths;
use super::run_record::write_vm_run_record;
use super::run_record::VmRunPaths;
use super::run_record::VmRunRecord;
use super::run_record::REAP_TIMEOUT;
use super::run_record::RUN_RECORD_SCHEMA;
use super::run_record::SHUTDOWN_TIMEOUT;
use super::slots::offer_for_vm_slots;
use super::slots::slot_port;
use super::slots::slots_for_profile;
use super::slots::HeldVmSlots;
use super::slots::SLOT_POLL_INTERVAL;
use crate::diagnostic_line;
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply, VmProfile, VmToolRequest};
use crate::vm_lease::{VmAuthority, VmLifecyclePhase, VmReadyFacts};
use crate::workspace::{VmLabImages, VmLabPlaces};

/// How long a guest is given to answer SSH after QEMU starts.
pub(super) const BOOT_TIMEOUT: Duration = Duration::from_secs(240);
/// How long the guest's own installation and desktop launch may take.
pub(super) const SETUP_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the desktop is given to draw its first frame.
pub(super) const DESKTOP_READY_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug)]
pub enum VmWorkerEvent {
    Waiting {
        authority: VmAuthority,
        detail: String,
    },
    SlotHeld {
        authority: VmAuthority,
        slot: usize,
    },
    Progress {
        authority: VmAuthority,
        phase: VmLifecyclePhase,
        detail: String,
    },
    Ready {
        authority: VmAuthority,
        facts: VmReadyFacts,
    },
    Health {
        authority: VmAuthority,
        desktop_ready: bool,
        desktop_failure: Option<String>,
    },
    Failed {
        authority: VmAuthority,
        reason: String,
    },
    Stopped {
        authority: VmAuthority,
    },
}

#[derive(Clone, Debug)]
pub struct VmWorkerConfig {
    /// Held through scratch teardown and inherited by QEMU itself, so archive
    /// cleanup cannot pass the process fence during guest exit after a crash.
    pub process_lease: std::sync::Arc<crate::ChatProcessLease>,
    pub chat_identity: String,
    pub chat_id: u64,
    pub authority: VmAuthority,
    pub nonce: String,
    /// The canonical checkout, which owns the shared provisioned VM cache and
    /// the harness that fills it.
    pub canonical_root: PathBuf,
    /// The repository's common Git directory, whose `objects` folder holds the
    /// committed revision bundled for the guest.
    pub common_git_directory: PathBuf,
    /// The pinned protected directory holding this chat's exact runtime bundle.
    pub artifacts: PathBuf,
    /// The exact clean checkout from which a bounded Git bundle is made for
    /// the guest. It is revalidated against `revision_oid` before QEMU starts.
    pub workspace: PathBuf,
    pub revision_oid: String,
    pub accepted: bool,
    pub profile: VmProfile,
    pub state_directory: PathBuf,
}
pub struct VmWorkJob {
    pub authority: VmAuthority,
    pub request: VmToolRequest,
    pub reply: crate::events::mpsc::SyncSender<VmPortalReply>,
    pub(super) call: Option<VmCallTicket>,
}

/// One grant-scoped lifecycle request handed back to the chat host's serial
/// state machine. The portal never performs lifecycle transitions itself.
pub struct VmLifecycleJob {
    pub epoch: u64,
    pub request: VmToolRequest,
    pub reply: crate::events::mpsc::SyncSender<VmPortalReply>,
}

pub struct VmWorkerHandle {
    pub(super) authority: VmAuthority,
    pub(super) jobs: crate::events::mpsc::SyncSender<VmWorkJob>,
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stop_ready: std::sync::Arc<seeddesk_wait::Flag>,
    pub(super) thread: Option<std::thread::JoinHandle<()>>,
}

impl VmWorkerHandle {
    pub fn start(
        config: VmWorkerConfig,
        events: crate::events::mpsc::Sender<VmWorkerEvent>,
    ) -> Result<Self> {
        let authority = config.authority;
        // Bounded queue absorbs viewer/agent hand-off race; portal timeout exceeds job timeout so
        // timed-out jobs cannot silently start.
        let (jobs, incoming) =
            crate::events::mpsc::sync_channel::<VmWorkJob>(VM_WORK_QUEUE_CAPACITY);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stop = std::sync::Arc::clone(&stop);
        let stop_ready = std::sync::Arc::new(seeddesk_wait::Flag::new()?);
        let worker_stop_ready = std::sync::Arc::clone(&stop_ready);
        let thread = std::thread::Builder::new()
            .name(format!("mutator-vm-{}", config.chat_id))
            .spawn(move || run_vm_worker(config, events, incoming, worker_stop, worker_stop_ready))
            .context("start this chat's VM worker")?;
        Ok(Self {
            authority,
            jobs,
            stop,
            stop_ready,
            thread: Some(thread),
        })
    }

    #[must_use]
    pub const fn authority(&self) -> VmAuthority {
        self.authority
    }

    #[must_use]
    pub fn jobs(&self) -> crate::events::mpsc::SyncSender<VmWorkJob> {
        self.jobs.clone()
    }

    /// Ask the worker to shut its guest down. Authority is already gone by the
    /// time this is called; this only begins the reaping the slot waits for.
    pub fn request_stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.stop_ready.raise();
    }

    #[must_use]
    pub fn finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }

    pub fn join(&mut self) {
        self.request_stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for VmWorkerHandle {
    fn drop(&mut self) {
        self.join();
    }
}

#[derive(Default)]
pub(super) struct VmBootResources {
    slot: Option<HeldVmSlots>,
    guest: Option<Guest>,
    recorded: bool,
}

pub(super) fn run_vm_worker(
    config: VmWorkerConfig,
    events: crate::events::mpsc::Sender<VmWorkerEvent>,
    jobs: crate::events::mpsc::Receiver<VmWorkJob>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stop_ready: std::sync::Arc<seeddesk_wait::Flag>,
) {
    let authority = config.authority;
    let paths = vm_run_paths(&config.state_directory, &config.chat_identity);
    let mut resources = VmBootResources::default();
    let _ = diagnostic_line(format!(
        "mutator_vm_boot chat={} epoch={} incarnation={} step=preflight\n",
        config.chat_identity, authority.epoch, authority.incarnation
    ));
    let mut outcome = interactive_vm_preflight(&config.canonical_root)
        .and_then(|()| boot_interactive_guest(&config, &paths, &events, &stop, &mut resources))
        .and_then(|ready| {
            if !ready {
                return Ok(());
            }
            let guest = resources
                .guest
                .as_mut()
                .expect("a ready worker has a guest");
            serve_vm_requests_with_stop(guest, authority, &jobs, &events, &stop, Some(&stop_ready))
        });
    // Must tear down in order: guest, record, then slot (slot is free only once QEMU exits).
    let VmBootResources {
        slot,
        guest,
        recorded,
    } = resources;
    if let Some(mut guest) = guest {
        shutdown_guest(&mut guest);
    }
    // Failed guests keep their scratch. Successful teardown must remove it
    // before forgetting recovery; a failed removal remains retryable.
    let mut cleanup_failed = false;
    if outcome.is_ok() {
        if let Err(error) = super::run_record::remove_vm_scratch(&paths.directory) {
            cleanup_failed = true;
            outcome = Err(error);
        }
    }
    let retained = outcome.is_err().then(|| paths.directory.clone());
    if recorded && !cleanup_failed {
        if let Err(error) = fs::remove_file(&paths.record) {
            if error.kind() != std::io::ErrorKind::NotFound {
                outcome = Err(error).context("retire the stopped VM recovery record");
            }
        }
    }
    drop(slot);
    let _ = events.send(match outcome {
        Ok(()) => VmWorkerEvent::Stopped { authority },
        Err(error) => {
            // The chat is told scratch was kept, never the host path (which would be scrubbed
            // anyway).
            // Its message names only the worktree-relative path to the complete report.
            let failed = FailedGuest {
                chat: &config.chat_identity,
                epoch: authority.epoch,
                incarnation: authority.incarnation,
                revision: &config.revision_oid,
                profile: config.profile.wire(),
                failed_unix_ms: crate::vm_controller::now_unix_ms(),
            };
            let report = match retain_report(
                &config.workspace,
                &report_name(&failed),
                &report_text(&failed, &error),
            ) {
                Ok(report) => Some(report),
                Err(report_error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_vm_failure_report_unwritten chat={} reason={}\n",
                        config.chat_identity,
                        one_line(&format!("{report_error:#}"), 512)
                    ));
                    None
                }
            };
            // Keep the unscrubbed sentence here too because the chat's copy is scrubbed and clipped
            // to a header line;
            // the retained directory shows what the guest did, whereas only this records which step
            // failed and why.
            let _ = diagnostic_line(format!(
                "mutator_vm_failed chat={} epoch={} incarnation={} retained={} reason={}\n",
                config.chat_identity,
                authority.epoch,
                authority.incarnation,
                retained
                    .as_ref()
                    .map_or_else(|| "none".to_owned(), |path| path.display().to_string()),
                one_line(&format!("{error:#}"), 512)
            ));
            VmWorkerEvent::Failed {
                authority,
                reason: chat_reason(&error, report.as_deref(), retained.is_some()),
            }
        }
    });
}

/// Take a slot, start a guest, install this chat's exact bundle in it, and
/// report it ready. Answers `false` when the person took the request away
/// before it became a VM.
pub(super) fn boot_interactive_guest(
    config: &VmWorkerConfig,
    paths: &VmRunPaths,
    events: &crate::events::mpsc::Sender<VmWorkerEvent>,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    resources: &mut VmBootResources,
) -> Result<bool> {
    use std::sync::atomic::Ordering;
    let VmBootResources {
        slot: slot_out,
        guest: guest_out,
        recorded,
    } = resources;
    let authority = config.authority;
    // A boot is minutes long and can end at any of a dozen steps, most of
    // them inside a machine nobody can see. One bounded, content-free line
    // per step is what turns "it failed" into "it failed here".
    let step = |name: &str| {
        let _ = diagnostic_line(format!(
            "mutator_vm_boot chat={} epoch={} incarnation={} step={name}\n",
            config.chat_identity, authority.epoch, authority.incarnation
        ));
    };
    let progress = |phase: VmLifecyclePhase, detail: &str| {
        let _ = events.send(VmWorkerEvent::Progress {
            authority,
            phase,
            detail: detail.to_owned(),
        });
    };
    let names = artifact_names(&config.artifacts)?;

    // Resolve slot layout before full plan so waiting runs do not validate the 1GB image.
    super::run_record::retain_previous_vm_scratch(paths)?;
    fs::create_dir_all(&paths.directory)
        .with_context(|| format!("create {}", paths.directory.display()))?;
    fs::set_permissions(&paths.directory, fs::Permissions::from_mode(0o700))?;
    // Resolved before a slot is waited for: a host without a private runtime
    // folder refuses at once rather than after capacity was found for it.
    let qmp_folder = lab_qmp_folder(&private_runtime_folder()?, &paths.directory)?;
    let qmp = qmp_folder.join(QMP_SOCKET_NAME);
    step("slots");
    let slots = interactive_slot_layout(&config.canonical_root)?;

    let required_slots = slots_for_profile(config.profile, slots.count);
    let slot = loop {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        match offer_for_vm_slots(&slots.lock_path, slots.count, required_slots)? {
            Ok(slot) => break slot,
            Err(detail) => {
                let _ = events.send(VmWorkerEvent::Waiting { authority, detail });
                let woken = seeddesk_core::clock::behaviour() + SLOT_POLL_INTERVAL;
                while seeddesk_core::clock::behaviour() < woken {
                    if stop.load(Ordering::Acquire) {
                        return Ok(false);
                    }
                    #[allow(clippy::disallowed_methods)]
                    // sleep: exempt a slot another checkout frees is announced only to a taker blocked on
                    // that one slot's lock; the slots are offered again after a while, and
                    // the lab's stop is a flag looked at every 50 ms
                    let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                        woken
                            .saturating_duration_since(seeddesk_core::clock::behaviour())
                            .min(Duration::from_millis(50)),
                    ));
                }
            }
        }
    };
    let slot_number = slot.primary_number();
    let _ = events.send(VmWorkerEvent::SlotHeld {
        authority,
        slot: slot_number,
    });
    let port = slot_port(slot.primary_index(), slots.port_base, slots.port_span)?;
    *slot_out = Some(slot);

    step("source");
    progress(
        VmLifecyclePhase::PreparingGuest,
        "Preparing the exact source and runtime for the guest.",
    );
    let source_bundle = paths.directory.join("seeddesk-source.bundle");
    create_source_bundle(
        &config.common_git_directory.join("objects"),
        &config.revision_oid,
        &source_bundle,
    )?;
    step("plan");
    let plan = plan_interactive_guest(
        &config.canonical_root,
        VmPlanPlaces {
            work: &paths.directory,
            qmp: &qmp,
        },
        port,
        &names,
        VmPlanSource {
            source_bundle: &source_bundle,
            fixture_root: &config.workspace,
        },
        &config.revision_oid,
        config.profile,
    )?;
    ensure!(
        plan.slot.lock_path == slots.lock_path && plan.slot.count == slots.count,
        "the VM substrate described a different slot layout than the one this guest's slot \
         was taken from"
    );
    if stop.load(Ordering::Acquire) {
        return Ok(false);
    }
    step("medium");
    let share = stage_artifact_share(&config.artifacts, &plan.medium, &paths.directory)?;
    // Opened once: the overlay's sandbox and the emulator's bind these same
    // files, and each checks its mounts against the identities kept here.
    let images = VmLabImages::open(&plan.provisioned_image, &plan.base_image)?;
    let overlay = paths.directory.join("guest.qcow2");
    step("overlay");
    create_overlay(
        &VmLabPlaces {
            work: &paths.directory,
            share: &share,
            qmp_folder: None,
        },
        &images,
        &plan.provisioned_image,
        &overlay,
    )?;
    if stop.load(Ordering::Acquire) {
        return Ok(false);
    }
    ensure!(share.is_dir(), "the files the guest reads were not staged");

    // Every SSH command to this guest checks its host key against this one
    // line; written before the guest exists, so no first answer is trusted.
    seeddesk_core::runtime_installation::write_private_file(
        paths.directory.join("known_hosts"),
        super::guest::guest_known_hosts(&plan.guest_host_key_alias, &plan.guest_host_public_key)?,
    )
    .context("write the interactive guest's known-hosts file")?;
    let leases = [
        slot_out
            .as_ref()
            .context("the interactive guest has no capacity lease")?
            .file
            .as_raw_fd(),
        config.process_lease.file.as_raw_fd(),
    ];
    step("qemu");
    progress(
        VmLifecyclePhase::StartingGuest,
        "Starting the guest emulator on its private overlay.",
    );
    create_lab_qmp_folder(&qmp_folder)?;
    let started = spawn_lab_emulator(
        &plan.qemu,
        &VmLabPlaces {
            work: &paths.directory,
            share: &share,
            qmp_folder: Some(&qmp_folder),
        },
        &images,
        &leases,
    );
    drop(images);
    let LabEmulator {
        mut process,
        stderr: emulator_stderr,
    } = match started {
        Ok(emulator) => emulator,
        Err(error) => {
            let _ = remove_lab_qmp_socket(&qmp);
            return Err(error);
        }
    };
    let qemu_pid = process.id();
    let Some(qemu_start_ticks) = process_start_ticks(qemu_pid).filter(|ticks| *ticks > 0) else {
        let _ = process.kill();
        let _ = crate::wait_observed_child(&mut process);
        let _ = remove_lab_qmp_socket(&qmp);
        bail!("the interactive guest started without a readable process identity");
    };
    // Hand guest ownership to caller before fallible steps: Child does not kill on drop, so early
    // return would leak QEMU and its slot.
    let initial_viewport = PointerSize {
        width: plan.viewport.width,
        height: plan.viewport.height,
    };
    let pointer_topology = PointerTopology::profile_row(config.profile, initial_viewport)?;
    let pointer = pointer_topology.output(0).map(|space| PointerLocation {
        output: 0,
        x: space.snapshot.width / 2,
        y: space.snapshot.height / 2,
    });
    *guest_out = Some(Guest {
        authority,
        process,
        qemu_pid,
        qemu_start_ticks,
        qmp,
        emulator_stderr: Some(emulator_stderr),
        qmp_lock: std::sync::Arc::new(std::sync::Mutex::new(())),
        ssh_key: plan.ssh_key.clone(),
        known_hosts: paths.directory.join("known_hosts"),
        host_key_alias: plan.guest_host_key_alias.clone(),
        guest_user: plan.guest_user.clone(),
        port,
        work: paths.directory.clone(),
        viewport: (plan.viewport.width, plan.viewport.height),
        pointer_topology,
        pointer,
        held_keys: BTreeSet::new(),
        held_buttons: BTreeSet::new(),
        held_wheels: BTreeSet::new(),
        input_state_observer: None,
        applications: BTreeMap::new(),
        performance_directory: plan.performance_directory.clone(),
        launch_command: plan.launch_command.clone(),
        source_root: plan.source_root.clone(),
        revision_oid: config.revision_oid.clone(),
        accepted: config.accepted,
        profile: config.profile,
        touchscreen_available: false,
        touchpad_available: false,
        relative_pointer_available: false,
        pointer_held: false,
        audio_output_available: false,
        desktop_ready: false,
        desktop_failure: None,
        screen_recording: None,
        interaction_capture: None,
        lease_stop: std::sync::Arc::clone(stop),
        interaction_count: 0,
        interaction_call: None,
        experiment_machine: json!({"profile":config.profile.wire(), "cache_key":plan.cache_key, "viewport": [plan.viewport.width, plan.viewport.height], "qemu_machine_arguments": experiment_machine_arguments(&plan.qemu)}),
    });
    let guest = guest_out
        .as_mut()
        .expect("the spawned guest was transferred to its worker");
    write_vm_run_record(
        &paths.record,
        &VmRunRecord {
            schema: RUN_RECORD_SCHEMA,
            chat: config.chat_identity.clone(),
            epoch: authority.epoch,
            incarnation: authority.incarnation,
            nonce: config.nonce.clone(),
            qemu_pid,
            qemu_start_ticks,
            slot: slot_number,
            work: paths.directory.clone(),
            started_unix_ms: crate::vm_controller::now_unix_ms(),
            revision_oid: config.revision_oid.clone(),
            profile: config.profile.wire().to_owned(),
        },
    )?;
    *recorded = true;

    step("ssh");
    progress(
        VmLifecyclePhase::WaitingForGuest,
        "Waiting for the guest operating system to answer securely.",
    );
    let deadline = GUEST_READINESS.deadline(BOOT_TIMEOUT);
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        if let Some(status) = crate::try_wait_observed_child(&mut guest.process)? {
            return Err(emulator_ended(guest, status));
        }
        if guest
            .ssh("true", Duration::from_secs(10))
            .is_ok_and(|output| output.status.success())
        {
            break;
        }
        ensure_deadline(deadline, "the guest never answered SSH")?;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a booting guest announces nothing until it answers SSH
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_secs(2)));
    }
    let marker = guest
        .checked_ssh(
            &format!("cat {}", plan.cache_marker),
            GUEST_COMMAND_TIMEOUT,
            "read the guest's cache identity",
        )?
        .trim()
        .to_owned();
    ensure!(
        marker == plan.cache_key,
        "the booted guest reports cache identity {marker}, not the {} this checkout expects",
        plan.cache_key
    );
    // Keep QEMU/SSH alive on candidate failures below and report degraded desktop, since the VM
    // itself is healthy.
    let desktop_result = (|| -> Result<()> {
        step("install");
        progress(
            VmLifecyclePhase::InstallingCandidate,
            "Installing the exact candidate revision inside the guest.",
        );
        guest.checked_ssh(
            &plan.setup_command,
            SETUP_TIMEOUT,
            "install this chat's build in the guest",
        )?;
        // The fixture's graphical desktop registers its session after setup
        // switches back to it. Wait for the same logind facts the candidate
        // controller requires before asking it to start.
        step("login-session");
        progress(
            VmLifecyclePhase::RestoringSession,
            "Restoring the parallel graphical session required to start SeedDesk.",
        );
        wait_for_guest_login_session(guest)?;
        let activation_before = desktop_activation_count(guest)?;
        step("launch");
        progress(
            VmLifecyclePhase::StartingSeedDesk,
            "Starting the candidate SeedDesk session on its configured VT.",
        );
        guest.checked_ssh(
            &plan.launch_command,
            SETUP_TIMEOUT,
            "start SeedDesk in the guest",
        )?;
        wait_for_seeddesk_login_session(guest)?;
        if config.profile != VmProfile::Vkms {
            step("first-frame");
            progress(
                VmLifecyclePhase::WaitingForDesktop,
                "Waiting for the new SeedDesk session to activate and draw.",
            );
            wait_for_guest_desktop(guest, activation_before)?;
            step("output-geometry");
            guest.refresh_pointer_topology()?;
            let primary = guest
                .pointer_topology
                .output(0)
                .context("the running desktop has no primary output")?;
            guest.viewport = (primary.snapshot.width, primary.snapshot.height);
        }
        Ok(())
    })();
    guest.desktop_ready = desktop_result.is_ok();
    guest.desktop_failure = desktop_result
        .err()
        .map(|error| bounded(&without_host_paths(&format!("{error:#}")), 1024));
    guest.touchscreen_available = config.profile != VmProfile::Vkms
        && guest
            .ssh(
                "grep -Fqx 'QEMU Virtio MultiTouch' /sys/class/input/event*/device/name",
                GUEST_COMMAND_TIMEOUT,
            )
            .is_ok_and(|output| output.status.success());
    guest.touchpad_available = config.profile != VmProfile::Vkms
        && guest
            .ssh(
                "sudo -- /opt/seeddesk/interactive-input status",
                GUEST_COMMAND_TIMEOUT,
            )
            .is_ok_and(|output| output.status.success());
    // Profiles with no display never provision a relative-pointer device because the emulator
    // reaches it via the first display's name.
    // Probe the guest directly like the touchscreen instead of assuming from the profile.
    guest.relative_pointer_available = config.profile != VmProfile::Vkms
        && guest
            .ssh(
                &format!(
                    "grep -Fqx '{RELATIVE_POINTER_GUEST_NAME}' /sys/class/input/event*/device/name"
                ),
                GUEST_COMMAND_TIMEOUT,
            )
            .is_ok_and(|output| output.status.success());
    guest.audio_output_available = guest
        .ssh(
            "uid=$(id -u); export XDG_RUNTIME_DIR=/run/user/$uid; export PULSE_SERVER=unix:/run/user/$uid/pulse/native; sink=$(pactl get-default-sink); test -n \"$sink\"; pactl list short sources | awk -v wanted=\"$sink.monitor\" '$2 == wanted { found=1 } END { exit !found }'",
            GUEST_COMMAND_TIMEOUT,
        )
        .is_ok_and(|output| output.status.success());
    step("input-observer");
    progress(
        VmLifecyclePhase::PreparingGuest,
        "Starting the guest kernel input observer.",
    );
    if let Err(error) = guest.ensure_input_observer(InputCancellation::Boot(stop)) {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        return Err(error);
    }
    step("catalog");
    progress(
        VmLifecyclePhase::ReadingCatalog,
        "Reading the applications available in the guest.",
    );
    // A guest that cannot reduce its own catalog still has the programs the
    // desktop declares itself. Losing the repository apps is a smaller loss
    // than losing the VM, and the ready detail says how many were found.
    let catalog = read_guest_catalog(guest).unwrap_or_else(|error| {
        let _ = diagnostic_line(format!(
            "mutator_vm_catalog_unreadable chat={} error={error:#}\n",
            config.chat_identity
        ));
        Vec::new()
    });
    guest.applications = launchable_applications(&catalog, &names);
    if config.profile != VmProfile::Vkms {
        if !guest.desktop_ready {
            if let Ok((width, height, _)) = guest.screen(0) {
                guest.viewport = (width, height);
                if let Ok(topology) =
                    PointerTopology::profile_row(config.profile, PointerSize { width, height })
                {
                    guest.pointer_topology = topology;
                }
            }
        }
        if let Some(primary) = guest.pointer_topology.output(0) {
            let center = PointerLocation {
                output: 0,
                x: primary.snapshot.width / 2,
                y: primary.snapshot.height / 2,
            };
            guest.pointer = Some(center);
            let _ = guest.place_pointer(center);
        }
    }
    let (width, height) = guest.viewport;
    let facts = VmReadyFacts {
        slot: slot_number,
        width,
        height,
        applications: guest.applications.keys().cloned().collect(),
        outputs: (0..visible_output_count(config.profile)).collect(),
        touchscreen: guest.touchscreen_available,
        touchpad: guest.touchpad_available,
        relative_pointer: guest.relative_pointer_available,
        guest_output_audio: guest.audio_output_available,
        stylus: false,
        source_root: guest.source_root.clone(),
        desktop_ready: guest.desktop_ready,
        desktop_failure: guest.desktop_failure.clone(),
    };
    if stop.load(Ordering::Acquire) {
        return Ok(false);
    }
    let _ = events.send(VmWorkerEvent::Ready { authority, facts });
    Ok(true)
}

/// The guest answering while it boots, restarts, logs in and draws its
/// desktop: every deadline [`ensure_deadline`] checks.
pub(super) const GUEST_READINESS: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_guest_readiness");

pub(super) fn ensure_deadline(deadline: Instant, what: &str) -> Result<()> {
    ensure!(!GUEST_READINESS.expired(deadline), "{what}");
    Ok(())
}

const GUEST_HOST_DESKTOP_SERVICE: &str = "seeddesk-host-desktop.service";

fn guest_host_desktop_probe(require_active: bool) -> String {
    let active_checks = if require_active {
        "test \"$(cat /sys/class/tty/tty0/active)\" = \"tty$vt\" && \\
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Active --value)\" = yes && \\
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=State --value)\" = active && "
    } else {
        ""
    };
    format!(
        "matches=0; selected=; \
         for id in $(/usr/bin/loginctl list-sessions --no-legend --no-pager | awk '{{print $1}}'); \
         do vt=$(/usr/bin/loginctl show-session \"$id\" --property=VTNr --value); \
         kind=$(/usr/bin/loginctl show-session \"$id\" --property=Type --value); \
         if test \"$(/usr/bin/loginctl show-session \"$id\" --property=User --value)\" = 1000 && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Seat --value)\" = seat0 && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Remote --value)\" = no && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Class --value)\" = user && \
         test \"$vt\" != {VT_NUMBER} && test \"$vt\" -gt 0 2>/dev/null && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=TTY --value)\" = \"tty$vt\" && \
         {active_checks}case \"$kind\" in x11|wayland) true;; *) false;; esac; \
         then matches=$((matches + 1)); selected=$vt; fi; done; \
         test \"$matches\" = 1 && printf '%s\\n' \"$selected\""
    )
}

/// Wait for the guest's real local parallel graphical session, on whichever VT
/// the fixture assigned it.
pub(super) fn wait_for_guest_login_session(guest: &Guest) -> Result<()> {
    let probe = guest_host_desktop_probe(true);
    let deadline = GUEST_READINESS.deadline(Duration::from_secs(60));
    loop {
        if guest
            .ssh(&probe, GUEST_COMMAND_TIMEOUT)
            .is_ok_and(|output| output.status.success())
        {
            return Ok(());
        }
        ensure_deadline(
            deadline,
            "the guest never restored its parallel graphical session",
        )?;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's session is seen only by asking it over SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(500)));
    }
}

/// Weston may exit before registering with logind on an inactive VT; query the unit's TTY instead
/// of hardcoding a VT.
pub(super) fn restore_guest_login_session(guest: &Guest) -> Result<()> {
    let tty = guest.checked_ssh(
        &format!(
            "/usr/bin/systemctl show {GUEST_HOST_DESKTOP_SERVICE} \
             --property=TTYPath --value"
        ),
        GUEST_COMMAND_TIMEOUT,
        "discover the guest's configured parallel graphical VT after reboot",
    )?;
    let tty = tty.trim();
    let vt = tty
        .strip_prefix("/dev/tty")
        .context("the guest's parallel graphical service declared no Linux virtual terminal")?
        .parse::<u8>()
        .context("the guest's parallel graphical service declared an invalid virtual terminal")?;
    ensure!(
        vt > 0 && vt != VT_NUMBER && tty == format!("/dev/tty{vt}"),
        "the guest's parallel graphical service declared an unusable virtual terminal"
    );
    guest.checked_ssh(
        &format!(
            "sudo /usr/bin/chvt {vt} && \
             sudo /usr/bin/systemctl start {GUEST_HOST_DESKTOP_SERVICE}"
        ),
        GUEST_COMMAND_TIMEOUT,
        "activate and start the guest's parallel graphical session after reboot",
    )?;
    wait_for_guest_login_session(guest)
}

/// SeedDesk readiness includes the machine's own session record, not merely a
/// drawn framebuffer. This proves the new broker owns the configured VT and
/// the seat calls its Wayland login session active.
pub(super) fn wait_for_seeddesk_login_session(guest: &Guest) -> Result<()> {
    let probe = format!(
        "test \"$(cat /sys/class/tty/tty0/active)\" = tty{VT_NUMBER} || exit 1; \
         matches=0; \
         for id in $(/usr/bin/loginctl list-sessions --no-legend --no-pager | awk '{{print $1}}'); \
         do if test \"$(/usr/bin/loginctl show-session \"$id\" --property=VTNr --value)\" = {VT_NUMBER}; \
         then matches=$((matches + 1)); \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Name --value)\" = seedtest && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Seat --value)\" = seat0 && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Desktop --value)\" = SeedDesk && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Type --value)\" = wayland && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Class --value)\" = user && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Active --value)\" = yes && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=Remote --value)\" = no && \
         test \"$(/usr/bin/loginctl show-session \"$id\" --property=State --value)\" = active || exit 1; \
         fi; done; test \"$matches\" = 1"
    );
    let deadline = GUEST_READINESS.deadline(Duration::from_secs(60));
    loop {
        if guest
            .ssh(&probe, GUEST_COMMAND_TIMEOUT)
            .is_ok_and(|output| output.status.success())
        {
            return Ok(());
        }
        ensure_deadline(
            deadline,
            "SeedDesk never registered an active login session on its configured VT",
        )?;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's login sessions are seen only by asking it over SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(500)));
    }
}

pub(super) fn desktop_activation_count(guest: &Guest) -> Result<u64> {
    let count = guest.checked_ssh(
        "sudo journalctl -b -t seeddesk --no-pager -o cat | grep -c '\"event\":\"desktop_generation_activated\"' || true",
        GUEST_COMMAND_TIMEOUT,
        "read this boot's desktop activation count",
    )?;
    count
        .trim()
        .parse()
        .context("decode this boot's desktop activation count")
}

/// Wait until a desktop activation newer than `activation_before` has
/// actually drawn something. Scoping the count to this boot makes the same
/// check sound both for an in-place SeedDesk restart and after a guest reboot.
pub(super) fn wait_for_guest_desktop(guest: &Guest, activation_before: u64) -> Result<()> {
    let deadline = GUEST_READINESS.deadline(DESKTOP_READY_TIMEOUT);
    loop {
        if desktop_activation_count(guest).is_ok_and(|count| count > activation_before)
            && guest.screen_is_drawn()?
        {
            return Ok(());
        }
        ensure_deadline(deadline, "the guest's desktop never drew its first frame")?;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the guest's desktop is seen only by asking it over SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_secs(2)));
    }
}

/// How many distinct colours a frame has, up to `limit`.
/// A cleared screen has 1, whereas a rendered desktop (background, bar, clock) has
/// many—distinguishing activation from visible drawing.
pub(super) fn distinct_colours(rgba: &[u8], limit: usize) -> usize {
    let mut seen = std::collections::BTreeSet::new();
    for pixel in rgba.as_chunks::<4>().0.iter().step_by(97) {
        seen.insert([pixel[0], pixel[1], pixel[2]]);
        if seen.len() >= limit {
            break;
        }
    }
    seen.len()
}

pub(super) fn read_guest_catalog(guest: &Guest) -> Result<Vec<GuestCatalogApplication>> {
    // The catalog carries every application's icon, which is megabytes of
    // Base64 nobody here needs. Reduce it in the guest to the fields
    // this controller reads.
    let reduced = guest.checked_ssh(
        "/opt/seeddesk/seeddesk-app-catalog --seeddesk-app-catalog | \
         python3 -c 'import json,sys; d=json.load(sys.stdin); \
print(json.dumps([{k:a[k] for k in [\"id\",\"title\",\"artifact\",\"noninteractive\",\"unlisted\"]} for a in d[\"applications\"]]))'",
        GUEST_COMMAND_TIMEOUT,
        "read the guest's application catalog",
    )?;
    let decoded: Vec<GuestCatalogApplication> =
        serde_json::from_str(reduced.trim()).context("decode the guest's application catalog")?;
    Ok(decoded)
}

#[cfg(test)]
pub(super) fn serve_vm_requests(
    guest: &mut Guest,
    authority: VmAuthority,
    jobs: &crate::events::mpsc::Receiver<VmWorkJob>,
    events: &crate::events::mpsc::Sender<VmWorkerEvent>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    serve_vm_requests_with_stop(guest, authority, jobs, events, stop, None)
}

fn serve_vm_requests_with_stop(
    guest: &mut Guest,
    authority: VmAuthority,
    jobs: &crate::events::mpsc::Receiver<VmWorkJob>,
    events: &crate::events::mpsc::Sender<VmWorkerEvent>,
    stop: &std::sync::atomic::AtomicBool,
    stop_ready: Option<&seeddesk_wait::Flag>,
) -> Result<()> {
    use crate::events::mpsc::{RecvTimeoutError, TryRecvError};
    use std::{os::fd::AsFd, sync::atomic::Ordering};
    let readiness = stop_ready.map(|_| jobs.subscribe()).transpose()?;
    let ending = stop_ready
        .map(|_| seeddesk_wait::Process::of_child(&guest.process))
        .transpose()?;
    loop {
        if stop.load(Ordering::Acquire) {
            let _ = guest.release_all_input();
            return Ok(());
        }
        let received =
            if let (Some(ready), Some(ending), Some(cancel)) = (&readiness, &ending, stop_ready) {
                ready.clear()?;
                match jobs.try_recv() {
                    Ok(job) => Ok(job),
                    Err(TryRecvError::Disconnected) => Err(RecvTimeoutError::Disconnected),
                    Err(TryRecvError::Empty) => {
                        let inputs = [
                            (ready.as_fd(), seeddesk_wait::Interest::Readable),
                            (cancel.as_fd(), seeddesk_wait::Interest::Readable),
                            (ending.as_fd(), seeddesk_wait::Interest::Readable),
                        ];
                        let ready = seeddesk_wait::first_ready(&inputs, &seeddesk_wait::Forever)?;
                        if ready == Some(0) {
                            continue;
                        }
                        Err(RecvTimeoutError::Timeout)
                    }
                }
            } else {
                jobs.recv_timeout(Duration::from_millis(200))
            };
        match received {
            Ok(job) => {
                if job.authority != authority || stop.load(Ordering::Acquire) {
                    let _ = guest.release_all_input();
                    let reply = VmPortalReply::new(
                        VmPortalOutcome::Revoked,
                        "this chat's VM lease ended before the call could run",
                        json!({}),
                    );
                    if let Some(call) = &job.call {
                        call.finish(&reply, false);
                    }
                    let _ = job.reply.try_send(reply);
                    continue;
                }
                if job.call.as_ref().is_some_and(|call| !call.begin()) {
                    let _ = job.reply.try_send(VmPortalReply::new(
                        VmPortalOutcome::Refused,
                        "The queued VM call was cancelled before it started.",
                        json!({"tool": job.request.tool(), "started": false}),
                    ));
                    continue;
                }
                let request_stop = VmRequestStop {
                    deadline: None,
                    lease: stop,
                    call: job.call.as_ref().map(|call| call.cancel.as_ref()),
                };
                let mut reply = match super::operations::experiment::recorded_request(
                    guest,
                    &job.request,
                    &request_stop,
                    job.call.as_ref().map(|call| call.operation_id.as_str()),
                ) {
                    Ok(reply) => reply,
                    Err(error) => {
                        let input_delivery = input_delivery_failure(&error);
                        let failure = bounded(&without_host_paths(&format!("{error:#}")), 1024);
                        if matches!(
                            job.request,
                            VmToolRequest::RestartGuest | VmToolRequest::RestartSeedDesk { .. }
                        ) && !guest.desktop_ready
                        {
                            // A restart can fail via `?` after already making the desktop
                            // unhealthy.
                            // Preserve that exact lifecycle failure for the health event instead of
                            // leaving the provisional generic reason.
                            guest.desktop_failure = Some(failure.clone());
                        }
                        let release_error = guest.release_all_input().err();
                        let input_released = release_error.is_none();
                        let detail = release_error.as_ref().map_or_else(
                            || failure.clone(),
                            |release| {
                                format!("{failure}; releasing held input also failed: {release:#}")
                            },
                        );
                        let mut data = json!({
                            "tool": job.request.tool(),
                            "input_released": input_released,
                        });
                        if let (Some(object), Some(input_delivery)) =
                            (data.as_object_mut(), input_delivery)
                        {
                            object.insert("input_delivery".to_owned(), input_delivery);
                        }
                        VmPortalReply::new(
                            if stop.load(Ordering::Acquire) {
                                VmPortalOutcome::Revoked
                            } else {
                                VmPortalOutcome::Failed
                            },
                            bounded(&without_host_paths(&detail), 512),
                            data,
                        )
                    }
                };
                let cancellation_observed = job.call.as_ref().is_some_and(VmCallTicket::cancelled);
                if cancellation_observed {
                    guest.cancel_interaction();
                    guest.cancel_screen_recording();
                    let original_outcome = reply.outcome.wire();
                    let original_summary = bounded(&reply.summary, 256);
                    let original_input_delivery = reply.data.get("input_delivery").cloned();
                    let release_error = guest.release_all_input().err();
                    let input_released = release_error.is_none();
                    let mut data = json!({
                        "tool": job.request.tool(),
                        "started": true,
                        "original_outcome": original_outcome,
                        "original_summary": original_summary,
                        "input_released": input_released,
                    });
                    if let (Some(object), Some(input_delivery)) =
                        (data.as_object_mut(), original_input_delivery)
                    {
                        object.insert("input_delivery".to_owned(), input_delivery);
                    }
                    if let (Some(object), Some(error)) = (data.as_object_mut(), release_error) {
                        object.insert(
                            "release_error".to_owned(),
                            json!(bounded(&without_host_paths(&format!("{error:#}")), 512)),
                        );
                    }
                    reply = VmPortalReply::new(
                        VmPortalOutcome::Refused,
                        if input_released {
                            "The VM call was cancelled. A running operation stops only at a safe boundary, so any action completed before cancellation is left intact. Held input was released in the guest."
                        } else {
                            "The VM call was cancelled, but the guest did not confirm that all held input was released. Reprovision the guest if input still appears held."
                        },
                        data,
                    );
                }
                if stop.load(Ordering::Acquire) || !matches!(reply.outcome, VmPortalOutcome::Ok) {
                    let _ = guest.release_all_input();
                }
                if matches!(
                    job.request,
                    VmToolRequest::RestartGuest | VmToolRequest::RestartSeedDesk { .. }
                ) {
                    let _ = events.send(VmWorkerEvent::Health {
                        authority,
                        desktop_ready: guest.desktop_ready,
                        desktop_failure: guest.desktop_failure.clone(),
                    });
                }
                if let Some(call) = &job.call {
                    call.finish(&reply, cancellation_observed);
                }
                if job.reply.try_send(reply).is_err() {
                    let _ = guest.release_all_input();
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(status) = crate::try_wait_observed_child(&mut guest.process)? {
                    bail!("the guest ended on its own: {status}");
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = guest.release_all_input();
                return Ok(());
            }
        }
    }
}

const QEMU_QUIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_qemu_quit");
/// A killed QEMU being reaped, which is what frees its slot.
const QEMU_REAP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_qemu_reap");

pub(super) fn shutdown_guest(guest: &mut Guest) {
    // Stop and join screen recording before quitting QEMU so no sampler thread outlives the
    // authorized incarnation.
    guest.cancel_screen_recording();
    guest.cancel_interaction();
    if crate::try_wait_observed_child(&mut guest.process)
        .ok()
        .flatten()
        .is_none()
    {
        let _ = guest.release_all_input();
        guest.stop_input_observer();
        // Ask QEMU itself to exit cleanly before falling back to a signal. The
        // private overlay records whatever guest state had reached disk; this
        // is an emulator shutdown, not a guest operating-system poweroff.
        let _ = guest.qmp("quit", Value::Null);
        let deadline = QEMU_QUIT.deadline(SHUTDOWN_TIMEOUT);
        observed_child_exit(&mut guest.process, &QEMU_QUIT.until(deadline));
    }
    guest.stop_input_observer();
    if crate::try_wait_observed_child(&mut guest.process)
        .ok()
        .flatten()
        .is_none()
    {
        let _ = guest.process.kill();
    }
    // `guest.process` is the sandbox, which after a kill is reaped before QEMU exits.
    // QEMU's inherited capacity lease keeps the slot held until QEMU itself ends, so the slot frees
    // only once the guest is gone.
    let deadline = QEMU_REAP.deadline(REAP_TIMEOUT);
    observed_child_exit(&mut guest.process, &QEMU_REAP.until(deadline));
    let _ = crate::wait_observed_child(&mut guest.process);
    let _ = remove_lab_qmp_socket(&guest.qmp);
}

/// [`seeddesk_wait::child_exit`] for a supervised sandbox child: once it has
/// reaped the child, the child's number is no longer registered.
fn observed_child_exit(child: &mut Child, bound: &impl seeddesk_wait::Bound) {
    if let Ok(Some(_)) = seeddesk_wait::child_exit(child, bound) {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) {
            crate::forget_supervised_sandbox_child(pid);
        }
    }
}

pub(super) const EMULATOR_STDERR_LOG: &str = "emulator-stderr.log";
const EMULATOR_STDERR_REPORTED_BYTES: u64 = 8 * 1024;

pub(super) struct LabEmulator {
    pub(super) process: Child,
    /// Ends once every copy of the standard-error pipe's write end is closed,
    /// that is once the sandbox has ended, and answers the kept file.
    pub(super) stderr: std::thread::JoinHandle<File>,
}

/// Start `program` in the lab sandbox holding inherited `leases` for its lifetime, with bounded
/// stderr kept in the work folder.
/// Registered with the chat host's reaper of adopted sandbox members and fenced against chat-host
/// death.
pub(super) fn spawn_lab_emulator(
    program: &[String],
    places: &VmLabPlaces<'_>,
    images: &VmLabImages,
    leases: &[RawFd],
) -> Result<LabEmulator> {
    let command = crate::workspace::vm_lab_sandbox(places, images, program)?;
    let log = open_emulator_stderr_log(places.work)?;
    let (reader, writer) =
        close_on_exec_pipe().context("create the emulator's standard-error pipe")?;
    let mut sandbox = crate::SandboxCommand::from(command);
    for (descriptor, slot) in images.raw_at_slots()? {
        sandbox.inherit(descriptor, slot);
    }
    for &lease in leases {
        sandbox.hold(lease);
    }
    sandbox
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(writer));
    let stderr = std::thread::Builder::new()
        .name("mutator-vm-emulator-stderr".to_owned())
        .spawn(move || keep_emulator_stderr(File::from(reader), log))
        .context("start the emulator's standard-error writer")?;
    let spawned = sandbox.spawn_supervised();
    // This process's copy of the pipe's write end goes with the sandbox, also
    // when the spawn failed, so the writer meets end of file once the
    // sandbox's copies are closed too.
    drop(sandbox);
    match spawned {
        Ok(process) => Ok(LabEmulator { process, stderr }),
        Err(error) => {
            let _ = stderr.join();
            Err(error).context("start the interactive guest")
        }
    }
}

/// The work folder's standard-error file, opened once: created private, never
/// through a link, and refused unless it is a regular file of this account's.
fn open_emulator_stderr_log(work: &Path) -> Result<File> {
    let path = work.join(EMULATOR_STDERR_LOG);
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "{} is not an owned regular file",
        path.display()
    );
    Ok(file)
}

fn close_on_exec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [-1; 2];
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created and are owned only here.
    Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
}

/// Keep draining pipe even on log write failure so the emulator never blocks on stderr.
fn keep_emulator_stderr(mut pipe: File, mut log: File) -> File {
    let mut buffer = [0; 8192];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let _ = crate::append_bounded(&mut log, &buffer[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    log
}

/// Diagnose premature emulator exit (`status`): join the stderr thread first so all sandbox output
/// is flushed, then read via its fd because the sandbox writes the work folder.
/// The last line usually holds QEMU's refusal of a hidden file or Bubblewrap's sandbox-setup error.
pub(super) fn emulator_ended(guest: &mut Guest, status: ExitStatus) -> anyhow::Error {
    let written = guest
        .emulator_stderr
        .take()
        .and_then(|writer| writer.join().ok())
        .and_then(|file| newest_stderr(file).ok())
        .unwrap_or_default();
    let message = if seeddesk_tool_sandbox::changed(status) {
        VM_IMAGE_CHANGED.to_owned()
    } else {
        match written
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
        {
            Some(line) => format!(
                "the guest ended before it could be reached: {status}: {}",
                bounded(line, 512)
            ),
            None => format!("the guest ended before it could be reached: {status}"),
        }
    };
    if written.trim().is_empty() {
        anyhow::Error::msg(message)
    } else {
        anyhow::Error::new(EmulatorStderr(written)).context(message)
    }
}

fn newest_stderr(mut file: File) -> io::Result<String> {
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(
        length.saturating_sub(EMULATOR_STDERR_REPORTED_BYTES),
    ))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod integration_tests;

/// Retain only declared machine settings, never slot-specific paths or credentials.
fn experiment_machine_arguments(arguments: &[String]) -> Vec<String> {
    let mut selected = Vec::new();
    for pair in arguments.windows(2) {
        if matches!(
            pair[0].as_str(),
            "-machine" | "-cpu" | "-smp" | "-m" | "-accel" | "-vga"
        ) {
            selected.extend_from_slice(pair);
        }
    }
    selected
}

/// The lab's emulator as the worker starts it, around stand-in programs.
/// Every check follows the sandbox's end on its pidfd and, for what it wrote,
/// the standard-error writer's end of file.
#[cfg(test)]
mod emulator_tests;
