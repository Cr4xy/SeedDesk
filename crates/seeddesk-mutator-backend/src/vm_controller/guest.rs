//! Running guest state and core SSH, QMP, and input-cleanup primitives.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

use super::display::decode_ppm;
use super::display::latest_wayland_socket;
use super::display::pointer_is_held;
use super::display::validate_screen_output;
use super::display::OutputPointerSpaceReport;
use super::display::PointerLocation;
use super::display::PointerTopology;
use super::display::ScreenCapture;
use super::display::POINTER_DEVICE_DISPLAY;
use super::display::POINTER_DEVICE_HEAD;
use super::display::WAYLAND_PROBE_PATH;
use super::input::InputStateObserver;
use super::operations::apps::LaunchRoute;
use super::operations::media::ScreenRecording;
use super::process::bounded;
use super::process::emulator_identity_has_ended;
use super::process::qmp_exchange;
use super::process::run_with_input_timeout;
use super::process::run_with_timeout_capture;
use super::process::run_with_timeout_capture_or_stop;
use super::process::run_with_timeout_or_stop;
use super::process::shell_quote;
use super::process::CapturedCommandOutput;
use super::request::VmRequestStop;
use super::worker::distinct_colours;
use crate::vm_bridge::{VmPointerButton, VmProfile};
use crate::vm_lease::VmAuthority;

pub(super) const GUEST_COMMAND_TIMEOUT: Duration = Duration::from_secs(90);
pub(super) const MAX_GUEST_READ_BYTES: u64 = 4 * 1024 * 1024;

pub(super) struct Guest {
    pub(super) authority: VmAuthority,
    /// The emulator's sandbox, whose end ends QEMU.
    pub(super) process: Child,
    /// The sandbox process PID (which ends with QEMU), paired with `qemu_start_ticks` to avoid
    /// PID-reuse misidentification; QMP failures check this before blaming the socket.
    pub(super) qemu_pid: u32,
    pub(super) qemu_start_ticks: u64,
    pub(super) qmp: PathBuf,
    /// The thread keeping what the emulator and its sandbox write on standard
    /// error in the work folder; it answers that file once the sandbox has
    /// ended. Never joined at shutdown: it ends by itself with QEMU.
    pub(super) emulator_stderr: Option<std::thread::JoinHandle<std::fs::File>>,
    /// Serializes individual QMP exchanges between screen recording and the guest-operation worker
    /// at QEMU's single command boundary without blocking interactions across the whole recording
    /// interval.
    pub(super) qmp_lock: std::sync::Arc<std::sync::Mutex<()>>,
    pub(super) ssh_key: PathBuf,
    /// The run's known-hosts file: the guests' one pinned host key, under
    /// `host_key_alias` (`guest_known_hosts`).
    pub(super) known_hosts: PathBuf,
    pub(super) host_key_alias: String,
    pub(super) guest_user: String,
    pub(super) port: u16,
    pub(super) work: PathBuf,
    pub(super) viewport: (u32, u32),
    pub(super) pointer_topology: PointerTopology,
    pub(super) pointer: Option<PointerLocation>,
    /// Record before QMP press because a failed reply may still press; held_wheels tracks wheel
    /// pseudo-buttons separately since evdev has no release state for them.
    pub(super) held_keys: BTreeSet<String>,
    pub(super) held_buttons: BTreeSet<VmPointerButton>,
    pub(super) held_wheels: BTreeSet<String>,
    /// The persistent, content-free evdev channel which acknowledges input.
    pub(super) input_state_observer: Option<InputStateObserver>,
    /// Every identity this guest's own exact bundle can launch, and how.
    pub(super) applications: BTreeMap<String, LaunchRoute>,
    pub(super) performance_directory: String,
    pub(super) launch_command: String,
    pub(super) source_root: String,
    pub(super) revision_oid: String,
    pub(super) accepted: bool,
    pub(super) profile: VmProfile,
    pub(super) touchscreen_available: bool,
    pub(super) touchpad_available: bool,
    /// Whether this guest provisioned the relative pointing device. Without
    /// one nothing can state a movement to the desktop, only a place.
    pub(super) relative_pointer_available: bool,
    /// Whether a guest program holds the pointer, re-read for free from the same journal fetch as
    /// the output layout because pointer grabs can change anytime and a stale value sends moves to
    /// the wrong device.
    pub(super) pointer_held: bool,
    pub(super) audio_output_available: bool,
    pub(super) desktop_ready: bool,
    pub(super) desktop_failure: Option<String>,
    pub(super) screen_recording: Option<ScreenRecording>,
    pub(super) interaction_capture: Option<super::operations::experiment::InteractionCapture>,
    pub(super) lease_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) interaction_count: u64,
    pub(super) interaction_call: Option<String>,
    pub(super) experiment_machine: Value,
}

pub(super) fn lab_ssh_options(alias: &str, known_hosts: &Path) -> Vec<String> {
    [
        "-F",
        "none",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "IdentityAgent=none",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ControlPath=none",
        "-o",
        "StrictHostKeyChecking=yes",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain([
        "-o".to_owned(),
        format!("HostKeyAlias={alias}"),
        "-o".to_owned(),
        format!("UserKnownHostsFile={}", known_hosts.display()),
        "-o".to_owned(),
        "GlobalKnownHostsFile=/dev/null".to_owned(),
    ])
    .collect()
}

pub(super) fn guest_known_hosts(alias: &str, public_key: &str) -> Result<String> {
    let fields: Vec<&str> = public_key.split_whitespace().collect();
    ensure!(
        !alias.is_empty()
            && alias
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "the guests' host key alias is not a plain name"
    );
    ensure!(
        fields.len() >= 2
            && fields[0] == "ssh-ed25519"
            && fields[1]
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=')),
        "the guests' host key is not one Ed25519 public key"
    );
    Ok(format!("{alias} {} {}\n", fields[0], fields[1]))
}

impl Guest {
    pub(super) fn output_count(&self) -> u32 {
        match self.profile {
            VmProfile::Vkms => 0,
            VmProfile::Normal => 1,
            VmProfile::Full | VmProfile::Fault | VmProfile::Nested => 2,
        }
    }

    /// Build an SSH command using only the harness key and pinned guest host key, with no user
    /// config, agent, forwarding, or shared connections, so a guest's root cannot reach anything of
    /// the person's.
    pub(super) fn ssh_invocation(&self, command: &str) -> Command {
        let mut invocation = Command::new("ssh");
        invocation
            .arg("-q")
            .arg("-i")
            .arg(&self.ssh_key)
            .arg("-p")
            .arg(self.port.to_string())
            .args(lab_ssh_options(&self.host_key_alias, &self.known_hosts))
            .args(["-o", "ConnectTimeout=5"])
            .arg(format!("{}@127.0.0.1", self.guest_user))
            .arg(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        invocation
    }

    pub(super) fn ssh(&self, command: &str, timeout: Duration) -> Result<std::process::Output> {
        self.ssh_with_input(command, &[], timeout)
    }

    pub(super) fn ssh_with_input(
        &self,
        command: &str,
        input: &[u8],
        timeout: Duration,
    ) -> Result<std::process::Output> {
        let invocation = self.ssh_invocation(command);
        run_with_input_timeout(
            invocation,
            input,
            timeout,
            "reach the interactive guest over SSH",
        )
    }

    pub(super) fn ssh_diagnostic(
        &self,
        command: &str,
        timeout: Duration,
    ) -> Result<CapturedCommandOutput> {
        let invocation = self.ssh_invocation(command);
        run_with_timeout_capture(
            invocation,
            timeout,
            "reach the interactive guest over SSH",
            MAX_GUEST_READ_BYTES,
            64 * 1024,
        )
    }

    pub(super) fn ssh_while_authorized(
        &self,
        command: &str,
        timeout: Duration,
        stop: &VmRequestStop<'_>,
    ) -> Result<std::process::Output> {
        let invocation = self.ssh_invocation(command);
        run_with_timeout_or_stop(
            invocation,
            timeout,
            "reach the interactive guest over SSH",
            Some(*stop),
        )
    }

    pub(super) fn ssh_capture_while_authorized(
        &self,
        command: &str,
        timeout: Duration,
        stop: &VmRequestStop<'_>,
    ) -> Result<CapturedCommandOutput> {
        run_with_timeout_capture_or_stop(
            self.ssh_invocation(command),
            timeout,
            "reach the interactive guest over SSH",
            Some(*stop),
        )
    }

    pub(super) fn checked_ssh(
        &self,
        command: &str,
        timeout: Duration,
        what: &str,
    ) -> Result<String> {
        let output = self.ssh(command, timeout)?;
        if !output.status.success() {
            bail!(
                "{what} failed in the guest with status {}: {}",
                output.status,
                bounded(&String::from_utf8_lossy(&output.stderr), 512)
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Whether this guest's emulator has ended: checks zombie/reap state because an unreaped
    /// aborted emulator still appears in `/proc`, and checks start ticks against PID reuse.
    pub(super) fn emulator_has_ended(&self) -> bool {
        emulator_identity_has_ended(self.qemu_pid, self.qemu_start_ticks)
    }

    /// Perform a QMP exchange, checking whether the emulator ended before reporting any error so a
    /// dead QEMU's torn-down socket isn't misattributed as a socket/client bug.
    pub(super) fn qmp(&self, execute: &str, arguments: Value) -> Result<Value> {
        let _exchange = self
            .qmp_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let start = self
            .interaction_capture
            .as_ref()
            .and_then(super::operations::experiment::InteractionCapture::offset);
        let result = qmp_exchange(&self.qmp, execute, arguments).map_err(|error| {
            if self.emulator_has_ended() {
                anyhow::anyhow!(
                    "the guest's own emulator ended before answering {execute}; \
                     everything it wrote is retained"
                )
            } else {
                error
            }
        });
        if execute == "input-send-event" {
            if let (Some(capture), Some(start)) = (&self.interaction_capture, start) {
                capture.receipt("input-send-event", self.interaction_call.as_deref(), start,
                    &crate::vm_bridge::VmPortalReply::new(
                        if result.is_ok() { crate::vm_bridge::VmPortalOutcome::Ok } else { crate::vm_bridge::VmPortalOutcome::Failed },
                        "Input transport receipt.", json!({"scope":"QEMU input transport acknowledgement; guest delivery is reported by the containing action"})));
            }
        }
        result
    }

    /// Omit device deliberately: QEMU 8.2 aborts when resolving device across text consoles.
    pub(super) fn send_input(&self, events: Value) -> Result<()> {
        self.qmp("input-send-event", json!({ "events": events }))?;
        Ok(())
    }

    pub(super) fn send_pointer_axes(&self, x: u64, y: u64) -> Result<()> {
        self.send_input(json!([
            {"type": "abs", "data": {"axis": "x", "value": x}},
            {"type": "abs", "data": {"axis": "y", "value": y}},
        ]))
    }

    /// Name the display (not device) so rel events reach the bound relative pointer instead of an
    /// arbitrary handler; send both axes together.
    pub(super) fn send_pointer_motion(&self, dx: i32, dy: i32) -> Result<()> {
        let mut events = Vec::with_capacity(2);
        if dx != 0 {
            events.push(json!({"type": "rel", "data": {"axis": "x", "value": dx}}));
        }
        if dy != 0 {
            events.push(json!({"type": "rel", "data": {"axis": "y", "value": dy}}));
        }
        if events.is_empty() {
            return Ok(());
        }
        self.qmp(
            "input-send-event",
            json!({
                "device": POINTER_DEVICE_DISPLAY,
                "head": POINTER_DEVICE_HEAD,
                "events": events,
            }),
        )?;
        Ok(())
    }

    pub(super) fn place_pointer(&mut self, location: PointerLocation) -> Result<()> {
        let (x, y) = self.pointer_topology.axes(location)?;
        self.send_pointer_axes(x, y)?;
        self.pointer = Some(location);
        Ok(())
    }

    pub(super) fn read_pointer_topology(&self) -> Result<(PointerTopology, bool)> {
        let command = format!("sudo python3 -c {}", shell_quote(POINTER_JOURNAL_QUERY));
        let capture = self.ssh_diagnostic(&command, GUEST_COMMAND_TIMEOUT)?;
        let (socket, held) = parse_pointer_journal(checked_pointer_capture(&capture)?)
            .context("the desktop's pointer observation is unavailable")?;
        let runtime = socket
            .parent()
            .context("the Wayland socket has no directory")?;
        let display = socket
            .file_name()
            .and_then(|name| name.to_str())
            .context("the Wayland socket name is not UTF-8")?;
        let command = format!(
            "env XDG_RUNTIME_DIR={} WAYLAND_DISPLAY={} {} --output-layout",
            shell_quote(&runtime.to_string_lossy()),
            shell_quote(display),
            WAYLAND_PROBE_PATH,
        );
        let answer = self.checked_ssh(
            &command,
            GUEST_COMMAND_TIMEOUT,
            "read the desktop's public output geometry",
        )?;
        let report = serde_json::from_str::<OutputPointerSpaceReport>(answer.trim())
            .context("decode the desktop's public output geometry")?;
        Ok((PointerTopology::from_report(self.profile, report)?, held))
    }

    pub(super) fn refresh_pointer_topology(&mut self) -> Result<()> {
        let (topology, held) = self.read_pointer_topology()?;
        if self
            .pointer
            .is_some_and(|pointer| !topology.contains(pointer))
        {
            self.pointer = None;
        }
        self.pointer_topology = topology;
        self.pointer_held = held;
        Ok(())
    }

    pub(super) fn screen_is_drawn(&self) -> Result<bool> {
        let dump = self.work.join("readiness.ppm");
        let _ = fs::remove_file(&dump);
        self.qmp(
            "screendump",
            json!({"filename": dump, "device": "display0"}),
        )?;
        let bytes = fs::read(&dump)
            .with_context(|| format!("read the guest screen dump {}", dump.display()))?;
        let _ = fs::remove_file(&dump);
        let (_, _, rgba) = decode_ppm(&bytes)?;
        Ok(distinct_colours(&rgba, 8) >= 8)
    }

    /// One profile output, as a PNG, with the exact dimensions QEMU dumped.
    pub(super) fn screen(&self, output: u32) -> Result<(u32, u32, Vec<u8>)> {
        validate_screen_output(self.profile, output)?;
        let dump = self.work.join(format!("screen-{output}.ppm"));
        let _ = fs::remove_file(&dump);
        self.qmp(
            "screendump",
            json!({"filename": dump, "device": format!("display{output}")}),
        )?;
        let bytes = fs::read(&dump)
            .with_context(|| format!("read the guest screen dump {}", dump.display()))?;
        let (width, height, rgba) = decode_ppm(&bytes)?;
        let png = seeddesk_core::png::encode_rgba(width, height, &rgba)
            .context("encode the guest screen as a PNG")?;
        let _ = fs::remove_file(&dump);
        Ok((width, height, png))
    }

    pub(super) fn screen_capture(&self) -> ScreenCapture {
        ScreenCapture {
            qemu_pid: self.qemu_pid,
            qemu_start_ticks: self.qemu_start_ticks,
            qmp: self.qmp.clone(),
            qmp_lock: std::sync::Arc::clone(&self.qmp_lock),
            work: self.work.clone(),
            profile: self.profile,
        }
    }
}

// Stop at the newest matching record even if malformed so parsing fails instead of falling back to
// stale state.
const POINTER_JOURNAL_QUERY: &str = r#"
import json, re, signal, subprocess

def latest(events):
    pattern = re.compile(r'"event"\s*:\s*"(?:' + '|'.join(events) + r')"')
    with subprocess.Popen(['journalctl', '-b', '-t', 'seeddesk',
                           '--no-pager', '--reverse', '-o', 'cat'],
                          stdout=subprocess.PIPE, text=True) as journal:
        record = None
        stopped = False
        try:
            for line in journal.stdout:
                if pattern.search(line):
                    record = line.rstrip('\n')
                    if journal.poll() is None:
                        journal.terminate()
                        stopped = True
                    break
        finally:
            journal.stdout.close()
        status = journal.wait()
        if status != 0 and not (stopped and status in (-signal.SIGTERM, -signal.SIGPIPE)):
            raise RuntimeError('guest journal query failed: ' + str(status))
        return record

socket = latest(['wayland_socket_exposed'])
pointer = latest(['pointer_constraint_granted', 'pointer_constraint_released'])
print(json.dumps({'socket': socket, 'pointer': pointer}))
"#;

fn checked_pointer_capture(capture: &CapturedCommandOutput) -> Result<&str> {
    ensure!(
        capture.output.status.success(),
        "the desktop's pointer observation is unavailable: guest journal read failed"
    );
    ensure!(
        !capture.stdout_truncated && !capture.stderr_truncated,
        "the desktop's pointer observation is unavailable: guest journal read was incomplete"
    );
    std::str::from_utf8(&capture.output.stdout)
        .context("the desktop's pointer observation is unavailable: guest journal was not UTF-8")
}

fn pointer_record_fields(line: &str) -> Result<Value> {
    let start = line
        .find("{\"timestamp\":")
        .or_else(|| line.find("{\"fields\":"))
        .context("the latest pointer observation record is malformed")?;
    let record: Value = serde_json::from_str(&line[start..])
        .context("the latest pointer observation record is malformed")?;
    let fields = record
        .get("fields")
        .filter(|fields| fields.is_object())
        .context("the latest pointer observation record has no fields")?;
    Ok(fields.clone())
}

fn parse_pointer_journal(answer: &str) -> Result<(PathBuf, bool)> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Records {
        socket: Option<String>,
        pointer: Option<String>,
    }
    let records: Records =
        serde_json::from_str(answer).context("decode the guest's latest pointer observation")?;
    let socket = records
        .socket
        .context("the running desktop recorded no exposed Wayland socket")?;
    let fields = pointer_record_fields(&socket)?;
    ensure!(
        fields["event"] == "wayland_socket_exposed" && fields["path"].is_string(),
        "the latest Wayland socket record is malformed"
    );
    let socket = latest_wayland_socket(&socket)?;
    let held = match records.pointer {
        None => false,
        Some(pointer) => {
            let fields = pointer_record_fields(&pointer)?;
            ensure!(
                matches!(
                    fields["event"].as_str(),
                    Some("pointer_constraint_granted" | "pointer_constraint_released")
                ),
                "the latest pointer constraint record is malformed"
            );
            pointer_is_held(&pointer)
        }
    };
    Ok((socket, held))
}

#[cfg(test)]
mod ssh_tests {
    use super::*;

    #[test]
    fn a_lab_ssh_command_pins_the_guest_and_borrows_nothing_of_the_person() {
        let options = lab_ssh_options("seeddesk-vm-guest", Path::new("/run/known_hosts"));
        let joined = options.join(" ");
        assert!(joined.starts_with("-F none "), "{joined}");
        for option in [
            "IdentitiesOnly=yes",
            "IdentityAgent=none",
            "ForwardAgent=no",
            "ControlPath=none",
            "StrictHostKeyChecking=yes",
            "HostKeyAlias=seeddesk-vm-guest",
            "UserKnownHostsFile=/run/known_hosts",
        ] {
            assert!(
                options.windows(2).any(|pair| pair == ["-o", option]),
                "{option} is missing from {joined}"
            );
        }
        assert!(!joined.contains("StrictHostKeyChecking=no"), "{joined}");
    }

    #[test]
    fn the_known_hosts_line_names_only_the_pinned_key_under_its_alias() {
        assert_eq!(
            guest_known_hosts(
                "seeddesk-vm-guest",
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHost+/= seeddesk-vm-guest"
            )
            .unwrap(),
            "seeddesk-vm-guest ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHost+/=\n"
        );
        // Whatever follows the key itself never becomes another known host.
        assert_eq!(
            guest_known_hosts(
                "seeddesk-vm-guest",
                "ssh-ed25519 AAAA\nother ssh-ed25519 BBBB"
            )
            .unwrap(),
            "seeddesk-vm-guest ssh-ed25519 AAAA\n"
        );
        for (alias, key) in [
            ("seeddesk-vm-guest", "ssh-rsa AAAAB3"),
            ("seeddesk-vm-guest", "ssh-ed25519"),
            ("seeddesk vm guest", "ssh-ed25519 AAAA"),
            ("", "ssh-ed25519 AAAA"),
        ] {
            assert!(guest_known_hosts(alias, key).is_err(), "{alias:?} {key:?}");
        }
    }
}

#[cfg(test)]
mod pointer_journal_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn answer(pointer: Option<&str>) -> String {
        json!({"socket": r#"prefix {"fields":{"event":"wayland_socket_exposed","path":"/run/seeddesk/wayland-0"}}"#,
               "pointer": pointer}).to_string()
    }

    #[test]
    fn latest_pointer_records_keep_an_absent_grab_unheld() {
        assert_eq!(
            parse_pointer_journal(&answer(None)).unwrap(),
            (PathBuf::from("/run/seeddesk/wayland-0"), false)
        );
        for (event, held) in [
            ("pointer_constraint_granted", true),
            ("pointer_constraint_released", false),
        ] {
            let record = json!({"fields":{"event":event}}).to_string();
            assert_eq!(
                parse_pointer_journal(&answer(Some(&record))).unwrap().1,
                held
            );
        }
    }

    #[test]
    fn missing_or_malformed_latest_records_are_unavailable() {
        for answer in [
            r#"{"socket":null,"pointer":null}"#.to_owned(),
            answer(Some(r#"{"fields":{"event":"pointer_constraint_granted"}"#)),
            answer(Some(r#"{"fields":{"event":"another_event"}}"#)),
            answer(None).replace("/run/seeddesk/wayland-0", "/tmp/untrusted"),
            answer(None).replace("wayland_socket_exposed", "another_event"),
            answer(None).replace("/run/seeddesk/wayland-0", ""),
        ] {
            assert!(parse_pointer_journal(&answer).is_err(), "{answer}");
        }
    }

    #[test]
    fn failed_or_incomplete_capture_is_rejected_before_parsing() {
        for (status, stdout_truncated, stderr_truncated) in
            [(1, false, false), (0, true, false), (0, false, true)]
        {
            let capture = CapturedCommandOutput {
                output: std::process::Output {
                    status: std::process::ExitStatus::from_raw(status << 8),
                    stdout: answer(None).into_bytes(),
                    stderr: Vec::new(),
                },
                stdout_truncated,
                stderr_truncated,
            };
            assert!(checked_pointer_capture(&capture).is_err());
        }
    }
}

#[cfg(test)]
pub(super) mod test_support {
    use super::*;
    use crate::{vm_bridge::VmProfile, vm_lease::VmAuthority};

    use crate::vm_controller::display::PointerLocation;
    use crate::vm_controller::display::PointerSize;
    use crate::vm_controller::display::PointerTopology;
    use crate::vm_controller::run_record::process_start_ticks;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        process::Command,
    };

    /// A guest whose QMP endpoint is the socket at `qmp_path` and whose QEMU
    /// is a process that only has to stay alive. Everything a keyboard call
    /// touches is real; nothing else about the guest is started.
    pub(in crate::vm_controller) fn keyboard_guest(
        temporary: &std::path::Path,
        qmp_path: std::path::PathBuf,
        authority: VmAuthority,
    ) -> Guest {
        let process = Command::new("sleep").arg("infinity").spawn().unwrap();
        let qemu_pid = process.id();
        let pointer_topology = PointerTopology::profile_row(
            VmProfile::Normal,
            PointerSize {
                width: 1_280,
                height: 800,
            },
        )
        .unwrap();
        Guest {
            authority,
            process,
            qemu_pid,
            qemu_start_ticks: process_start_ticks(qemu_pid).unwrap(),
            qmp: qmp_path,
            emulator_stderr: None,
            qmp_lock: std::sync::Arc::new(std::sync::Mutex::new(())),
            ssh_key: temporary.join("ssh-key"),
            known_hosts: temporary.join("known-hosts"),
            host_key_alias: "seeddesk-vm-guest".to_owned(),
            guest_user: "seedtest".to_owned(),
            port: 1,
            work: temporary.join("work"),
            viewport: (1_280, 800),
            pointer_topology,
            pointer: Some(PointerLocation {
                output: 0,
                x: 640,
                y: 400,
            }),
            held_keys: std::collections::BTreeSet::new(),
            held_buttons: std::collections::BTreeSet::new(),
            held_wheels: std::collections::BTreeSet::new(),
            input_state_observer: Some(crate::vm_controller::input::InputStateObserver::immediate()),
            applications: std::collections::BTreeMap::new(),
            performance_directory: "/run/seeddesk-performance".to_owned(),
            launch_command: String::new(),
            source_root: String::new(),
            revision_oid: "test".to_owned(),
            accepted: false,
            profile: VmProfile::Normal,
            touchscreen_available: true,
            touchpad_available: true,
            relative_pointer_available: true,
            pointer_held: false,
            audio_output_available: true,
            desktop_ready: true,
            desktop_failure: None,
            screen_recording: None,
            interaction_capture: None,
            lease_stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            interaction_count: 0,
            interaction_call: None,
            experiment_machine: json!({"fixture":"test"}),
        }
    }

    /// Keep fake QMP socket paths longer than compact numeric X11 paths so an inherited SeedDesk
    /// X11 seccomp filter does not fail connect() with ENOSYS.
    pub(in crate::vm_controller) fn qmp_test_directory() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("seeddesk-mutator-qmp-test-")
            .tempdir()
            .unwrap()
    }

    pub(in crate::vm_controller) fn qmp_recorder(
        listener: UnixListener,
        exchanges: usize,
    ) -> (
        std::thread::JoinHandle<()>,
        crate::events::mpsc::Receiver<serde_json::Value>,
    ) {
        let (requests_sender, requests) = crate::events::mpsc::channel();
        let server = std::thread::spawn(move || {
            for _ in 0..exchanges {
                let (mut stream, _) = listener.accept().unwrap();
                writeln!(stream, "{}", json!({"QMP": {}})).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                writeln!(stream, "{}", json!({"return": {}})).unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                requests_sender
                    .send(serde_json::from_str::<serde_json::Value>(&line).unwrap())
                    .unwrap();
                writeln!(stream, "{}", json!({"return": {}})).unwrap();
            }
        });
        (server, requests)
    }

    /// A guest that answers QMP and asks the desktop nothing, so a pointer
    /// call is decided entirely from the state a test set on it.
    pub(in crate::vm_controller) fn pointer_guest(
        temporary: &std::path::Path,
        qmp_path: std::path::PathBuf,
        authority: VmAuthority,
        held: bool,
    ) -> Guest {
        let mut guest = keyboard_guest(temporary, qmp_path, authority);
        // The mapping and the holder are what a live guest re-reads from the
        // desktop before every move. Standing them up here instead is what
        // lets the movement itself be the only thing under test.
        guest.desktop_ready = false;
        guest.pointer_held = held;
        guest
    }
}
