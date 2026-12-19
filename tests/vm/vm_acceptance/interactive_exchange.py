from __future__ import annotations

from . import account_locations as locations

from pathlib import Path
import base64
import json
import shlex
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .operation import Deadline, current_deadline, operation_scope, suspend_operation
from .application_operations import new_journal_lines
from .causal_wait import await_condition
from .core import require
from .journal import journal_event_count, journal_events, journal_snapshot, wait_for_guest_path
from .keyboard import press_key, send_key_transition
from .terminal import launch_seedterm_from_desktop_menu, type_terminal_command
from .visual_constants import ACTION_OUTCOME_TIMEOUT, SEEDTERM_APPLICATION_ID
from .xwayland import (
    running_xwayland_servers,
    xwayland_servers_started_since,
)
import atomic_file
import private_directories


def require_terminal_marker(guest: Guest, marker: str, missing: str, repair: str) -> None:
    """Waits for the command's marker file and saves an HMP screendump on timeout so failures show
    what reached the terminal line (dropped/reordered keys or stuck modifiers).
    """
    if wait_for_guest_path(
        guest, f"/home/seedtest/{marker}", present=True, seconds=ACTION_OUTCOME_TIMEOUT
    ):
        return
    frame = guest.work / f"{marker}-timeout.ppm"
    # The wait may have spent what was left of the operation: the frame is the
    # miss's own evidence, so it is taken outside it.
    with suspend_operation():
        guest.hmp(f"screendump {frame}")
    require(False, missing, repair, f"open {frame} and read the terminal's own line")


TERMINAL_REPEAT_READER = r"""
import hashlib
import json
import os
from pathlib import Path
import signal
import sys
import termios
import time
import tty

def birth(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return {"pid": pid, "start_ticks": int(fields[19])}, int(fields[4])

def publish(state, name, value):
    pending = state / (name + ".new")
    pending.write_text(json.dumps(value, sort_keys=True))
    pending.replace(state / name)

def exact(value, expected):
    return json.dumps(value, sort_keys=True) == json.dumps(expected, sort_keys=True)

def shell_identity(value):
    return (type(value) is dict and set(value) == {"pid", "start_ticks", "tty"}
            and all(type(value[key]) is int for key in value)
            and value["pid"] > 0 and value["start_ticks"] >= 0 and value["tty"] != 0)

def read_control(state, name, expected):
    try:
        with (state / name).open("rb") as source:
            data = source.read(4097)
    except FileNotFoundError:
        return False
    if len(data) > 4096:
        raise RuntimeError("the terminal reader control exceeds its bound")
    # Canonical JSON comparison keeps booleans/floats distinct from integers.
    if not exact(json.loads(data), expected):
        raise RuntimeError("the terminal reader received a foreign or stale control")
    return True

def read_repeats(descriptor, state, allocation, expected=None):
    if expected is not None and (not 0 < len(expected) <= 4096
                                 or any(byte < 32 or byte > 126 for byte in expected)):
        raise ValueError("the exact reader requires bounded printable ASCII fixture bytes")
    with (state / "claimed").open("x") as claim:
        claim.write(allocation)
    def cancelled(_signal, _frame):
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        raise RuntimeError("the terminal reader was cancelled")
    signal.signal(signal.SIGTERM, cancelled)
    process, tty_number = birth(os.getpid())
    parent, parent_tty = birth(os.getppid())
    previous = termios.tcgetattr(descriptor)
    settings = [*previous[:6], [value[0] if isinstance(value, bytes) else value
                               for value in previous[6]]]
    identity = {"allocation": allocation, "process": process,
                "shell": {**parent, "tty": parent_tty}, "tty": tty_number,
                "device": os.fstat(descriptor).st_rdev, "settings": settings,
                "input_kind": "repeat" if expected is None else "exact_ascii"}
    control = {"allocation": allocation, "process": process}
    try:
        if read_control(state, "cancelled", {"allocation": allocation}):
            raise RuntimeError("the terminal reader allocation was cancelled")
        publish(state, "admitted", identity)
        while not read_control(state, "start", {**control, "command": "start"}):
            if read_control(state, "cancelled", {"allocation": allocation}):
                raise RuntimeError("the terminal reader allocation was cancelled")
            time.sleep(.005)
        if read_control(state, "cancelled", {"allocation": allocation}):
            raise RuntimeError("the terminal reader allocation was cancelled")
        tty.setraw(descriptor)
        publish(state, "ready", identity)
        count = 0
        framed = False
        digest = hashlib.sha256()
        def payload_evidence():
            return {} if expected is None else {
                "sha256": digest.hexdigest(), "framing": "bracketed" if framed else "plain"}
        def framing_bytes(wanted):
            for value in wanted:
                if os.read(descriptor, 1) != bytes([value]):
                    raise RuntimeError("the terminal paste framing was incomplete or malformed")
        delimiter = b"\x04" if expected is None else b"\r"
        required = 2 if expected is None else len(expected)
        while True:
            byte = os.read(descriptor, 1)
            if expected is not None and count == 0 and not framed and byte == b"\x1b":
                framing_bytes(b"[200~")
                framed = True
                continue
            if byte == delimiter:
                if count < required or not read_control(
                        state, "released", {**control, "command": "released"}):
                    raise RuntimeError("the terminal delimiter preceded acknowledged release")
                break
            if expected is None:
                if byte not in (b"\x7f", b"\x08"):
                    raise RuntimeError("the raw terminal received no Backspace byte")
            elif byte != expected[count:count + 1] or not byte:
                raise RuntimeError("the terminal did not consume its exact fixture bytes")
            count += 1
            if expected is not None:
                digest.update(byte)
            if count == required:
                if framed:
                    framing_bytes(b"\x1b[201~")
                # Neither repeat nor exact payload consumption releases raw mode.
                # The owner must release, then send the delimiter on this PTY.
                publish(state, "repeated" if expected is None else "consumed",
                        {**identity, "count": count, **payload_evidence()})
    finally:
        termios.tcsetattr(descriptor, termios.TCSANOW, previous)
        publish(state, "restored", identity)
    publish(state, "completed", {**identity, "count": count, **payload_evidence()})

def retire_reader(state, allocation, shell, seconds):
    import select
    end = time.monotonic() + seconds
    publish(state, "cancelled", {"allocation": allocation})
    try:
        with (state / "admitted").open("rb") as source:
            data = source.read(4097)
    except FileNotFoundError:
        # The original session remains the owner of a possibly queued command.
        # Keep the tombstone: a late reader must never enter raw mode.
        return "cancelled-before-admission"
    if len(data) > 4096:
        raise RuntimeError("the reader admission exceeds its bound")
    identity = json.loads(data)
    process = identity["process"]
    if (identity["allocation"] != allocation or not shell_identity(shell)
            or not shell_identity(identity["shell"]) or not exact(identity["shell"], shell)
            or not exact(identity["tty"], shell["tty"])
            or type(process) is not dict or set(process) != {"pid", "start_ticks"}
            or type(process["pid"]) is not int or process["pid"] <= 0
            or type(process["start_ticks"]) is not int or process["start_ticks"] < 0):
        raise RuntimeError("the reader admission has a foreign shell or allocation")
    descriptor = None
    try:
        try:
            descriptor = os.pidfd_open(process["pid"])
            current, _ = birth(process["pid"])
        except (FileNotFoundError, ProcessLookupError):
            current = None
        if current == process:
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGTERM)
            except ProcessLookupError:
                pass  # the pinned original may exit between inspection and signal
            if not select.select([descriptor], [], [], max(0, end - time.monotonic()))[0]:
                raise TimeoutError("the retained reader did not exit")
        # A pidfd exit includes zombies. The original Bash must reap this child.
        while True:
            try:
                current, _ = birth(process["pid"])
            except (FileNotFoundError, ProcessLookupError):
                break
            if current != process:
                break
            if time.monotonic() >= end:
                raise TimeoutError("the original reader was not reaped")
            time.sleep(.005)
    finally:
        if descriptor is not None:
            os.close(descriptor)
    if read_control(state, "restored", identity):
        return "retired"
    # SIGTERM restores in the reader's finally. Also recover an abrupt reader
    # death using the captured settings and the still-owned original shell PTY.
    shell_fd = os.pidfd_open(shell["pid"])
    terminal_fd = None
    try:
        current, terminal = birth(shell["pid"])
        if not exact({**current, "tty": terminal}, shell):
            raise RuntimeError("the terminal shell was replaced before restoration")
        terminal_fd = os.open(f"/proc/{shell['pid']}/fd/0", os.O_RDWR | os.O_NOCTTY)
        current, terminal = birth(shell["pid"])
        if (not exact({**current, "tty": terminal}, shell)
                or os.fstat(terminal_fd).st_rdev != identity["device"]
                or select.select([shell_fd], [], [], 0)[0]):
            raise RuntimeError("the original terminal descriptor was replaced")
        settings = identity["settings"]
        termios.tcsetattr(terminal_fd, termios.TCSANOW, settings)
    finally:
        if terminal_fd is not None:
            os.close(terminal_fd)
        os.close(shell_fd)
    return "retired"

if __name__ == "__main__":
    if sys.argv[1] == "retire":
        print(retire_reader(Path(sys.argv[2]), sys.argv[3], json.loads(sys.argv[4]), float(sys.argv[5])))
    else:
        state = Path(sys.argv[1])
        expected = None
        if len(sys.argv) > 3:
            if sys.argv[3] != "exact-ascii" or len(sys.argv) != 4:
                raise ValueError("the terminal reader mode is unsupported")
            with (state / "expected").open("rb") as source:
                expected = source.read(4097)
        read_repeats(sys.stdin.fileno(), state, sys.argv[2], expected)
"""


def _exchange_equal(value, expected):
    """Compare closed JSON receipts without Python's bool/int/float aliases."""
    return json.dumps(value, sort_keys=True) == json.dumps(expected, sort_keys=True)


def _exchange_write(guest, path, value):
    source = ("import json, pathlib, sys; p=pathlib.Path(sys.argv[1]); "
              "q=p.with_name(p.name+'.new'); q.write_text(sys.argv[2]); q.replace(p)")
    guest.ssh("python3 -c " + shlex.quote(source) + " " + shlex.quote(path)
              + " " + shlex.quote(json.dumps(value, sort_keys=True)))


def _exchange_read(guest, path, *, limit=4096):
    source = ("import pathlib, sys; p=pathlib.Path(sys.argv[1]); "
              "f=p.open('rb') if p.exists() else None; "
              "limit=int(sys.argv[2]); data=f.read(limit+1) if f else b''; "
              "assert len(data)<=limit; sys.stdout.buffer.write(data)")
    text = guest.ssh("python3 -c " + shlex.quote(source) + " " + shlex.quote(path) + " " + str(limit)).stdout
    return json.loads(text) if text else None


def _exchange_receipt(guest, state, name, deadline, *, expected=None, limit=4096):
    value = await_condition(lambda: _exchange_read(guest, state + "/" + name, limit=limit),
                            lambda value: value is not None, boundary="terminal " + name,
                            seconds=deadline.remaining)
    if expected is not None and not _exchange_equal(value, expected):
        raise RuntimeError("the terminal published a foreign or malformed " + name + " receipt")
    return value


def _backspace_edge(guest, held, deadline):
    follower = guest.input_state_follower
    if follower is None:
        raise RuntimeError("the terminal repeat check requires its persistent input observer")
    cursor = follower.transition_cursor()
    send_key_transition(guest, "backspace", held, settle=0)
    available, sequence = follower.wait_for_transition(14, held, cursor, deadline.remaining)
    if not available or sequence is None:
        raise RuntimeError("the guest did not acknowledge the one issued Backspace transition")


def verify_installed_terminal_repeat_bridge(guest: Guest, *, bridge, terminal) -> None:
    """Requires >=2 raw bytes after one key-down to prove installed-client repeat callbacks; never
    stops on a byte count while repeats may still be queued until the owner releases it and sends a
    PTY delimiter.
    """
    import uuid
    from dataclasses import asdict
    from .operation import cleanup_on_failure, own_resource, release_resource

    deadline = current_deadline()
    if deadline is None:
        raise RuntimeError("the terminal repeat bridge requires its scenario deadline")
    allocation = uuid.uuid4().hex
    state = "/home/seedtest/.seeddesk-repeat-" + allocation
    shell = asdict(bridge.terminal_custody_record(terminal).receipt.shell)
    resource = (id(guest), "raw-reader", allocation)
    staged = False
    finished = False
    key_issued = False
    key_released = False
    retired = False

    def retire():
        nonlocal retired
        if retired:
            return
        # Consume this cleanup once. The enclosing owned session is the fallback
        # after any retirement failure; re-entering it cannot repair a lost reply.
        retired = True
        release_resource(resource)
        errors = []
        # Every step gets independent cleanup capacity; a failed key release
        # cannot skip child retirement or the original terminal restoration.
        if key_issued and not key_released:
            try:
                with suspend_operation(), operation_scope(Deadline.after(ACTION_OUTCOME_TIMEOUT), guest=guest):
                    send_key_transition(guest, "backspace", False, settle=0)
            except BaseException as error:
                errors.append(error)
        if staged:
            try:
                with suspend_operation(), operation_scope(Deadline.after(ACTION_OUTCOME_TIMEOUT), guest=guest) as cleanup:
                    result = guest.ssh("python3 " + state + "/reader.py retire " + state
                                       + " " + allocation + " " + shlex.quote(json.dumps(shell))
                                       + " " + str(cleanup.remaining)).stdout.strip()
                    if result not in {"retired", "cancelled-before-admission"}:
                        raise RuntimeError("the raw reader gave no retirement receipt")
                    # Keep an uncertain allocation's tombstone until the owned
                    # application/session retires; never remove its late-start guard.
                    if finished and result == "retired":
                        guest.ssh("rm -rf -- " + state)
            except BaseException as error:
                errors.append(error)
        if errors:
            raise ExceptionGroup("terminal reader cleanup failed", errors)
        retired = True
        release_resource(resource)

    own_resource(resource, retire)
    with cleanup_on_failure(retire):
        encoded = base64.b64encode(TERMINAL_REPEAT_READER.encode()).decode()
        guest.ssh(f"{private_directories.private_directory_command(state)}; "
                  f"printf %s {shlex.quote(encoded)} | base64 -d > {state}/reader.py")  # atomic-write: exempt the terminal runs the reader only after this command returned
        staged = True
        submission = bridge.submit_terminal_pending(
            terminal, f"python3 {state}/reader.py {state} {allocation}", deadline=deadline)
        admitted = _exchange_receipt(guest, state, "admitted", deadline)
        process = admitted.get("process", {})
        if (admitted.get("allocation") != allocation or not _exchange_equal(admitted.get("shell"), shell)
                or not _exchange_equal(admitted.get("tty"), shell["tty"])
                or type(process) is not dict or set(process) != {"pid", "start_ticks"}
                or type(process.get("pid")) is not int or process["pid"] <= 0
                or type(process.get("start_ticks")) is not int or process["start_ticks"] < 0):
            raise RuntimeError("the raw reader was not admitted by the retained terminal shell")
        bridge.require_native(terminal.instance, deadline)
        control = {"allocation": allocation, "process": process}
        _exchange_write(guest, state + "/start", {**control, "command": "start"})
        _exchange_receipt(guest, state, "ready", deadline, expected=admitted)
        key_issued = True
        _backspace_edge(guest, True, deadline)
        _exchange_receipt(guest, state, "repeated", deadline, expected={**admitted, "count": 2})
        _backspace_edge(guest, False, deadline)
        key_released = True
        _exchange_write(guest, state + "/released", {**control, "command": "released"})
        press_key(guest, "ctrl-d")
        completed = _exchange_receipt(guest, state, "completed", deadline)
        count = completed.get("count")
        if type(count) is not int or count < 2:
            raise RuntimeError("the reader did not retain its consumed repeat count")
        if not _exchange_equal(completed, {**admitted, "count": count}):
            raise RuntimeError("the completed reader changed its identity")
        _exchange_receipt(guest, state, "restored", deadline, expected=admitted)
        result = submission.finish(deadline=deadline)
        if (result.completion.status != 0 or asdict(result.prompt.shell) != shell
                or result.prompt.ordinal != result.completion.prompt_ordinal + 1):
            raise RuntimeError("the raw reader did not return successfully to its original shell prompt")
        finished = True
    retire()


def _exchange_original_tasks_gone(guest, births):
    source = """import json, pathlib, sys
for process in json.loads(sys.argv[1]):
    try:
        fields = pathlib.Path(f"/proc/{process['pid']}/stat").read_text().rsplit(')', 1)[1].split()
    except (FileNotFoundError, ProcessLookupError):
        continue
    if int(fields[19]) == process['start_ticks']:
        print('false')
        break
else:
    print('true')
"""
    return json.loads(guest.ssh("python3 -c " + shlex.quote(source) + " "
                                + shlex.quote(json.dumps(births))).stdout)


def verify_interactive_exchange_primitives(guest: Guest, *, bridge) -> None:
    """Exercises installed terminal catalog launch, private X server, typed input, repeat, and
    Unicode transport in VM; native broker and app tests own portable inventory and key rules.
    """
    from dataclasses import asdict
    from .ui_outcomes import WindowRef
    deadline = current_deadline()
    if deadline is None:
        raise RuntimeError("the interactive exchange requires its scenario deadline")
    servers_before = running_xwayland_servers(guest)
    journal_before = journal_snapshot(guest)
    watch = bridge.native_launch(SEEDTERM_APPLICATION_ID, deadline)
    with bridge.terminal_entry(deadline=deadline) as launch:
        watch.dispatching()
        launch_seedterm_from_desktop_menu(guest)
        instance = bridge.await_keyboard_on_arrival(
            WindowRef(watch.await_instance(deadline=deadline, require_window=True)), deadline)
        terminal = WindowRef(instance)
        launch.attach(terminal, deadline=deadline)
    bridge.require_native(instance, deadline)
    shell = bridge.terminal_custody_record(terminal).receipt.shell
    births = [asdict(instance.process), asdict(instance.client_process),
              {"pid": shell.pid, "start_ticks": shell.start_ticks}]
    # The session's own autostart may start and retire an X server of its
    # own meanwhile; only the servers the broker started for the terminal
    # belong to this launch.
    started = xwayland_servers_started_since(guest, servers_before).values()
    displays = sorted(
        f":{record.get('display_number')}"
        for record in journal_events(
            new_journal_lines(journal_before, journal_snapshot(guest)), "xwayland_started")
        if record.get("application_id") == SEEDTERM_APPLICATION_ID)
    require(
        len(displays) == 1 and displays[0] in started,
        f"the focused VM exchange check acquired {displays!r} of the new X servers "
        f"{sorted(started)!r}, not one running X display",
        "give the temporary terminal exactly one private X server",
        "ps -C Xwayland -o pid,args",
    )
    verify_interaction_experiment_primitives(guest, bridge=bridge, terminal=terminal)

    # Native helpers do not replace the installed SeedTerm callback/repeat
    # route. Retain this actual client, physical hold, and its foreground PTY.
    verify_installed_terminal_repeat_bridge(guest, bridge=bridge, terminal=terminal)

    unicode_marker = "/home/seedtest/Grüße-東京"
    guest.ssh(f"rm -f {shlex.quote(unicode_marker)}")
    unicode_shell = bridge.terminal_custody_record(terminal)
    type_terminal_command(guest, f"touch {Path(unicode_marker).name}")
    require_terminal_marker(
        guest,
        Path(unicode_marker).name,
        "the real terminal did not accept non-ASCII text through Linux Unicode input",
        "report and send the Ctrl+Shift+U input-method transport rather than "
        "inventing key positions",
    )
    from .terminal_operations import PromptReceipt
    def unicode_prompt():
        text = guest.ssh("head -c 4097 -- " + shlex.quote(
            unicode_shell.directory + "/" + str(instance.client_process.pid))).stdout
        if len(text.encode()) > 4096:
            raise RuntimeError("the terminal's prompt receipt exceeds its bound")
        receipt = PromptReceipt.parse(text, unicode_shell.nonce)
        if receipt.shell != unicode_shell.receipt.shell:
            raise RuntimeError("Unicode input returned to a replacement terminal shell")
        if receipt.ordinal == unicode_shell.receipt.ordinal:
            return None
        if receipt.ordinal != unicode_shell.receipt.ordinal + 1:
            raise RuntimeError("Unicode input skipped its original shell's next prompt")
        return receipt
    await_condition(unicode_prompt, lambda value: value is not None,
                    boundary="the Unicode command's original shell prompt",
                    seconds=deadline.remaining)
    bridge.require_native(instance, deadline)

    # Omitted intentionally: Wayland/X11 clipboard exchange on the launch's X server, post-read
    # retention, focus-gated offers, and silent-window non-absence belong to headless session tests
    # (x11_clipboard.rs, clients.rs, time.rs).

    # Retire markers before exiting normally—never kill the terminal server, because
    # crash-investigation popups never expire and cover Mutator's VM authority control.
    terminal_exits_before = journal_event_count(
        journal_before,
        "application_process_exited",
        application_id=SEEDTERM_APPLICATION_ID,
    )
    terminal_failures_before = journal_event_count(
        journal_before,
        "application_process_failed",
        application_id=SEEDTERM_APPLICATION_ID,
    )
    terminal_capsules_before = journal_event_count(
        journal_before,
        "application_crash_capsule_started",
        application_id=SEEDTERM_APPLICATION_ID,
    )
    guest.ssh(
        "rm -f /home/seedtest/seeddesk-vm-held-modifier "
        "/home/seedtest/seeddesk-vm-repeat "
        f"{shlex.quote(unicode_marker)}",
        check=False,
    )
    type_terminal_command(guest, "exit")
    bridge.await_native_exit(instance, deadline)
    bridge.require_native_ended(instance)
    await_condition(lambda: _exchange_original_tasks_gone(guest, births), bool,
                    boundary="the original terminal, client and shell task removal",
                    seconds=deadline.remaining)
    bridge.finish_native_terminal(terminal, deadline)
    # A server that was running before the launch may exit meanwhile; what
    # must not remain is one the launch started.
    await_condition(lambda: xwayland_servers_started_since(guest, servers_before),
                    lambda started: not started,
                    boundary="the retained terminal's private X server exit",
                    seconds=deadline.remaining)
    journal = journal_snapshot(guest)
    require(
        not xwayland_servers_started_since(guest, servers_before)
        and journal_event_count(
            journal,
            "application_process_exited",
            application_id=SEEDTERM_APPLICATION_ID,
        )
        > terminal_exits_before
        and journal_event_count(
            journal,
            "application_process_failed",
            application_id=SEEDTERM_APPLICATION_ID,
        )
        == terminal_failures_before
        and journal_event_count(
            journal,
            "application_crash_capsule_started",
            application_id=SEEDTERM_APPLICATION_ID,
        )
        == terminal_capsules_before,
        "the focused VM exchange fixture did not close its terminal normally",
        "exit the representative shell after retiring its clipboard clients; do not kill "
        "an application merely to clean up a harness fixture",
        "ps -ef --forest; ps -C Xwayland -o pid,args; "
        "journalctl -t seeddesk -o cat | grep -E 'application_process|application_crash'",
    )


INTERACTION_PROBE_SOURCE = """
import os
import pwd
import runpy
import sys
identity = pwd.getpwnam("seedtest")
os.initgroups(identity.pw_name, identity.pw_gid)
os.setgid(identity.pw_gid)
os.setuid(identity.pw_uid)
os.environ.update(HOME=identity.pw_dir, USER=identity.pw_name, LOGNAME=identity.pw_name)
collector = runpy.run_path(sys.argv[1])
sys.argv = sys.argv[1:]
if collector["main"](boundary=publish) != 0:
    raise RuntimeError("the interaction collector failed")
"""


def _interaction_probe(guest, session, source, argv, *, lifetime, allocation):
    # The shared owner is supplied by the keyboard-LED slice. This fixture
    # composes its held startup and creator/cgroup/SSH retirement contract.
    from .guest_probe_process import GuestProbeProcess
    return GuestProbeProcess(guest, session, source, argv,
                             lifetime=lifetime, allocation=allocation)


def verify_interaction_experiment_primitives(guest: Guest, *, bridge, terminal) -> None:
    import uuid
    from dataclasses import asdict
    from .configuration import ROOT
    from .interaction_observer import covers_input, validate_target
    from .operation import cleanup_on_failure, own_resource, release_resource

    deadline = current_deadline()
    if deadline is None:
        raise RuntimeError("the interaction observer requires its declared experiment deadline")
    sampler = (ROOT / "crates/seeddesk-mutator-backend/src/vm_controller/operations/experiment_sample.py").read_text()
    collector = Path(__file__).with_name("interaction_observer.py").read_text()
    instance = terminal.instance
    instance.check(guest)
    report_limit = 16 * 1024 * 1024 + 8192  # baseline plus at most fifteen bounded samples
    for repetition in range(2):
        allocation = uuid.uuid4().hex
        target = validate_target({
            "allocation": allocation, "session_id": instance.session,
            "window": instance.window, "launch_serial": instance.launch_serial,
            "application_id": instance.application, "process": asdict(instance.process),
            "client_process": asdict(instance.client_process),
        })
        state = "/home/seedtest/.seeddesk-interaction-" + allocation
        outcome = state + "/outcome"
        artifact = guest.work / f"interaction-experiment-{repetition}.json"
        # Retain the inert owner before staging or any start whose reply could
        # be lost. No absent-unit snapshot can revoke a delayed creator.
        owner = _interaction_probe(
            guest, instance.session, INTERACTION_PROBE_SOURCE,
            (state + "/collector.py", state, outcome, str(deadline.remaining),
             locations.resolve("PERFORMANCE_DIRECTORY")),
            lifetime=deadline, allocation=allocation)
        resource = (id(guest), "interaction-collector", allocation)
        retired = False
        cleanup_budget = None

        def retire():
            nonlocal retired, cleanup_budget
            if retired:
                return
            if cleanup_budget is None:
                cleanup_budget = Deadline.after(ACTION_OUTCOME_TIMEOUT)
            # One original total, including any cleanup continuation. Reserve
            # capacity for evidence and removal if retirement consumes its share.
            errors = []
            try:
                with suspend_operation(), operation_scope(
                        cleanup_budget.cap(cleanup_budget.remaining * .75, dilate=False), guest=guest) as cleanup:
                    owner.retire(deadline=cleanup, force=True)
                    if not owner.retired:
                        raise RuntimeError("the interaction collector has no scope retirement receipt")
            except BaseException as error:
                errors.append(error)
            # Artifact failure cannot skip independent retirement or safe file
            # removal. An unresolved scope keeps its files for Guest teardown.
            try:
                with suspend_operation(), operation_scope(
                        cleanup_budget.cap(cleanup_budget.remaining / 2, dilate=False), guest=guest):
                    evidence = (_exchange_read(guest, state + "/records.json", limit=report_limit)
                                or _exchange_read(guest, state + "/latest.json", limit=report_limit))
                    if evidence is not None:
                        atomic_file.write_text(artifact, json.dumps(evidence))
            except BaseException as error:
                errors.append(error)
            if owner.retired:
                try:
                    with suspend_operation(), operation_scope(cleanup_budget, guest=guest):
                        guest.ssh("rm -rf -- " + state)
                except BaseException as error:
                    errors.append(error)
            if errors:
                raise ExceptionGroup("interaction collector cleanup failed", errors)
            retired = True
            release_resource(resource)

        own_resource(resource, retire)
        with cleanup_on_failure(retire):
            guest.ssh("mkdir -m 700 " + state)
            _exchange_write(guest, state + "/target.json", target)
            for name, source in (("sample.py", sampler), ("collector.py", collector)):
                encoded = base64.b64encode(source.encode()).decode()
                guest.ssh(f"printf %s {shlex.quote(encoded)} | base64 -d > {state}/{name}")  # atomic-write: exempt the owner runs these scripts only after this command returned
            owner.start(deadline=deadline)
            armed = owner.read(deadline=deadline)
            if not _exchange_equal(armed, {"phase": "armed", "target": target}):
                raise RuntimeError("the collector armed another terminal allocation")
            owner.acknowledge(deadline=deadline)
            # The one typed envelope runs in the exact retained foreground shell.
            # Its body publishes the outcome atomically. SSH never fabricates it.
            script = ("import json, pathlib, time; p=pathlib.Path(" + repr(outcome) + "); "
                      "q=p.with_name(p.name+'.new'); "
                      "q.write_text(json.dumps({'allocation':" + repr(allocation)
                      + ",'monotonic_ns':time.monotonic_ns()})); q.replace(p)")
            submission = bridge.submit_terminal_pending(
                terminal, "python3 -c " + shlex.quote(script), deadline=deadline)
            result = submission.finish(deadline=deadline)
            if result.completion.status != 0:
                raise RuntimeError("the terminal's sampled input command failed")
            completed = owner.read(deadline=deadline)
            if not _exchange_equal(completed, {"phase": "completed", "target": target, "status": "passed"}):
                raise RuntimeError("the collector did not publish its successful allocated result")
            report = _exchange_read(guest, state + "/records.json", limit=report_limit)
            require(type(report) is dict and type(report.get("schema")) is int and report["schema"] == 1
                    and report.get("status") == "passed" and _exchange_equal(report.get("target"), target)
                    and covers_input(report.get("records"), report.get("outcome"), target),
                    "input did not occur between complete observations of its exact terminal",
                    "inspect collection endpoints, broker lifetime and the terminal outcome",
                    "cat " + state + "/records.json")
            atomic_file.write_text(artifact, json.dumps(report))
            owner.acknowledge(deadline=deadline)
            if owner.read(deadline=deadline) is not None:
                raise RuntimeError("the collector published work after its completed result")
            owner.acknowledge(deadline=deadline)
            owner.finish(deadline=deadline)  # actual main status, separate from report publication
        retire()
