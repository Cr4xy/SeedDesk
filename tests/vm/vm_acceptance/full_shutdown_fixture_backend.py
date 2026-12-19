"""
Runner-owned non-input backend for the full shutdown/lifecycle scenario (live Mutator tree, VT/DRM
faults, decoys).
Every wait derives from the caller's deadline via await_condition or journal/path helpers, never a
literal count or raw sleep.
"""
from __future__ import annotations

from .guest_facts import discover_guest_executable
from .guest_recipes import selected_guest_recipe

from . import account_locations as locations

from contextlib import contextmanager
import json
import re
import shlex
import sys
from pathlib import Path

from .application_operations import ApplicationObserver, ProcessIdentity
from .causal_wait import ConditionExpired, await_condition
from .causal_trace import FixedCallSites, progress_boundary, progress_sample
from .configuration import (
    CLAUDE_CHAT_MODEL,
    CODEX_CHAT_MODEL,
    HOST_COLLISION_LOG,
    HOST_COLLISION_WRAPPER,
    HOST_DESKTOP_ACTIVE_COMMAND,
    HOST_DESKTOP_STOP_MESSAGE,
    HOST_DESKTOP_TTY,
    HOST_DESKTOP_VT,
    HOST_SESSION_RECORD,
)
from .core import parse_cpu_list, require
from .desktop_app_launches import (
    verify_a_background_half_measures_before_anything_is_opened,
    verify_an_installed_desktop_action_runs,
    verify_a_repository_app_starts_from_the_start_menu,
)
from .desktop_helpers import (
    verify_arranged_desktop_survives_a_restart,
    verify_the_desktop_shows_and_opens_what_it_holds,
)
from .fixture_backend import (
    GuestFixtureBackend, capture_failure_notes, complete_probe_terminal, raise_cleanup_failures,
    retire_owners
)
from .full_shell_input_source import _terminate_fixture_session
from .full_shutdown_observations import (
    await_installed_retirement,
    current_broker_events,
    current_capture_message,
    log_attachment_source,
    vt_fault_recovered,
)
from .installed_invocation import (
    capture_installed_invocation,
    coherent_installed_snapshot,
    installed_snapshot,
)
from .journal import journal_snapshot, wait_for_guest_path
from .launch import launch_command
from .full_media_recording import InstalledRecordings
from .mutator_chat import verify_all_backends_reach_one_declared_tool_bridge
from .mutator_process import resume_recorded_conversations
from .operation import Deadline, operation_scope, suspend_operation
from .ui_outcomes import WindowRef
from .visual_constants import (
    CHAT_HOST_EPOCH_PATTERN,
    CHAT_HOST_NONCE_PATTERN,
    CHAT_HOST_SOCKET_TOKEN_PATTERN,
    TRUSTED_CONTROLLER_PATH,
)
from .wayland_presentation import verify_ordered_wayland_presentation
from .session_shutdown import verify_polite_start_shutdown
import atomic_file

CANONICAL_REPOSITORY = "/home/seedtest/SeedDesk"

MUTATOR_STORE = "/home/seedtest/SeedDesk/.git/seeddesk/mutator-chats"
_WAIT_SITES = FixedCallSites()

# The kernel protections of the controller's background group, as
# `src/resource_control.rs` declares them.
BACKGROUND_WORK_IO_WEIGHT = 10
BACKGROUND_WORK_OOM_SCORE_ADJUST = 1000
BACKGROUND_WORK_DESKTOP_HEADROOM_BYTES = 16 << 30
BACKGROUND_WORK_ENROLLED_LEAF = "work"


def background_work_memory_high(total: int) -> int:

    mebibyte = 1 << 20
    return (total - min(BACKGROUND_WORK_DESKTOP_HEADROOM_BYTES, total // 2)) // mebibyte * mebibyte


class GuestFullShutdownFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge, observations):
        self._init_backend(guest, bridge, observations)
        # Captured live tree, retained across the account Restart steps.
        self._background_processes = ()
        self._background_births = ()
        self._retiring_mutator_forest = None
        self._terminal = None
        self._terminal_births = ()
        self._conversation_evidence = None
        self._original_invocation = self._replacement_invocation = None
        self._retiring_births = ()
        self._replacement_bound = False
        self._restart_dispatched = False
        self._owned_probes = []
        self._polite_recordings = None
        self._polite_recordings_restored = False
        # Injected-fault journal baselines, retained across the switch step.
        self._permission_fault = self._noop_switch = None

    def require_active(self):
        self._token.check()
        if self._retired:
            raise RuntimeError("the full shutdown fixture is already retired")


    def _settle(self, observe, accepts, *, boundary, deadline):
        deadline.check(boundary)
        try:
            return await_condition(observe, accepts, boundary=boundary,
                                   seconds=deadline.remaining, interval=0.25,
                                   condition_id=_WAIT_SITES.identity(sys._getframe(1), "wait"))
        except ConditionExpired as expired:
            return expired.last

    def _active_vt(self):
        return self._guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip()

    def _seeddesk_journal(self):
        return self._guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout

    def _await_host_active(self, deadline, message):
        def active():
            code = self._guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode
            progress_sample("shutdown.host_active", lambda: {"returncode": code})
            return code
        self._settle(active,
                     lambda code: code == 0, boundary=message, deadline=deadline)
        require(
            self._guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode == 0,
            message,
            "inspect the service exit VT restoration",
            "journalctl -t seeddesk -o cat",
        )

    def await_host_session(self, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            self._settle(self._active_vt, lambda active: active == HOST_DESKTOP_TTY,
                         boundary="the selected graphical session returning to the host VT",
                         deadline=deadline)
            require(
                self._active_vt() == HOST_DESKTOP_TTY,
                "the VT switch did not return to the selected graphical session",
                "inspect VT-switch event",
                "journalctl -t seeddesk",
            )


    def _start_background_resource_control_probes(self, deadline):
        """Prove many callers share one idle-class, partitioned CPU group,
        which the kernel also keeps behind the desktop on disk and in memory,
        and which the desktop user may divide one job at a time."""

        service = "seeddesk-background-work.service"
        expected_group = f"/{service}"
        enrolled_group = f"{expected_group}/{BACKGROUND_WORK_ENROLLED_LEAF}"
        control_group = self._guest.ssh(
            f"systemctl show {service} --property=ControlGroup --value"
        ).stdout.strip()
        idle = self._guest.ssh(f"cat /sys/fs/cgroup{control_group}/cpu.idle").stdout.strip()
        maximum = self._guest.ssh(f"cat /sys/fs/cgroup{control_group}/cpu.max").stdout.strip()
        background_document = self._guest.ssh(
            f"cat /sys/fs/cgroup{control_group}/cpuset.cpus.effective"
        ).stdout.strip()
        schedulable_document = self._guest.ssh(
            "cat /sys/fs/cgroup/cpuset.cpus.effective"
        ).stdout.strip()
        background_cpus = parse_cpu_list(background_document)
        schedulable_cpus = parse_cpu_list(schedulable_document)
        foreground_cpus = schedulable_cpus - background_cpus
        physical_cores = {
            frozenset(
                parse_cpu_list(
                    self._guest.ssh(
                        f"cat /sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
                    ).stdout
                )
                & schedulable_cpus
            )
            for cpu in schedulable_cpus
        }
        require(
            control_group == expected_group
            and idle == "1"
            and maximum.partition(" ")[0] == "max"
            and bool(background_cpus)
            and background_cpus <= schedulable_cpus
            and (len(physical_cores) == 1 or bool(foreground_cpus))
            and all(
                core <= background_cpus or core <= foreground_cpus
                for core in physical_cores
            ),
            "background work is not in one uncapped top-level idle-class CPU partition",
            "keep the broker-owned service in -.slice with CPUWeight=idle, whole-core AllowedCPUs, and no CPUQuota",
            f"systemctl show {service}; cat /sys/fs/cgroup{expected_group}/cpu.{{idle,max}} "
            f"/sys/fs/cgroup{expected_group}/cpuset.cpus.effective",
        )
        self._verify_background_work_yields_disk_and_memory(service, expected_group, enrolled_group)

        processes: list[int] = []
        for index in range(2):
            command = (
                (f"nohup env SEEDDESK_BACKGROUND_WORK_SOCKET={locations.resolve('BACKGROUND_WORK_SOCKET_PATH')} "
                f"{locations.resolve('CONTROLLER_PATH')} run-background -- /usr/bin/sleep infinity "
                f"</dev/null >/tmp/seeddesk-background-probe-{index}.log 2>&1 & echo $!")  # atomic-write: exempt the probe's captured output, a live log nothing reads
            )
            processes.append(int(self._guest.ssh(command).stdout.strip()))

        def read_memberships():
            return [
                self._guest.ssh(f"cat /proc/{pid}/cgroup", check=False).stdout.strip()
                for pid in processes
            ]

        memberships = self._settle(
            read_memberships,
            lambda current: all(f"0::{enrolled_group}" in membership.splitlines() for membership in current),
            boundary="independent background processes entering the same aggregate CPU group",
            deadline=deadline,
        )
        require(
            len(set(memberships)) == 1
            and all(f"0::{enrolled_group}" in membership.splitlines() for membership in memberships),
            "independent background processes did not enter the same aggregate CPU group",
            "enroll the controller's kernel-authenticated peer into the group's work child before it execs the requested process",
            "; ".join(f"cat /proc/{pid}/cgroup" for pid in processes),
        )
        adjustments = [
            self._guest.ssh(f"cat /proc/{pid}/oom_score_adj", check=False).stdout.strip()
            for pid in processes
        ]
        require(
            all(adjustment == str(BACKGROUND_WORK_OOM_SCORE_ADJUST) for adjustment in adjustments),
            f"enrolled background processes are not the OOM killer's first choice: {adjustments}",
            f"have the broker set oom_score_adj {BACKGROUND_WORK_OOM_SCORE_ADJUST} on every process it enrolls",
            "; ".join(f"cat /proc/{pid}/oom_score_adj" for pid in processes),
        )
        self._verify_a_job_gets_a_group_of_its_own(expected_group, deadline)

        if foreground_cpus:
            reserved_cpu = min(foreground_cpus)
            allowed_cpu = min(background_cpus)
            included = self._guest.ssh(
                (f"env SEEDDESK_BACKGROUND_WORK_SOCKET={locations.resolve('BACKGROUND_WORK_SOCKET_PATH')} "
                f"{locations.resolve('CONTROLLER_PATH')} run-background -- "
                f"/usr/bin/taskset -c {allowed_cpu} /usr/bin/true"),
                check=False,
            )
            excluded = self._guest.ssh(
                (f"env SEEDDESK_BACKGROUND_WORK_SOCKET={locations.resolve('BACKGROUND_WORK_SOCKET_PATH')} "
                f"{locations.resolve('CONTROLLER_PATH')} run-background -- "
                f"/usr/bin/taskset -c {reserved_cpu} /usr/bin/true"),
                check=False,
            )
            require(
                included.returncode == 0 and excluded.returncode != 0,
                "the background group did not admit only CPUs assigned to its partition",
                "enforce the topology-derived partition through the service's cpuset controller",
                f"taskset -pc {allowed_cpu} {processes[0]}; "
                f"taskset -pc {reserved_cpu} {processes[0]}; "
                f"cat /sys/fs/cgroup{expected_group}/cpuset.cpus.effective",
            )
        return processes[0], processes[1]

    def _verify_background_work_yields_disk_and_memory(self, service, expected_group, enrolled_group):
        """
        Verify low I/O weight, desktop memory headroom, OOM-first resident holder, and desktop-user
        delegation
        with child memory accounting while the parent group holds no process of its own.
        """

        directory = f"/sys/fs/cgroup{expected_group}"
        io_weight = self._guest.ssh(f"cat {directory}/io.weight", check=False).stdout
        default_weight = next(
            (line.split()[1:] for line in io_weight.splitlines() if line.startswith("default ")),
            None,
        )
        memory_high = self._guest.ssh(f"cat {directory}/memory.high", check=False).stdout.strip()
        meminfo = self._guest.ssh("grep '^MemTotal:' /proc/meminfo").stdout.split()
        total = int(meminfo[1]) * 1024 if len(meminfo) == 3 and meminfo[2] == "kB" else 0
        require(
            default_weight == [str(BACKGROUND_WORK_IO_WEIGHT)]
            and total > 0
            and memory_high == str(background_work_memory_high(total)),
            f"background work does not yield the disk and the desktop's memory headroom: "
            f"io.weight {io_weight.strip()!r}, memory.high {memory_high!r} on {total} bytes",
            f"keep IOWeight={BACKGROUND_WORK_IO_WEIGHT} and a MemoryHigh of the machine's memory less the "
            "desktop's headroom in the controller's background unit",
            f"cat {directory}/io.weight {directory}/memory.high; grep MemTotal /proc/meminfo",
        )

        user = self._guest.ssh("id -u").stdout.strip()
        owner = self._guest.ssh(f"stat -c %u {directory}", check=False).stdout.strip()
        subtree = self._guest.ssh(f"cat {directory}/cgroup.subtree_control", check=False).stdout.split()
        direct = self._guest.ssh(f"cat {directory}/cgroup.procs", check=False).stdout.split()
        holder = self._guest.ssh(f"systemctl show {service} --property=MainPID --value").stdout.strip()
        holder_membership = self._guest.ssh(f"cat /proc/{holder}/cgroup", check=False).stdout.strip()
        holder_adjustment = self._guest.ssh(f"cat /proc/{holder}/oom_score_adj", check=False).stdout.strip()
        require(
            owner == user
            and "memory" in subtree
            and not direct
            and f"0::{enrolled_group}" in holder_membership.splitlines()
            and holder_adjustment == str(BACKGROUND_WORK_OOM_SCORE_ADJUST),
            f"the background group is not delegated one job at a time: owner {owner} for user {user}, "
            f"children's controllers {subtree}, processes of its own {direct}, holder {holder_membership!r} "
            f"at OOM score adjustment {holder_adjustment!r}",
            "keep Delegate=memory cpu io, DelegateSubgroup=work and OOMScoreAdjust in the background unit, and "
            "have the broker enable memory, cpu and, where offered, io for the group's children and hand the "
            "group to the desktop user",
            f"stat {directory}; cat {directory}/cgroup.subtree_control {directory}/cgroup.procs; "
            f"cat /proc/{holder}/cgroup /proc/{holder}/oom_score_adj",
        )

    def _verify_a_job_gets_a_group_of_its_own(self, expected_group, deadline):
        """
        Mirror the Test Worker Pool's per-job cgroup lifecycle as the desktop user: create child,
        enroll first process, self-migrate, read child memory, and remove child on exit.
        """

        directory = f"/sys/fs/cgroup{expected_group}/job-vm-probe"
        created = self._guest.ssh(f"mkdir {directory}", check=False)
        require(
            created.returncode == 0,
            "the desktop user cannot give a job a cgroup of its own in the background group",
            "have the broker hand the background group's directory and process roll to the desktop user",
            f"stat /sys/fs/cgroup{expected_group}; mkdir {directory}",
        )
        entry = 'echo 0 >"$1/cgroup.procs" && exec /usr/bin/sleep infinity'  # atomic-write: exempt a cgroup kernel interface file
        job = None
        try:
            job = int(self._guest.ssh(
                (f"nohup env SEEDDESK_BACKGROUND_WORK_SOCKET={locations.resolve('BACKGROUND_WORK_SOCKET_PATH')} "
                f"{locations.resolve('CONTROLLER_PATH')} run-background -- /bin/sh -c {shlex.quote(entry)} "
                f"enter-job-cgroup {directory} </dev/null >/tmp/seeddesk-background-job-probe.log 2>&1 & echo $!")  # atomic-write: exempt the probe's captured output, a live log read only for diagnostics
            ).stdout.strip())
            membership = self._settle(
                lambda: self._guest.ssh(f"cat /proc/{job}/cgroup", check=False).stdout.strip(),
                lambda current: f"0::{expected_group}/job-vm-probe" in current.splitlines(),
                boundary="an enrolled job moving itself into its own cgroup",
                deadline=deadline,
            )
            statistics = self._guest.ssh(f"cat {directory}/memory.stat", check=False).stdout
            require(
                f"0::{expected_group}/job-vm-probe" in membership.splitlines()
                and any(line.startswith("anon ") for line in statistics.splitlines()),
                f"an enrolled job could not move into its own cgroup and be measured there: {membership!r}",
                "keep memory enabled for the background group's children and its process roll the desktop user's",
                f"cat /proc/{job}/cgroup {directory}/memory.stat /tmp/seeddesk-background-job-probe.log",
            )
            self._guest.ssh(f"kill {job}", check=False)
            job = None
            events = self._settle(
                lambda: self._guest.ssh(f"cat {directory}/cgroup.events", check=False).stdout,
                lambda current: "populated 0" in current.splitlines(),
                boundary="an ended job leaving its cgroup",
                deadline=deadline,
            )
            removed = self._guest.ssh(f"rmdir {directory}", check=False)
            require(
                "populated 0" in events.splitlines() and removed.returncode == 0,
                "the desktop user could not remove an ended job's cgroup",
                "keep the background group's directory the desktop user's",
                f"cat {directory}/cgroup.events; rmdir {directory}",
            )
        finally:
            if job is not None:
                self._guest.ssh(f"kill {job}", check=False)

    def _restart_through_installed_helper(self, *, deadline):
        previous = capture_installed_invocation(self._guest, deadline=deadline)
        if previous != self._original_invocation:
            raise RuntimeError("account restart no longer names the retained session")
        build = self._guest.ssh("/opt/seeddesk/seeddeskctl --seeddesk-build-id").stdout.strip()
        self._guest.ssh(
            locations.expand("@CONTROLLER_PATH@ restart-account-broker --expected-build-id ")
            + shlex.quote(build))

    def bind_terminal(self, terminal, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            if self._terminal is not None or type(terminal) is not WindowRef:
                raise RuntimeError("shutdown needs the original terminal exactly once")
            terminal.instance.check(self._guest)
            if terminal.instance.application != "seedterm":
                raise RuntimeError("shutdown received another application's continuity")
            record = self._bridge.terminal_custody_record(terminal)
            if record.terminal != terminal:
                raise RuntimeError("shutdown received different terminal custody")
            roots = (terminal.instance.process, terminal.instance.client_process,
                     ProcessIdentity(record.receipt.shell.pid, record.receipt.shell.start_ticks))
            if any(process is None for process in roots):
                raise RuntimeError("the original terminal lacks its launch, client or shell birth")
            for process in roots:
                process.require_current(self._guest)
            self._terminal = terminal
            self._terminal_births = tuple(dict.fromkeys(roots))

    def capture_live_tree(self, claude_identity, codex_identity, stream_log, *,
                          conversation_evidence, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            # Source-side evidence was retained while each first turn's original
            # provider was alive. A fresh process discovery here cannot replace
            # those births or manufacture the sessions this restart must resume.
            from .mutator_conversations_fixture_backend import validate_conversation_evidence
            from .mutator_process import capture_mutator_session, capture_process_forest
            if self._terminal is None or self._conversation_evidence is not None:
                raise RuntimeError("capture requires one bound original terminal and unused chat evidence")
            self._terminal.instance.check(self._guest)
            validate_conversation_evidence(self._guest, conversation_evidence, stream_log,
                                           deadline=deadline)
            expected = {("codex", CODEX_CHAT_MODEL, codex_identity),
                        ("claude", CLAUDE_CHAT_MODEL, claude_identity)}
            if {(chat.backend, chat.model, chat.identity) for chat in conversation_evidence.chats} != expected:
                raise RuntimeError("shutdown did not receive both original conversations")
            invocation = capture_installed_invocation(self._guest, deadline=deadline)
            forest = capture_mutator_session(self._guest, deadline=deadline)
            if (forest.session != conversation_evidence.session
                    or forest.session != self._terminal.instance.session
                    or forest.session != invocation.run
                    or conversation_evidence.unit_invocation != invocation.invocation):
                raise RuntimeError("the retained terminal, conversations and service name different sessions")
            for chat in conversation_evidence.chats:
                if (chat.tree.session != forest.session or chat.tree.guardian not in forest.processes
                        or not {chat.tree.guardian, chat.tree.host, chat.tree.provider}.issubset(forest.processes)):
                    raise RuntimeError("an original conversation escaped the retained canonical forest")
                with chat.tree.provider.checked(self._guest):
                    membership = self._guest.ssh(f"cat /proc/{chat.tree.provider.pid}/cgroup").stdout
                paths = [line.partition("0::")[2] for line in membership.splitlines() if line.startswith("0::")]
                if len(paths) != 1 or not paths[0].startswith(invocation.background_group + "/"):
                    raise RuntimeError("an original provider escaped the installed background partition")
            self._require_current_frontends(forest, deadline=deadline)
            terminal_forest, _ = capture_process_forest(self._guest, self._terminal_births, deadline=deadline)
            self._background_processes = self._start_background_resource_control_probes(deadline)
            self._background_births = self._read_background_probe_births()
            validate_conversation_evidence(self._guest, conversation_evidence, self._seeddesk_journal(),
                                           deadline=deadline)
            if capture_installed_invocation(self._guest, deadline=deadline) != invocation:
                raise RuntimeError("the installed session changed during shutdown capture")
            self._original_invocation = invocation
            self._retiring_mutator_forest = forest
            self._conversation_evidence = conversation_evidence
            self._retiring_births = tuple(dict.fromkeys(
                (*forest.processes, *terminal_forest,
                 ProcessIdentity(invocation.pid, invocation.birth))))

    def _require_current_frontends(self, forest, *, deadline):
        observer = ApplicationObserver(self._guest)
        snapshot = observer.read(deadline)
        roots = {launch["serial"]: observer.process(launch) for launch in snapshot["launches"]
                 if launch["application_id"] == "mutator"}
        if snapshot["session_id"] != forest.session or set(roots.values()) != set(forest.roots):
            raise RuntimeError("the canonical Mutator roots changed before shutdown")
        for root in forest.roots:
            clients = [observer.process(window, field="client_process") for window in snapshot["windows"]
                       if window.get("mapped") is True and roots.get(window.get("launch_serial")) == root]
            if len(clients) != 1 or clients[0] is None or clients[0] not in forest.processes:
                raise RuntimeError("an original guardian has no exact live canonical frontend")
            clients[0].require_current(self._guest)

    def _read_background_probe_births(self):
        # These existing resource probes belong to the installed background
        # service. Retain their live births before replacement so a recycled PID
        # cannot make the old-process retirement check fail or pass by accident.
        script = f"""
import json, pathlib
result = []
for pid in {list(self._background_processes)!r}:
    fields = pathlib.Path('/proc/%s/stat' % pid).read_text().rsplit(')', 1)[1].split()
    if fields[0] in ('Z', 'X', 'x'):
        raise RuntimeError('a background resource probe ended before capture')
    result.append([pid, int(fields[19])])
print(json.dumps(result))
"""
        rows = json.loads(self._guest.ssh("python3 -c " + shlex.quote(script)).stdout)
        return tuple(ProcessIdentity(*row) for row in rows)

    def _retire_background_probes(self, *, deadline):
        """End only the fixture's probes; account Restart keeps background work."""
        if not self._background_births:
            return
        from .native_processes import NATIVE_PROCESS_BATCH
        from .mutator_process import wait_for_process_births_gone
        births = self._background_births
        request = dict(processes=[[p.pid, p.start_ticks] for p in births],
                       terminate=True, seconds=deadline.remaining)
        # These two account processes need no root signalling authority.
        result = self._guest.ssh("python3 -c " + shlex.quote(NATIVE_PROCESS_BATCH) + " "
                                 + shlex.quote(json.dumps(request, separators=(",", ":"))))
        rows = json.loads(result.stdout)
        if (type(rows) is not list or len(rows) != len(births)
                or any(type(row) is not dict or row.get("pid") != process.pid
                       or row.get("start_ticks") != process.start_ticks
                       or row.get("state") not in {"gone", "replaced"}
                       for row, process in zip(rows, births))
                or not wait_for_process_births_gone(self._guest, births, deadline=deadline)):
            raise RuntimeError("the fixture's exact background probes did not retire")
        self._background_births = ()

    def restart_and_verify_replacement(self, *, deadline):
        self.require_active()
        from .mutator_process import wait_for_process_births_gone
        if self._original_invocation is None or not self._retiring_births or self._restart_dispatched:
            raise RuntimeError("restart requires the original captured session exactly once")
        self._restart_dispatched = True
        original = self._original_invocation
        # Account Restart replaces only the broker and its children inside the
        # same PAM login, including in focused diagnostics.
        original_login = self._read_login_scope()
        business = deadline.cap(deadline.remaining * 3 / 4, dilate=False)
        with operation_scope(business, guest=self._guest):
            self._retire_background_probes(deadline=business)
            self._restart_through_installed_helper(deadline=business)
            replacement = capture_installed_invocation(self._guest, deadline=business)
            require(replacement.boot == original.boot and replacement.invocation != original.invocation
                    and replacement.run != original.run and replacement.started > original.started,
                    "second launch did not replace the exact installed invocation",
                    "inspect the atomic installed restart transaction", "/opt/seeddesk/account-session show")
            require(wait_for_process_births_gone(self._guest, self._retiring_births, deadline=business),
                    "an original broker, terminal, Mutator or background process outlived the installed restart",
                    "retire the original process births and reap zombies before accepting replacement",
                    "ps -ef --forest; systemctl status seeddesk-login@seedtest.service seeddesk-background-work.service")
            require(self._read_login_scope() == original_login,
                    "the installed restart did not keep SeedDesk's login",
                    "stop only the broker and the programs it launched, and start the next "
                    "broker into the same login",
                    locations.expand("sudo cat @LOGIN_SESSION_PATH@; loginctl list-sessions"))
        self._replacement_invocation = replacement

    def _read_login_scope(self) -> str:
        scope = self._guest.ssh(locations.expand("sudo cat @LOGIN_SESSION_PATH@")).stdout.strip()
        require(re.fullmatch(r"/sys/fs/cgroup/[A-Za-z0-9@._/-]+/session-[A-Za-z0-9]+\.scope", scope) is not None,
                "the running SeedDesk recorded no login",
                "record the login the broker was started into",
                locations.expand("sudo cat @LOGIN_SESSION_PATH@"))
        return scope

    def bind_replacement_session(self, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            if self._replacement_invocation is None or self._replacement_bound:
                raise RuntimeError("the replacement session is not ready for one binding")
            # The ordinary body first retires the original continuity reference.
            # Its old WindowRef stays unusable; no live read of the dead broker
            # is needed to prove the already retained process births ended.
            self._bridge.session_restarted()
            observed = ApplicationObserver(self._guest).read(deadline)
            if (observed["session_id"] != self._replacement_invocation.run
                    or capture_installed_invocation(self._guest, deadline=deadline) != self._replacement_invocation):
                raise RuntimeError("the replacement canonical observation names another installed invocation")
            self._replacement_bound = True

    def resume_conversations(self, claude_identity, codex_identity, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            if not self._replacement_bound or self._conversation_evidence is None:
                raise RuntimeError("conversation resume requires the retired original and bound replacement")
            # End-to-end replacement acceptance: fresh Super+A tree discovers disk records and
            # resumes exact provider
            # sessions (fake providers reject unknown IDs and require input == 'Continue'; guardian
            # edge cases are in frontend::tests::guardian).
            stream_log = self._seeddesk_journal()
            originals = {chat.identity: chat for chat in self._conversation_evidence.chats}
            for _, identity in [
                (CODEX_CHAT_MODEL, codex_identity),
                (CLAUDE_CHAT_MODEL, claude_identity),
            ]:
                original = originals[identity]
                owner = json.loads(self._guest.ssh(f"cat {MUTATOR_STORE}/{identity}.owner").stdout)
                host = owner.get("host", {}) if type(owner) is dict else {}
                require(
                    type(owner) is dict
                    and type(owner.get("schema")) is int and owner["schema"] == 2
                    and owner.get("active") is True
                    and type(host) is dict
                    and host.get("identity") == identity
                    and re.fullmatch(CHAT_HOST_EPOCH_PATTERN, host.get("guardian_epoch", ""))
                    is not None
                    and re.fullmatch(CHAT_HOST_NONCE_PATTERN, host.get("host_nonce", ""))
                    is not None
                    and re.fullmatch(
                        rf"i-{original.tree.guardian.pid}-{CHAT_HOST_SOCKET_TOKEN_PATTERN}\.sock",
                        host.get("ipc_socket_name", ""),
                    )
                    is not None
                    and type(host.get("host_pid")) is int
                    and host["host_pid"] == original.tree.host.pid,
                    f"the power-cycle test's chat {identity} did not retain the dead prior guardian "
                    f"as an active owner: {owner!r}",
                    "preserve abrupt-crash owner intent so the fresh Mutator must prove liveness before takeover",
                    f"cat {MUTATOR_STORE}/{identity}.owner",
                )
            stream_log = resume_recorded_conversations(
                self._guest,
                stream_log,
                retired_processes=self._retiring_mutator_forest.processes,
                retained_chats=self._conversation_evidence.chats,
                deadline=deadline,
                chats=[
                    (CODEX_CHAT_MODEL, codex_identity),
                    (CLAUDE_CHAT_MODEL, claude_identity),
                ],
            )

            # Verify both backends start the one declared SeedDesk runtime MCP bridge;
            # person-answered card creation
            # and cross-backend tool discovery are covered in frontend::tests::prepare_chat and
            # frontend::tests::guardian.
            verify_all_backends_reach_one_declared_tool_bridge(self._guest, ("codex", "claude"))


    def run_vt9_collision_checks(self, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            guest = self._guest
            guest.ssh_ending_session(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
            # This process intentionally survives the command which creates it. A
            # target-VT number is not ownership evidence: launch must refuse the
            # collision and leave this unrelated process untouched.
            unmanaged_pid = guest.ssh_in_isolated_login(
                "sudo sh -c \"setsid sh -c 'exec 9<>/dev/tty9; exec sleep infinity' "
                ">/dev/null 2>&1 & echo \\$!\""
            ).stdout.strip()
            require(unmanaged_pid.isdigit(), "could not create the unmanaged VT9 test owner",
                    "inspect guest process permissions", "ps -ef")
            unmanaged_refusal = guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids), check=False)
            require(
                unmanaged_refusal.returncode != 0
                and "target VT9 is occupied" in unmanaged_refusal.stderr
                and guest.ssh(f"test -e /proc/{unmanaged_pid}", check=False).returncode == 0
                and self._active_vt() == HOST_DESKTOP_TTY,
                "launch did not refuse and preserve an unmanaged VT9 owner",
                "treat every unproven target-VT process as an unrelated collision",
                f"test -e /proc/{unmanaged_pid}; cat /sys/class/tty/tty0/active",
            )
            guest.ssh(f"sudo kill -KILL {unmanaged_pid}", check=False)
            require(
                wait_for_guest_path(guest, f"/proc/{unmanaged_pid}", present=False,
                                    seconds=max(deadline.remaining, 1.0)),
                "the collision fixture process did not end after the test released it",
                "give the unmanaged fixture one process identity with no surviving child",
                f"ps -ef --forest; ls -l /proc/{unmanaged_pid}",
            )

            guest.ssh(
                "sudo systemd-run --unit=foreign-vt9.service --property=StandardInput=tty-force "
                "--property=StandardOutput=tty --property=StandardError=tty --property=TTYPath=/dev/tty9 "
                "--property=KillMode=control-group /bin/sh -c 'trap \"\" TERM; exec sleep infinity'"
            )
            foreign_pid = guest.ssh("systemctl show foreign-vt9.service -p MainPID --value").stdout.strip()
            require(foreign_pid.isdigit() and foreign_pid != "0", "differently named VT9 service did not start",
                    "inspect retained guest journal", "systemctl status foreign-vt9.service")
            foreign_refusal = guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids), check=False)
            require(
                foreign_refusal.returncode != 0
                and "target VT9 is occupied" in foreign_refusal.stderr
                and guest.ssh(f"test -e /proc/{foreign_pid}", check=False).returncode == 0
                and guest.ssh("systemctl is-active --quiet foreign-vt9.service", check=False).returncode == 0,
                "launch stopped a differently named service merely because it occupied VT9",
                "stop only the account console and refuse every other target-VT unit",
                "systemctl status foreign-vt9.service",
            )
            guest.ssh("sudo systemctl kill --signal=KILL foreign-vt9.service; sudo systemctl stop foreign-vt9.service", check=False)
            require(
                wait_for_guest_path(guest, f"/proc/{foreign_pid}", present=False,
                                    seconds=max(deadline.remaining, 1.0)),
                "the differently named collision service did not release its process",
                "end the fixture's complete control group after proving SeedDesk preserved it",
                "systemctl status foreign-vt9.service; ps -ef --forest",
            )

            guest.ssh("sudo chvt 9")
            guest.ssh(f"sudo rm -f {shlex.quote(HOST_COLLISION_LOG)}")
            recipe = selected_guest_recipe()
            runuser = discover_guest_executable(guest, recipe.executable_candidates["runuser"])
            guest.ssh(
                "sudo systemd-run --unit=foreign-graphical-vt9.service "
                "--property=Environment=XDG_SESSION_TYPE=wayland "
                "--property=Environment=XDG_SESSION_CLASS=user "
                "--property=Environment=XDG_SEAT=seat0 "
                "--property=Environment=XDG_VTNR=9 "
                "--property=KillMode=control-group --property=TimeoutStopSec=5s "
                "--property=StandardOutput=journal --property=StandardError=journal "
                "--property=StandardInput=tty-force --property=TTYPath=/dev/tty9 "
                + recipe.parallel_session_command(runuser, HOST_COLLISION_WRAPPER)
            )
            graphical_probe = (
                "matches=0; selected=; "
                "for id in $(loginctl list-sessions --no-legend --no-pager | awk '{print $1}'); do "
                "if "
                'test "$(loginctl show-session "$id" --property=User --value)" = 1000 && '
                'test "$(loginctl show-session "$id" --property=Seat --value)" = seat0 && '
                'test "$(loginctl show-session "$id" --property=TTY --value)" = tty9 && '
                'test "$(loginctl show-session "$id" --property=VTNr --value)" = 9 && '
                'test "$(loginctl show-session "$id" --property=Remote --value)" = no && '
                'test "$(loginctl show-session "$id" --property=Type --value)" = wayland && '
                'test "$(loginctl show-session "$id" --property=Class --value)" = user && '
                'test "$(loginctl show-session "$id" --property=Active --value)" = yes && '
                'test "$(loginctl show-session "$id" --property=State --value)" = active; '
                "then weston_claims=0; "
                "for pid in $(pgrep -x weston); do "
                'if grep -Fq "/session-$id.scope" "/proc/$pid/cgroup"; '
                "then weston_claims=$((weston_claims + 1)); fi; done; "
                'if test "$weston_claims" = 1; then '
                'matches=$((matches + 1)); selected="$id"; fi; fi; done; '
                'test "$matches" = 1 && printf "%s\\n" "$selected"'
            )
            observed = self._settle(
                lambda: guest.ssh(graphical_probe, check=False),
                lambda result: result.returncode == 0,
                boundary="the graphical collision fixture registering its Wayland session on VT9",
                deadline=deadline,
            )
            collision_session = observed.stdout.strip() if observed is not None and observed.returncode == 0 else ""
            collision_diagnostics = guest.work / "graphical-collision-status.txt"
            if re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", collision_session) is None:
                diagnostics = guest.ssh(
                    "sudo systemctl status foreign-graphical-vt9.service --no-pager; "
                    "sudo journalctl -u foreign-graphical-vt9.service --no-pager "
                    "-o short-monotonic; loginctl list-sessions; "
                    "for id in $(loginctl list-sessions --no-legend --no-pager | "
                    "awk '{print $1}'); do loginctl show-session \"$id\"; done; "
                    "pgrep -a weston; for pid in $(pgrep -x weston); do "
                    "printf '\\n/proc/%s/cgroup:\\n' \"$pid\"; "
                    "cat \"/proc/$pid/cgroup\"; done; "
                    f"printf '\\nWeston log:\\n'; cat {shlex.quote(HOST_COLLISION_LOG)}",
                    check=False,
                )
                atomic_file.write_text(collision_diagnostics,
                    f"stdout:\n{diagnostics.stdout}\n\nstderr:\n{diagnostics.stderr}",
                    encoding="utf-8",
                )
            require(
                re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", collision_session) is not None,
                "the graphical collision fixture registered no local Wayland session on VT9",
                "inspect the exact collision compositor and its logind session",
                f"open {collision_diagnostics}",
            )
            # Return to the selected host session while leaving the unrelated
            # graphical session alive on SeedDesk's target VT. Preflight must now see
            # an eligible active host and independently refuse the target collision.
            guest.ssh(f"sudo chvt {HOST_DESKTOP_VT}")
            self._settle(
                lambda: guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode,
                lambda code: code == 0,
                boundary="the selected graphical session reactivating beside the VT9 collision",
                deadline=deadline,
            )
            require(
                guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode == 0,
                "the selected graphical session did not reactivate beside the VT9 collision",
                "inspect both graphical sessions and the kernel active VT",
                "loginctl list-sessions; cat /sys/class/tty/tty0/active",
            )
            graphical_refusal = guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids), check=False)
            require(
                graphical_refusal.returncode != 0
                and "target VT9 is occupied" in graphical_refusal.stderr
                and guest.ssh("systemctl is-active --quiet foreign-graphical-vt9.service", check=False).returncode == 0
                and collision_session in guest.ssh("loginctl list-sessions --no-legend --no-pager").stdout
                and self._active_vt() == HOST_DESKTOP_TTY,
                "launch reclaimed or terminated an unrelated graphical session on VT9",
                "refuse a target-VT collision without terminating its exact logind session",
                "systemctl status foreign-graphical-vt9.service; loginctl list-sessions",
            )
            _terminate_fixture_session(
                guest,
                "foreign-graphical-vt9.service",
                collision_session,
            )


    def _launch_fault(self, fault_name, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(
                launch_command(
                    "/opt/seeddesk/seeddeskctl-fault",
                    "/opt/seeddesk/seeddesk-fault",
                    "/opt/seeddesk/seeddesk-desktop-fault",
                    self._guest.application_ids,
                    fault_name,
                )
            )
            return capture_installed_invocation(self._guest, deadline=deadline), journal_snapshot(self._guest)

    def launch_permission_fault(self, *, deadline):
        # Frontend replacement belongs to the Mutator mode. The full layer keeps
        # this launch-VT state for the stable broker's DRM and VT fault scenarios.
        self._permission_fault = self._launch_fault("render-permission-denied-during-vt-release", deadline=deadline)

    def verify_permission_fault_recovery(self, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            if self._permission_fault is None:
                raise RuntimeError("the permission-loss fault has no retained invocation and baseline")
            invocation, before = self._permission_fault
            state = self._settle(
                lambda: self._observe_running_fault(invocation, deadline=deadline),
                lambda state: state[0] == HOST_DESKTOP_TTY
                and vt_fault_recovered(invocation, before, state[1], target=HOST_DESKTOP_VT, permission_loss=True),
                boundary="the injected release-time permission loss recovering to the host VT",
                deadline=deadline,
            )
            require(
                state[0] == HOST_DESKTOP_TTY
                and vt_fault_recovered(invocation, before, state[1], target=HOST_DESKTOP_VT, permission_loss=True),
                "the injected release-time DRM permission loss killed the compositor",
                "recover only permission failures covered by a local or kernel-confirmed release proof",
                "systemctl status seeddesk-login@seedtest.service; journalctl -t seeddesk -o cat",
            )
            activation_before = journal_snapshot(self._guest)
            self._guest.ssh("sudo chvt 9")
            def reactivated(state):
                return state[0] == "tty9" and any(
                    event.get("event") == "session_activated" and event.get("initial") is False
                    for event in current_broker_events(invocation, activation_before, state[1]))
            state = self._settle(
                lambda: self._observe_running_fault(invocation, deadline=deadline), reactivated,
                boundary="the permission-loss compositor completing verified reactivation on VT9",
                deadline=deadline,
            )
            require(
                reactivated(state),
                "the permission-loss fault compositor did not complete verified reactivation",
                "retain the strong render block until libseat activation and VT9 verification complete",
                "systemctl status seeddesk-login@seedtest.service; journalctl -t seeddesk -o cat",
            )
            self._guest.ssh_ending_session(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
            self._await_installed_exit(invocation, deadline=deadline)

    def launch_noop_switch_fault(self, *, deadline):
        self._noop_switch = self._launch_fault("accept-vt-switch-without-switch", deadline=deadline)

    def verify_noop_switch_recovery(self, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            # Wait observes guard expiry (VT_SWITCH_VERIFICATION_TIMEOUT, 0.25s) rather than timing
            # it; a stuck
            # guard still fails, while the wait budget must cover journald publication latency on a
            # loaded guest.
            if self._noop_switch is None:
                raise RuntimeError("the no-op VT fault has no retained invocation and baseline")
            invocation, before = self._noop_switch
            state = self._settle(
                lambda: self._observe_running_fault(invocation, deadline=deadline),
                lambda state: vt_fault_recovered(invocation, before, state[1],
                                                 target=HOST_DESKTOP_VT, permission_loss=False),
                boundary="the exact no-op switch epoch cancelling its render guard", deadline=deadline)
            require(
                vt_fault_recovered(invocation, before, state[1], target=HOST_DESKTOP_VT, permission_loss=False),
                "an accepted VT request that produced no kernel switch left rendering quiesced",
                "expire the epoch-bound local render guard and redraw when the kernel remains on VT9",
                "journalctl -t seeddesk -o cat",
            )
            require(
                state[0] == "tty9",
                "the bounded no-op switch recovery changed VT or replaced the compositor",
                "cancel only the stale render guard while retaining the active VT9 session",
                "systemctl status seeddesk-login@seedtest.service; cat /sys/class/tty/tty0/active",
            )
            self._guest.ssh_ending_session(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
            self._await_installed_exit(invocation, deadline=deadline)

    def _observe_running_fault(self, invocation, *, deadline):
        state = self._active_vt(), journal_snapshot(self._guest, synchronized=False)
        if capture_installed_invocation(self._guest, deadline=deadline) != invocation:
            raise RuntimeError("the fault's original installed invocation changed during recovery")
        return state


    def _await_installed_exit(self, invocation, *, deadline):
        terminal = await_installed_retirement(self._guest, invocation, deadline=deadline)
        self._await_host_active(deadline, "the retired invocation did not restore the selected graphical session")
        return terminal


    def run_operational_command_checks(self, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            guest = self._guest
            # Both hardware-fault fixtures retire their own login. Restore the
            # running account session these existing misuse/log checks require.
            guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
            # These benign decoys model both mutable paths the old operational entry
            # points trusted. Every real operation below must keep their marker absent
            # and must never return either distinctive decoy status.
            target_decoy = "/home/seedtest/SeedDesk/target/release/seeddeskctl"
            target_marker = "/tmp/seeddesk-target-controller-decoy-ran"
            cargo_decoy = "/home/seedtest/.cargo/bin/cargo"
            cargo_marker = "/tmp/seeddesk-cargo-decoy-ran"
            for path, marker, status in [
                (target_decoy, target_marker, 73),
                (cargo_decoy, cargo_marker, 74),
            ]:
                program = f"#!/bin/sh\nprintf '%s\\n' ran > {marker}\nexit {status}\n"  # atomic-write: exempt only its existence is tested, after the decoy could have run
                guest.ssh(
                    f"mkdir -p {shlex.quote(str(Path(path).parent))}; "
                    f"printf %s {shlex.quote(program)} > {shlex.quote(path)}; "  # atomic-write: exempt a decoy run only by later commands, after this one returned
                    f"chmod 0755 {shlex.quote(path)}"
                )

            checkout_stop = guest.ssh("sudo /opt/seeddesk/seeddeskctl stop", check=False)
            require(
                checkout_stop.returncode != 0
                and TRUSTED_CONTROLLER_PATH in checkout_stop.stderr,
                f"a non-installed controller serviced stop: {checkout_stop.stdout} {checkout_stop.stderr}",
                "require the running controller inode to match the installed root-owned controller",
                f"sudo {TRUSTED_CONTROLLER_PATH} stop",
            )
            require(
                guest.ssh("/opt/seeddesk/account-session active", check=False).returncode == 0,
                "the refused checkout controller stopped the running service",
                "perform no operation before installed-controller validation",
                "systemctl status seeddesk-login@seedtest.service",
            )

            for target in ["stop", "crash-report"]:
                helper = guest.ssh(
                    f"make -C /home/seedtest/SeedDesk {target}", check=False
                )
                require(
                    helper.returncode not in {0, 73, 74}
                    and TRUSTED_CONTROLLER_PATH in helper.stderr,
                    f"unprivileged make {target} did not refuse with the direct installed command: {helper.stdout} {helper.stderr}",
                    "keep the checkout target as an unprivileged misuse indicator",
                    f"make {target}",
                )

            unsupported = guest.ssh(
                f"sudo {TRUSTED_CONTROLLER_PATH} unsupported-operational-command",
                check=False,
            )
            require(
                unsupported.returncode not in {0, 73, 74}
                and "unrecognized subcommand 'unsupported-operational-command'" in unsupported.stderr,
                f"an unsupported installed operation returned {unsupported.returncode}",
                "fail closed without consulting a checkout controller or Cargo",
                f"sudo {TRUSTED_CONTROLLER_PATH} --help",
            )

            self._verify_installed_log_attachment(deadline=deadline)
            for marker in [target_marker, cargo_marker]:
                require(
                    guest.ssh(f"test ! -e {marker}", check=False).returncode == 0,
                    f"operational command executed planted decoy {marker}",
                    "remove every checkout build and Cargo path from routine operations",
                    f"ls -l {target_marker} {cargo_marker}",
                )
            self._decoy_markers = (target_marker, cargo_marker)


    @staticmethod
    def _retire_owned_probe(probe, failure):
        try:
            with suspend_operation():
                deadline = Deadline.after(30)
                with progress_boundary("shutdown.probe.retire", clock=deadline.clock.monotonic, expires=deadline.expires):
                    probe.retire(deadline=deadline)
        except BaseException as cleanup:
            if failure is None:
                raise
            failure.add_note("shutdown probe cleanup also failed: " + str(cleanup))

    def _verify_installed_log_attachment(self, *, deadline):
        # Shared transient probe ownership is deliberately separate from the
        # installed session observer. Its root supervisor retains cancellation
        # authority after this payload drops to the desktop account.
        from .guest_probe_process import GuestProbeProcess
        invocation = capture_installed_invocation(self._guest, deadline=deadline)
        request = dict(run=invocation.run, invocation=invocation.invocation,
                       pid=invocation.pid, seconds=deadline.remaining)
        probe = GuestProbeProcess(self._guest, invocation.run, log_attachment_source(),
                                  (json.dumps(request),), lifetime=deadline)
        self._owned_probes.append(probe)
        failure = None
        try:
            probe.start(deadline=deadline)
            ready = probe.read(deadline=deadline)
            require(isinstance(ready, dict) and ready.get("stage") == "started"
                    and ready.get("run") == invocation.run and ready.get("invocation") == invocation.invocation
                    and type(ready.get("pid")) is int and ready["pid"] > 1
                    and type(ready.get("start_ticks")) is int and ready["start_ticks"] > 0
                    and type(ready.get("uid")) is int and ready["uid"] > 0,
                    "the installed logs command was not owned under the desktop account",
                    "start the actual Makefile logs route before requesting the broker record",
                    locations.expand("@CONTROLLER_PATH@ logs"))
            probe.acknowledge(deadline=deadline)
            # One bounded request makes the selected broker publish a fresh,
            # content-free event. The existing command acknowledges routing;
            # the follower's stdout separately proves real journal access.
            self._guest.ssh(locations.expand("@CONTROLLER_PATH@ capture-performance --seconds 1 --interval-seconds 1"))
            attached = probe.read(deadline=deadline)
            require(isinstance(attached, dict) and attached.get("stage") == "attached"
                    and current_capture_message(attached.get("message"), invocation.run, invocation.pid),
                    "the installed logs route did not read the selected broker's fresh record",
                    "require positive unprivileged journal attachment before retiring the follower",
                    locations.expand("@CONTROLLER_PATH@ logs"))
            complete_probe_terminal(
                probe, deadline,
                "the logs probe did not complete after its selected record. Repair: retire the follower and its whole owned unit. Verify: systemctl list-units 'seeddesk-vm-probe-*'",
            )
            after = capture_installed_invocation(self._guest, deadline=deadline)
            require(after == invocation, "the broker changed during installed logs observation",
                    "retain the selected invocation through attachment", "/opt/seeddesk/account-session show")
        except BaseException as error:
            failure = error
            raise
        finally:
            self._retire_owned_probe(probe, failure)

    def _require_decoys_absent(self, reason):
        for marker in getattr(self, "_decoy_markers", ()):
            require(
                self._guest.ssh(f"test ! -e {marker}", check=False).returncode == 0,
                f"{reason} executed planted decoy {marker}",
                "keep routine operations independent of checkout builds and the user toolchain",
                f"ls -l {marker}",
            )



    def _prepare_polite_recording(self, *, deadline):
        self.require_active()
        if self._polite_recordings is not None:
            raise RuntimeError("polite shutdown recording admission cannot be replayed")
        # This runs after the final fresh installed session is launched. Keep
        # restoration custody before the first artifact mutation.
        invocation = capture_installed_invocation(self._guest, deadline=deadline)
        self._polite_recordings = InstalledRecordings(self._guest, invocation.run)
        self._polite_recordings.activate(deadline)
        return self._polite_recordings

    def _finish_polite_recording(self, path, *, deadline):
        self.require_active()
        if self._polite_recordings is None or self._polite_recordings_restored:
            raise RuntimeError("polite shutdown has no pending recorder owner")
        # Actual MP4 evidence comes from the caller; this joins its exact saver
        # and strict retained-birth disappearance before restoring both aliases.
        self._polite_recordings.saved(path, deadline)
        self._polite_recordings.restore(deadline)
        self._polite_recordings_restored = True

    def stop_installed_session(self, *, deadline):
        """Stop the session an earlier case left running, as each verifier of
        the closing walk stops its own, so the walk's first launch is asked
        for from the host VT like every launch after it."""
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")

    def finish_desktop_and_shutdown(self, *, deadline):
        self.require_active()
        with operation_scope(deadline, guest=self._guest):
            # Each verifier is its own progress phase, so a report says which
            # of them the walk's time went to. Every verifier stays a direct
            # call: the coverage tests read the case's call graph.
            def phase(name):
                return progress_boundary("shutdown.finish." + name,
                                         clock=deadline.clock.monotonic,
                                         expires=deadline.expires)

            with phase("arranged-desktop"):
                verify_arranged_desktop_survives_a_restart(self._guest)
            with phase("desktop-contents"):
                verify_the_desktop_shows_and_opens_what_it_holds(self._guest)
            with phase("background-half"):
                verify_a_background_half_measures_before_anything_is_opened(self._guest)
            with phase("start-menu-app"):
                verify_a_repository_app_starts_from_the_start_menu(self._guest)
            with phase("desktop-action"):
                verify_an_installed_desktop_action_runs(self._guest)
            with phase("wayland-presentation"):
                verify_ordered_wayland_presentation(self._guest)
            with phase("polite-shutdown"):
                verify_polite_start_shutdown(
                    self._guest, recording_factory=self._prepare_polite_recording,
                    recording_finish=self._finish_polite_recording)


    def capture_failure(self, error, *, deadline):
        """Retain the seeddesk journal before teardown; the guest may be stopped."""
        self._token.check()
        def capture_journal():
            journal = self._guest.ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat", check=False
            ).stdout
            atomic_file.write_text(self._guest.work / "full-shutdown-failure-journal.txt", journal)
        with operation_scope(deadline, guest=self._guest):
            capture_failure_notes(error, (("full shutdown fixture journal unavailable", capture_journal),))

    def retire_dependents(self, *, deadline):
        self._token.check()
        deadline.check("retiring full shutdown dependent resources")
        failures = []
        try:
            self._retire_background_probes(deadline=deadline)
        except BaseException as error:
            failures.append(error)
        if self._polite_recordings is not None:
            try:
                self._polite_recordings.require_retired()
            except BaseException as error:
                failures.append(error)
        retire_owners(self._owned_probes, deadline, failures)
        raise_cleanup_failures(failures, note_prefix="another shutdown observer retirement failed: ")
        # Retire any owned observers left held after an earlier failure using the runner's fresh
        # cleanup
        # budget; installed sessions and borrowed full-chain apps remain for the guest's lifetime.

    def restore_resources(self, *, deadline):
        self._token.check()
        deadline.check("restoring full shutdown resources")
        # Success restored the two aliases before the final key powered off the
        # guest. Failure may restore only after actual recording retirement;
        # unresolved custody remains with outer Guest teardown, never a new Stop.
        if self._polite_recordings is not None and not self._polite_recordings_restored:
            self._polite_recordings.restore(deadline)
            self._polite_recordings_restored = True
        self._retired = True
