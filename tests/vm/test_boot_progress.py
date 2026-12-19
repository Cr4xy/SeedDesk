"""Covers boot-progress stall detection (e.g. a USB tablet stall vs slow loaded boots reaching "Run
/init") using scripted manual-clock readings with no live guest or sleep.
"""

from __future__ import annotations

import contextlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/vm"))

import atomic_file  # noqa: E402
import scripted_guest  # noqa: E402
from vm_acceptance import boot_progress, provisioning  # noqa: E402
from vm_acceptance.operation import Deadline, check_operation, operation_scope  # noqa: E402
from vm_acceptance.boot_progress import BootWatch, Reading, ThreadReading, judge  # noqa: E402

# A failed boot's console from its eleventh-from-last line on, as its run's
# `serial.log` retained it; its first line arrived at about 0.1 s of a direct
# kernel boot.
FAILED_CONSOLE = (
    "[    1.484305] usb 1-1: New USB device found, idVendor=0627, idProduct=0001, bcdDevice= 0.00",
    "[    1.486408] usb 1-1: New USB device strings: Mfr=1, Product=4, SerialNumber=11",
    "[    1.487394] usb 1-1: Product: QEMU USB Keyboard",
    "[    1.488112] usb 1-1: Manufacturer: QEMU",
    "[    1.488753] usb 1-1: SerialNumber: 68284-0000:00:02.0-1",
    "[    1.493376] sr 2:0:0:0: Attached scsi generic sg0 type 5",
    "[    1.511734] hid: raw HID events driver (C) Jiri Kosina",
    "[    1.526288] usbcore: registered new interface driver usbhid",
    "[    1.527071] usbhid: USB HID core driver",
    "[    1.533311] input: QEMU QEMU USB Keyboard as /devices/pci0000:00/0000:00:02.0/usb1/1-1/1-1:1.0/"
    "0003:0627:0001.0001/input/input5",
    "[    1.587436] hid-generic 0003:0627:0001.0001: input,hidraw0: USB HID v1.11 Keyboard [QEMU QEMU USB Keyboard] "
    "on usb-0000:00:02.0-1/input0",
    "[    1.611431] usb 1-2: new high-speed USB device number 3 using xhci_hcd",
)
LAST_LINE = FAILED_CONSOLE[-1]

MAIN, CPU0, CPU1, WORKER = 10, 11, 12, 20
NAMES = {MAIN: "qemu-system-x86", CPU0: "CPU 0/KVM", CPU1: "CPU 1/KVM", WORKER: "worker"}


class Machine:
    """Simulated QEMU /proc view over virtual time: delivers console lines at declared times and
    integrates per-phase thread run/wait shares into cumulative schedstat counters.
    """

    def __init__(self, lines, phases):
        self.lines = tuple(lines)
        self.phases = tuple(phases)
        self.read_count = 0
        self.now = 0.0

    def console_bytes(self, at):
        return sum(len(text.encode()) + 1 for when, text in self.lines if when <= at)

    def threads(self, at):
        totals, states, start = {}, {}, 0.0
        for until, shares in self.phases:
            end = min(until, at)
            for tid, (state, ran, waited) in shares.items():
                spent = max(0.0, end - start)
                before = totals.get(tid, (0, 0))
                totals[tid] = (before[0] + round(ran * spent * 1e9), before[1] + round(waited * spent * 1e9))
                states[tid] = state(at) if callable(state) else state
            if at <= until:
                break
            start = until
        return tuple(ThreadReading(tid, states[tid], *totals[tid]) for tid in sorted(states))

    def reading(self, at):
        return Reading(at, self.console_bytes(at), self.threads(at))

    def read(self, pid, console, at):
        self.read_count += 1
        self.now = at
        return self.reading(at)

    def details(self, pid):
        return [{"tid": thread.tid, "name": NAMES.get(thread.tid), "state": thread.state,
                 "ran_seconds": thread.ran_ns / 1e9, "waited_seconds": thread.waited_ns / 1e9,
                 "waits_in": "kvm_vcpu_block" if thread.tid in (CPU0, CPU1) else "do_sys_poll",
                 "system_call": "ioctl" if thread.tid in (CPU0, CPU1) else "ppoll"}
                for thread in self.threads(self.now)]

    def readings(self, until, step=1.0):
        return [self.reading(index * step) for index in range(int(until / step) + 1)]


def failed_boot():
    """Item-64 stall: full speed for 1.7 s then silent/asleep while a guest build runs, leaving QEMU
    woken a few times/s with 2% CPU wait, which must not count as holding the guest.
    """
    lines = [(0.1 + index * 0.13, text) for index, text in enumerate(FAILED_CONSOLE[:-1])] + [(1.7, LAST_LINE)]
    return Machine(lines, (
        (1.7, {MAIN: ("S", 0.1, 0.01), CPU0: ("R", 0.9, 0.02), CPU1: ("R", 0.9, 0.02)}),
        (math.inf, {MAIN: ("S", 0.001, 0.02), CPU0: ("S", 0.0, 0.0), CPU1: ("S", 0.0, 0.0)}),
    ))


def loaded_boot():
    """A boot held by load: its kernel reaches "Run /init" at 43.55 s, then it is silent for 205 s while its
    processors are runnable but kept waiting for most of every second, and its SSH answers at 300 s."""
    lines = [(2.0 + index * 4.0, f"[ {2.0 + index * 4.0:11.6f}] kernel line {index}") for index in range(10)]
    lines += [(43.55, "[   43.550123] Run /init as init process"), (60.0, "[  OK  ] Reached target basic.target"),
              (80.0, "[  OK  ] Started systemd-udevd.service"), (285.0, "[  OK  ] Started ssh.service")]
    held = {MAIN: ("R", 0.05, 0.3), CPU0: ("R", 0.25, 0.75), CPU1: ("R", 0.25, 0.75)}
    return Machine(lines, ((math.inf, held),))


class Monitor:
    """QEMU's monitor as the capture sees it: canned answers, or one request it never answers."""

    REGISTERS = ("CPU#0\nRAX=0000000000000000 RBX=ffffffff8c40a940\nEIP=ffffffff8b6a1c2f EFL=00000246 [---Z-P-] "
                 "CPL=0 II=0 A20=1 SMM=0 HLT=1\nCPU#1\nRAX=0000000000000000\nEIP=ffffffff8b6a1c2f EFL=00000246 "
                 "[---Z-P-] CPL=0 II=0 A20=1 SMM=0 HLT=1\n")

    def __init__(self, status="running", unanswered=None):
        self.status = status
        self.unanswered = unanswered
        self.asked = []
        self.closed = False

    def execute(self, execute, arguments=None):
        line = (arguments or {}).get("command-line")
        self.asked.append(line or execute)
        # As `vm_transport.QmpSession` does: a request inside an expired operation is refused.
        check_operation("QMP response")
        if (line or execute) == self.unanswered:
            raise RuntimeError(f"QMP {execute} failed: timed out")
        answers = {
            "query-status": {"status": self.status, "running": self.status == "running"},
            "query-cpus-fast": [{"cpu-index": 0, "thread-id": CPU0}, {"cpu-index": 1, "thread-id": CPU1}],
            "info pic": "kvm-ioapic: ...\n",
            "info lapic": "dumping local APIC state for CPU 0\nISR (none)\nIRR 0x31\n",
            "info registers -a": self.REGISTERS,
        }
        return {"return": answers[line or execute]}

    def close(self):
        self.closed = True


class JudgementTests(unittest.TestCase):

    def test_the_failed_boot_is_a_stall_a_window_after_its_last_line_and_not_before(self):
        readings = failed_boot().readings(400)
        verdicts = {reading.at: judge(readings[:index + 1]).verdict for index, reading in enumerate(readings)}
        self.assertEqual(verdicts[181.0], boot_progress.PROGRESS,
                         "the window that still holds the last console line was called a stall")
        self.assertEqual(verdicts[182.0], boot_progress.STALL)
        self.assertNotIn(boot_progress.STALL, [verdict for at, verdict in verdicts.items() if at < 182.0])
        self.assertEqual({verdict for at, verdict in verdicts.items() if at >= 182.0}, {boot_progress.STALL})

    def test_a_boot_held_by_load_is_never_a_stall_even_silent_for_longer_than_the_window(self):
        machine = loaded_boot()
        readings = machine.readings(300)
        verdicts = [judge(readings[:index + 1]) for index in range(len(readings))]
        self.assertNotIn(boot_progress.STALL, [judgement.verdict for judgement in verdicts])
        silent = verdicts[270]
        self.assertEqual((silent.verdict, silent.console_bytes), (boot_progress.HELD, 0),
                         "the 205-second silence held by load was not judged as load")
        self.assertGreater(silent.waited_seconds, 0.1 * silent.seconds)

    def test_a_thread_seen_waiting_on_the_disk_holds_the_guest(self):
        machine = Machine([(0.5, "[    0.100000] Linux version")], ((math.inf, {
            MAIN: ("S", 0.001, 0.0), CPU0: ("S", 0.0, 0.0),
            WORKER: (lambda at: "D" if int(at) % 3 == 0 else "S", 0.001, 0.0)}),))
        readings = machine.readings(400)
        judgements = [judge(readings[:index + 1]) for index in range(len(readings))]
        self.assertNotIn(boot_progress.STALL, [judgement.verdict for judgement in judgements])
        self.assertEqual(judgements[-1].held_states, ("D",))
        self.assertIn("waiting on the disk or memory (D)", judgements[-1].describe())

    def test_a_stopped_qemu_holds_the_guest(self):
        machine = Machine([], ((math.inf, {MAIN: ("T", 0.0, 0.0), CPU0: ("T", 0.0, 0.0)}),))
        self.assertEqual(judge(machine.readings(400)).verdict, boot_progress.HELD)

    def test_a_guest_busy_without_output_is_working_not_stalled(self):
        machine = Machine([(0.5, "[    0.100000] Linux version")],
                          ((math.inf, {MAIN: ("S", 0.01, 0.0), CPU0: ("R", 1.0, 0.0), CPU1: ("S", 0.0, 0.0)}),))
        self.assertEqual(judge(machine.readings(400)).verdict, boot_progress.WORKING)

    def test_waits_for_a_processor_below_a_tenth_of_the_window_do_not_hide_a_stall(self):
        for share, verdict in ((0.099, boot_progress.STALL), (0.101, boot_progress.HELD)):
            with self.subTest(share=share):
                machine = Machine([], ((math.inf, {MAIN: ("S", 0.001, share), CPU0: ("S", 0.0, 0.0)}),))
                self.assertEqual(judge(machine.readings(200)).verdict, verdict)

    def test_a_thread_runnable_without_a_processor_holds_the_guest_before_its_wait_is_accounted(self):
        # Run delay reaches schedstat only when the thread next runs: a processor thread kept runnable and given
        # no processor for the whole window reads neither ran nor waited.
        machine = Machine([(0.5, "[    0.100000] Linux version")],
                          ((math.inf, {MAIN: ("S", 0.001, 0.0), CPU0: ("R", 0.0, 0.0), CPU1: ("S", 0.0, 0.0)}),))
        readings = machine.readings(400)
        judgements = [judge(readings[:index + 1]) for index in range(len(readings))]
        self.assertNotIn(boot_progress.STALL, [judgement.verdict for judgement in judgements])
        self.assertEqual((judgements[-1].verdict, judgements[-1].held_states), (boot_progress.HELD, ("R",)))
        self.assertIn("runnable without a processor", judgements[-1].describe())

    def test_a_running_thread_seen_runnable_is_not_held(self):
        machine = Machine([], ((math.inf, {MAIN: ("S", 0.0, 0.0), CPU0: ("R", 1.0, 0.0)}),))
        self.assertEqual(judge(machine.readings(400)).verdict, boot_progress.WORKING)

    def test_a_kernel_that_accounts_no_processor_time_is_never_stalled(self):
        # schedstat reads "0 0 0" for every thread when the kernel keeps no scheduler accounting.
        readings = [Reading(at, 0, (ThreadReading(MAIN, "S", 0, 0), ThreadReading(CPU0, "S", 0, 0)))
                    for at in range(0, 401)]
        self.assertEqual(judge(readings).verdict, boot_progress.UNREAD)

    def test_a_guest_watched_for_less_than_a_window_is_never_stalled(self):
        readings = Machine([], ((math.inf, {CPU0: ("S", 0.0, 0.0)}),)).readings(179)
        self.assertEqual(judge(readings).verdict, boot_progress.YOUNG)

    def test_a_guest_whose_threads_could_not_be_read_is_never_stalled(self):
        readings = [Reading(at, 0, ()) for at in range(0, 401)]
        self.assertEqual(judge(readings).verdict, boot_progress.UNREAD)

    def test_a_thread_that_ended_inside_the_window_still_counts(self):
        # A worker waited for a processor until 100 s and ended; the latest reading no longer lists it. The window
        # from 20 s holds 24 s of its waiting.
        readings = [Reading(at, 0, ((ThreadReading(CPU0, "S", 0, 0),)
                                    + ((ThreadReading(WORKER, "R", 0, int(at * 0.3e9)),) if at <= 100 else ())))
                    for at in range(0, 201)]
        judgement = judge(readings)
        self.assertEqual(judgement.verdict, boot_progress.HELD)
        self.assertAlmostEqual(judgement.waited_seconds, 24.0, places=3)


class ProgressTests(unittest.TestCase):
    def test_the_guest_is_read_once_a_second_and_only_the_window_is_kept(self):
        machine = loaded_boot()
        with mock.patch.object(boot_progress, "read_qemu", machine.read):
            progress = boot_progress.BootProgress(4242, Path("/nonexistent"))
            for step in range(4001):
                progress.observe(step * 0.25)
        self.assertEqual(machine.read_count, 1001)
        self.assertLessEqual(progress.readings[-1].at - progress.readings[0].at, 181.0)
        self.assertGreaterEqual(progress.readings[-1].at - progress.readings[0].at, 180.0)

    def test_a_real_process_reads_as_threads_and_a_console(self):
        with tempfile.TemporaryDirectory() as temporary:
            console = Path(temporary) / "serial.log"
            atomic_file.write_text(console, "[    0.000000] Linux version\n")
            reading = boot_progress.read_qemu(os.getpid(), console, 7.0)
        self.assertEqual((reading.at, reading.console_bytes), (7.0, 29))
        own = {thread.tid: thread for thread in reading.threads}
        self.assertIn(os.getpid(), own)
        self.assertIn(own[os.getpid()].state, "RS")
        self.assertGreater(own[os.getpid()].ran_ns, 0)

    def test_a_process_qemu_started_is_read_with_it(self):
        # The cache builder's package store is a process QEMU starts (`guestfwd`); its waits are the guest's.
        child = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE)
        try:
            reading = boot_progress.read_qemu(os.getpid(), Path("/nonexistent"), 0.0)
        finally:
            child.stdin.close()
            child.wait()
        self.assertIn(child.pid, {thread.tid for thread in reading.threads})

    def proc_tree(self, threads):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for tid, files in threads.items():
            folder = root / "4242" / "task" / str(tid)
            folder.mkdir(parents=True)
            for name, text in files.items():
                atomic_file.write_text(folder / name, text)
        self.enterContext(mock.patch.object(boot_progress, "PROC", root))
        return root

    def test_a_thread_that_ends_during_the_capture_keeps_the_evidence(self):
        whole = {"stat": "4242 (qemu-system-x86) S 1 2 3", "schedstat": "2000000 3000000 7\n",
                 "comm": "qemu-system-x86\n", "wchan": "do_sys_poll", "syscall": "271 0x0 0x0", "children": ""}
        # A worker that retired between the listing and its reading: its stat was read, its schedstat is gone.
        self.proc_tree({4242: whole, 4250: {"stat": "4250 (worker) S 1 2 3", "comm": "worker\n"}})
        details = boot_progress.thread_details(4242)
        self.assertEqual([(detail["tid"], detail["ran_seconds"]) for detail in details], [(4242, 0.002), (4250, None)])
        self.assertEqual(details[0]["system_call"], "ppoll")
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        progress = boot_progress.BootProgress(4242, directory / "serial.log")
        judgement = progress.read(0.0)
        self.assertEqual([thread.tid for thread in progress.readings[-1].threads], [4242])
        evidence, document = boot_progress.capture(
            4242, BootWatch(console=directory / "serial.log", evidence=directory), progress, judgement)
        self.assertIsNotNone(evidence, document.get("unwritten"))
        self.assertEqual(len(json.loads(evidence.read_text())["threads"]), 2)

    def test_a_process_gone_reads_as_no_threads(self):
        reading = boot_progress.read_qemu(2 ** 22 + 1, Path("/nonexistent"), 0.0)
        self.assertEqual((reading.threads, reading.console_bytes), ((), 0))

    def test_the_console_line_skips_qemus_own_words_and_counts_past_the_tail(self):
        with tempfile.TemporaryDirectory() as temporary:
            console = Path(temporary) / "serial.log"
            filler = "".join(f"[ {index:11.6f}] filler line\n" for index in range(4000))
            atomic_file.write_text(console, filler + "\x1b[0;32m  OK  \x1b[0m] Started job\r" + LAST_LINE
                                   + "\nqemu-system-x86_64: terminating on signal 15 from pid 1 (python3)\n")
            line = boot_progress.console_line(console)
        self.assertEqual((line["line"], line["text"]), (4001, LAST_LINE))


class LookTests(unittest.TestCase):
    def test_a_look_has_no_connect_limit_of_its_own(self):
        # OpenSSH holds `ConnectTimeout` against the banner too, which a loaded guest sends late.
        launched = []

        def popen(arguments, **options):
            launched.append((arguments, options))
            return SimpleNamespace()

        with (mock.patch.object(provisioning.subprocess, "Popen", popen),
              mock.patch.object(provisioning, "_active_vm_artifact_pass_fds", return_value=(77,))):
            provisioning.ssh_look(Path("/key"), 2222, Path("/known_hosts"))
        arguments, options = launched[0]
        self.assertEqual([argument for argument in arguments if "ConnectTimeout" in argument], [])
        self.assertIn("BatchMode=yes", arguments)
        self.assertEqual(arguments[-2:], ["seedtest@127.0.0.1", "true"])
        self.assertEqual(options["stdin"], subprocess.DEVNULL)
        self.assertEqual(options["pass_fds"], (77,), "the look does not hold the run's artifact lease")

    def test_no_guest_command_joins_a_users_ssh_multiplexing(self):
        # User ssh ControlMaster/ControlPersist would leave a background master holding command
        # pipes (and look leases) open after exit, hanging reads; guest commands must join no user
        # multiplexing (harness uses vm_transport.MultiplexedSsh).
        launched = []

        def popen(arguments, **options):
            launched.append(arguments)
            return SimpleNamespace()

        def run(arguments, **options):
            launched.append(arguments)
            return subprocess.CompletedProcess(arguments, 0, "", "")

        def copy(arguments, **options):
            launched.append(arguments)
            options["stdout"].write(b"guest file")
            return SimpleNamespace(returncode=0, stderr=b"")

        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        with mock.patch.object(provisioning.subprocess, "Popen", popen):
            provisioning.ssh_look(Path("/key"), 2222, Path("/known_hosts"))
        with mock.patch.object(provisioning, "run", run):
            provisioning.ssh_command(Path("/key"), 2222, Path("/known_hosts"), "true")
        with mock.patch.object(provisioning.subprocess, "run", copy):
            provisioning.copy_guest_file(Path("/key"), 2222, Path("/known_hosts"), "/etc/hostname",
                                         directory / "hostname")
        for arguments in launched:
            with self.subTest(command=arguments[-1]):
                self.assertEqual(arguments[1:3], ["-F", "/dev/null"])
                self.assertIn("ControlMaster=no", arguments)
                self.assertIn("ControlPath=none", arguments)


class Look:
    """One look over SSH as the wait sees it: it ends at a declared moment of the manual clock with a status, or
    never (a guest that accepted the connection and says nothing)."""

    def __init__(self, clock, ends_at, status):
        self.clock, self.ends_at, self.status = clock, ends_at, status
        self.started = clock.now
        self.returncode = None
        self.killed = False
        self.killed_at = None

    def poll(self):
        if self.returncode is None and self.ends_at is not None and self.clock.now >= self.ends_at:
            self.returncode = self.status
        return self.returncode

    def kill(self):
        self.killed = True
        if self.returncode is None:
            self.killed_at = self.clock.now
            self.returncode = -9

    def wait(self, timeout=None):
        return self.returncode

    def communicate(self, timeout=None):
        return "", "" if self.returncode in (0, -9) else "kex_exchange_identification: Connection closed by remote host\n"


def forwarder(network_at, listening_at):
    """Models QEMU 8.2 user-net forwarder: accepts host side immediately, retries SYN/ARP at 0, 6,
    18, 30, 42, 54, 66 s (every 12 s after first 6 s) and drops after 75 s while guest lacks an
    address; once addressed, refuses immediately until sshd listens at listening_at.
    """

    def behaviour(start, index):
        if start >= network_at:
            return (start, 0) if start >= listening_at else (start, 255)
        for offset in (6, 18, 30, 42, 54, 66):
            if start + offset >= network_at:
                instant = start + offset
                return (instant, 0) if instant >= listening_at else (instant, 255)
        return start + 75, 255
    return behaviour


class WaitTests(unittest.TestCase):
    """Shared wait harness on manual clock with scripted SSH looks: before answers_at looks are
    refused immediately, after answers_at they succeed, and answers_at=None leaves every look open
    and silent unless looks(start, index) overrides.
    """

    def run_wait(self, machine, *, answers_at=None, looks=None, monitor=None, dilation=10.0, operation=None):
        clock = scripted_guest.ScriptedClock()
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        console = directory / "serial.log"
        atomic_file.write_text(console, "".join(text + "\n" for _, text in machine.lines))
        monitor = monitor or Monitor()
        started = []

        def behaviour(start, index):
            if looks is not None:
                return looks(start, index)
            if answers_at is None:
                return None, None
            return (start, 255) if start < answers_at else (start, 0)

        def ssh_look(key, port, known_hosts):
            started.append(Look(clock, *behaviour(clock.now, len(started))))
            return started[-1]

        process = SimpleNamespace(pid=4242, returncode=None, poll=lambda: None)
        watch = BootWatch(console=console, evidence=directory, qmp=directory / "qmp.sock", session=monitor)
        environment = {name: value for name, value in os.environ.items() if name != "SEEDDESK_BUDGET_DILATION"}
        error = None
        with (mock.patch.dict(os.environ, environment, clear=True),
              clock.drives(provisioning, dilation=dilation),
              mock.patch.object(provisioning, "ssh_look", ssh_look),
              mock.patch.object(boot_progress, "read_qemu", machine.read),
              mock.patch.object(boot_progress, "thread_details", machine.details)):
            try:
                with (operation_scope(Deadline.after(operation, clock=clock.timing())) if operation is not None
                      else contextlib.nullcontext()):
                    provisioning.wait_for_ssh(process, directory / "key", 2222, directory / "known_hosts",
                                              watch=watch)
            except provisioning.GuestNotReady as raised:
                error = raised
        return SimpleNamespace(clock=clock, error=error, directory=directory, monitor=monitor, looks=started)

    def test_a_boot_is_found_within_one_look_interval_of_its_sshd_listening(self):
        # Round two held one look open: before the guest had its address the forwarder answered it only at its
        # next 12-second retry, and the candidates' guest suite took 31 and 33 s to boot where it took 11 to 17.
        for network_at, listening_at in ((5.0, 8.0), (12.0, 14.0), (40.0, 41.0), (100.0, 103.0)):
            with self.subTest(network_at=network_at, listening_at=listening_at):
                outcome = self.run_wait(loaded_boot(), looks=forwarder(network_at, listening_at))
                self.assertIsNone(outcome.error)
                self.assertLessEqual(outcome.clock.now, listening_at + 2.2 + 1e-6,
                                     f"found {outcome.clock.now - listening_at:.1f} s after sshd listened")
                self.assertTrue(all(look.returncode is not None for look in outcome.looks), "a look was left running")

    def test_a_look_that_answered_just_before_the_bound_counts(self):
        # At this factor the bound falls between two passes (1804.4 and 1804.6 s); every open look answers at
        # 1804.5 s.
        outcome = self.run_wait(loaded_boot(), dilation=10.025,
                                looks=lambda start, index: (max(start, 1804.5), 0) if start > 1000 else (None, None))
        self.assertIsNone(outcome.error, "an answer that came before the bound was thrown away")
        self.assertGreater(outcome.clock.now, 1804.5)

    def test_a_banner_that_comes_late_under_load_passes_and_the_guest_is_read_while_the_look_waits(self):
        # A loaded guest's sshd sent its banner after 5 s; a look with `ConnectTimeout=5` ended first,
        # every time. One look now waits for the banner itself, and the guest is read once a second meanwhile.
        machine = loaded_boot()
        outcome = self.run_wait(machine, looks=lambda start, index: (290.0, 0))
        self.assertIsNone(outcome.error)
        self.assertEqual(len(outcome.looks), provisioning.MAX_OPEN_LOOKS)
        self.assertEqual([look for look in outcome.looks if look.killed_at is not None and look.killed_at < 290.0], [],
                         "a look was cut before its late banner came")
        self.assertGreaterEqual(outcome.clock.now, 290.0)
        self.assertLess(outcome.clock.now, 291.0)
        self.assertGreaterEqual(machine.read_count, 289, "the guest was not read while the look waited")

    def test_a_look_hung_on_a_half_open_connection_does_not_hold_the_wait(self):
        outcome = self.run_wait(loaded_boot(), looks=lambda start, index: (None, None) if index == 0 else (start, 0))
        self.assertIsNone(outcome.error)
        self.assertEqual(len(outcome.looks), 2)
        self.assertTrue(outcome.looks[0].killed, "the open look was left running")
        self.assertLessEqual(outcome.clock.now, provisioning.SSH_LOOK_INTERVAL_SECONDS + 0.2 + 1e-6)

    def test_no_look_is_cut_before_its_own_bound_and_only_a_few_are_open_at_once(self):
        outcome = self.run_wait(loaded_boot(), looks=lambda start, index: (None, None))
        self.assertIsNotNone(outcome.error)
        end = outcome.clock.now
        for look in outcome.looks:
            self.assertTrue(look.killed_at - look.started >= 600.0 - 1e-6 or look.killed_at == end,
                            f"a look started at {look.started:.1f} s was cut at {look.killed_at:.1f} s")
        for moment in sorted({look.started for look in outcome.looks}):
            open_then = [look for look in outcome.looks if look.started <= moment < look.killed_at]
            self.assertLessEqual(len(open_then), provisioning.MAX_OPEN_LOOKS)

    def test_inside_an_operation_the_wait_lasts_as_long_as_the_operation(self):
        # The operation's 300 s are 3,000 at the pinned factor: longer than the wait's own 1,800.
        outcome = self.run_wait(loaded_boot(), answers_at=2500.0, operation=300.0)
        self.assertIsNone(outcome.error)
        self.assertGreaterEqual(outcome.clock.now, 2500.0)

    def test_an_operation_that_runs_out_ends_the_wait_named_and_the_capture_still_asks_qemu(self):
        outcome = self.run_wait(loaded_boot(), operation=60.0)
        message = str(outcome.error)
        self.assertIn("it ended at operation deadline expired", message)
        self.assertIn("QEMU status 'running'", message)
        self.assertEqual(len(outcome.monitor.asked), 6, "the expired operation kept the capture from asking QEMU")
        self.assertGreaterEqual(outcome.clock.now, 600.0)
        self.assertLess(outcome.clock.now, 601.0)
        self.assertTrue(all(look.returncode is not None for look in outcome.looks), "a look was left running")

    def test_the_wait_is_bounded_by_the_stall_rule_so_a_loaded_boot_passes(self):
        # Before item 64 the wait raised at a literal 180 s whatever the repository's stall rule said.
        outcome = self.run_wait(loaded_boot(), answers_at=300.0)
        self.assertIsNone(outcome.error)
        self.assertGreaterEqual(outcome.clock.now, 300.0)
        self.assertEqual(list(outcome.directory.glob("boot-evidence-*")), [], "a passing boot kept evidence")
        self.assertEqual(outcome.monitor.asked, [], "a passing boot asked QEMU's monitor")

    def test_a_held_guest_that_never_answers_fails_at_the_generous_bound_with_what_held_it(self):
        outcome = self.run_wait(loaded_boot())
        self.assertGreaterEqual(outcome.clock.now, 1800.0)
        message = str(outcome.error)
        self.assertTrue(message.startswith("SSH did not become ready: the wait for the guest's SSH exceeded its "
                                           "1800-second deadline"), message)
        self.assertIn("was held by its host", message)
        evidence = json.loads(outcome.error.evidence.read_text())
        self.assertEqual(evidence["judgement"]["verdict"], boot_progress.HELD)

    def test_the_failed_boot_ends_named_with_its_hypervisor_state_long_before_the_bound(self):
        outcome = self.run_wait(failed_boot())
        self.assertIsNotNone(outcome.error, "the stalled guest's wait did not fail")
        self.assertLess(outcome.clock.now, 200.0, "the stall was only noticed at the bound")
        self.assertGreaterEqual(outcome.clock.now, 181.7)
        message = str(outcome.error)
        self.assertTrue(message.startswith(
            f"the guest stalled while booting at console line {len(FAILED_CONSOLE)} ({LAST_LINE!r}): for "), message)
        self.assertIn("virtual processors halted (HLT=1 on CPU 0 and 1)", message)
        self.assertIn("QEMU status 'running'", message)
        self.assertIn(f"evidence: {outcome.error.evidence}", message)
        self.assertIn("looks, the last ended:", message)
        self.assertEqual(outcome.monitor.asked, ["query-status", "query-cpus-fast", "info pic", "info lapic",
                                                 "info lapic", "info registers -a"])
        self.assertFalse(outcome.monitor.closed, "the capture closed the harness's own monitor session")
        self.assertTrue(outcome.looks and all(look.killed for look in outcome.looks), "an open look was not ended")
        evidence = json.loads(outcome.error.evidence.read_text())
        self.assertEqual(evidence["judgement"]["verdict"], boot_progress.STALL)
        self.assertEqual(evidence["console"]["text"], LAST_LINE)
        self.assertEqual({thread["tid"]: thread["waits_in"] for thread in evidence["threads"]}[CPU0], "kvm_vcpu_block")
        self.assertIn("HLT=1", evidence["monitor"][-1]["reply"]["return"])

    def test_a_monitor_that_does_not_answer_is_itself_the_finding(self):
        outcome = self.run_wait(failed_boot(), monitor=Monitor(unanswered="query-status"))
        message = str(outcome.error)
        self.assertLess(outcome.clock.now, 200.0)
        self.assertIn("QEMU's monitor did not answer query-status: QMP query-status failed: timed out", message)
        self.assertEqual(outcome.monitor.asked, ["query-status"], "the capture went on asking a wedged monitor")

    def test_a_capture_that_fails_never_replaces_the_failure(self):
        with mock.patch.object(boot_progress, "console_line", side_effect=ValueError("broken reader")):
            outcome = self.run_wait(failed_boot())
        message = str(outcome.error)
        self.assertTrue(message.startswith("the guest stalled while booting with its console unread: for "), message)
        self.assertIn("its evidence could not be written: the capture itself failed: ValueError('broken reader')",
                      message)
        self.assertIsNone(outcome.error.evidence)

    def test_a_paused_guest_is_named_as_held_by_qemu(self):
        outcome = self.run_wait(failed_boot(), monitor=Monitor(status="paused"))
        self.assertTrue(str(outcome.error).startswith("QEMU held the guest 'paused' (it was not running) at console "
                                                      "line"), str(outcome.error))


class MonitorTests(unittest.TestCase):
    def test_a_session_the_capture_opened_itself_is_closed(self):
        opened = []

        def factory(path):
            opened.append(Monitor())
            return opened[-1]

        watch = BootWatch(console=Path("/nonexistent"), evidence=Path("/nonexistent"), qmp=Path("/tmp/qmp.sock"))
        answers = boot_progress.monitor_state(watch, factory)
        self.assertEqual(len(answers), 6)
        self.assertTrue(opened[0].closed)

    def test_a_guest_without_a_socket_says_so(self):
        watch = BootWatch(console=Path("/nonexistent"), evidence=Path("/nonexistent"))
        self.assertEqual(boot_progress.monitor_state(watch), [{"unavailable": "this guest has no QMP socket"}])


if __name__ == "__main__":
    unittest.main()
