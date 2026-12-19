"""Trusted registry binding a Guest to declared frozen-parameter shortcut experiments (disallowing
arbitrary packets, shell snippets, or predicates); covers physical/uinput keyboards and real VT
switches while shortcut semantics live in headless tests.
"""
from __future__ import annotations

from dataclasses import dataclass
import json
from typing import Callable

from .configuration import HOST_DESKTOP_VT
from .causal_wait import await_condition
from .core import require
from .keyboard import press_key
from .operation import Deadline, operation_scope
from .portals import await_portal_client  # Preserve the legacy registry's exported alias.
from .shortcut_experiment_types import (ChordDelivery, ClientExperiment, ExperimentId,
                                        ExperimentResult, TestChord)
from .ui_outcomes import OutcomeSpec
from .terminal import unlock_session_if_needed
import atomic_file


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    # Only the trusted binding defines semantic settlement. The case cannot
    # supply a predicate or declare the physical handler's return completed.
    settlement: Callable[[object], OutcomeSpec] | None = None


def _events(guest, client, count):
    del guest
    value = await_condition(client["read"], lambda state: state.get("event_ordinal", 0) >= count,
                            boundary=f"{count} owned shortcut transitions", seconds=20)
    if any(value.get(name) != expected for name, expected in client["binding"]):
        raise RuntimeError("shortcut delivery replaced the owned public request")
    require(len(value["events"]) == count and not value.get("foreign"),
            f"shortcut events repeated or escaped their caller: {value!r}",
            "pair physical activations and releases and unicast only to the owning sender",
            f"cat {client['state']}; cat {client['log']}")
    require([event["event"] for event in value["events"]] == [
        "activated" if index % 2 == 0 else "deactivated" for index in range(count)],
        f"shortcut transitions were not paired: {value!r}",
        "end each activation exactly once before a fresh press", f"cat {client['state']}")
    return value


def bind_shortcut_experiments(guest, resolve_client):
    """Runner-only registry validating owned allocations: checks/retains the shared operation ledger
    across the handler, latches exceptions, and scopes raw transport permits (including cleanup) to
    this invocation.
    """
    def run(identity, parameter_type, body, *, settlement=None):
        def execute(parameters, *, deadline: Deadline):
            if type(parameters) is not parameter_type:
                raise TypeError("physical experiment parameters do not match its declared identity")
            with operation_scope(deadline, guest=guest):
                client = resolve_client(parameters.client)
                counts = body(parameters, client, deadline)
                return ExperimentResult(identity, tuple(counts))
        return ExperimentBinding(parameter_type, execute, settlement)

    def chord(parameters, client, deadline):
        if (type(parameters.chord) is not TestChord or type(parameters.count) is not int
                or parameters.count < 2 or parameters.count % 2):
            raise TypeError("a shortcut delivery experiment requires declared chord/count data")
        if client["read"]().get("event_ordinal") != parameters.count - 2:
            raise RuntimeError("shortcut delivery lacks its exact previous event prefix")
        press_key(guest, parameters.chord.value)
        _events(guest, client, parameters.count)
        return (parameters.count,)

    def keyboards(parameters, client, deadline):
        from .input_receipts import OwnedInputJoin, consumed_device_removal
        from .physical_input import PhysicalInputProducer
        from .ui_outcomes import Observation

        token = guest.observation_authority.capture()
        evidence = {"schema": 1, "stage": "incomplete", "devices": []}

        def record():
            value = json.dumps(evidence, separators=(",", ":"), sort_keys=True)
            if len(value.encode()) > 8192:
                raise ValueError("shortcut keyboard evidence exceeded its bound")
            pending = guest.work / "shortcut-keyboard-lifecycle.pending"
            atomic_file.write_text(pending, value + "\n")
            pending.replace(guest.work / "shortcut-keyboard-lifecycle.json")
            return value

        def observe():
            token.check()
            return Observation(token, desktop=guest.observe_desktop())

        def await_value(reader, boundary):
            return await_condition(reader, lambda value: value is not None,
                                   boundary=boundary, seconds=deadline.remaining)

        class Keyboard:
            def __init__(self):
                self.owner = PhysicalInputProducer(guest)
                client["inputs"].append(self.owner)
                self.batch = 0
                ready = self.owner.start(deadline=deadline)
                join = await_value(lambda: OwnedInputJoin.observe(ready, observe()),
                                   "the owned shortcut keyboard arrival")
                self.binding = join.binding
                self.owner.bind(join, deadline=deadline)
                self.record = {"binding": self.binding, "consumed": [], "stage": "bound",
                    "helper": {name: ready[name] for name in ("pid", "start_ticks", "parent_pid", "parent_start_ticks")}}
                evidence["devices"].append(self.record)
                record()

            def edge(self, key, down):
                self.batch += 1
                self.owner.emit(self.batch, [[1, key, int(down)]], deadline=deadline)
                receipt = await_value(lambda: self.owner.consumed(observe()),
                                      "the shortcut keyboard edge consumed by the broker and generation")
                self.owner.acknowledge(receipt, deadline=deadline)
                self.last = receipt
                self.record["consumed"].append({"batch_id": self.batch, "serial": receipt.serial,
                    "device_serial": receipt.device_serial, "source_micros": receipt.source_micros})
                record()
                return receipt

            def remove(self):
                self.owner.remove_held(deadline=deadline)
                receipt = await_value(lambda: self.owner.removed(observe()),
                                      "the held shortcut keyboard removal consumed by the generation")
                self.owner.retire(deadline=deadline)
                self.record.update(stage="held_removed_and_reaped", removal_serial=receipt.serial,
                                   removal_device_serial=receipt.device_serial)
                record()
                return receipt

            def retire(self):
                self.owner.retire(deadline=deadline)
                receipt = await_value(lambda: consumed_device_removal(observe(), self.last.device),
                                      "the released shortcut keyboard removal")
                self.record.update(stage="removed_and_reaped", removal_serial=receipt.serial,
                                   removal_device_serial=receipt.device_serial)
                record()

        guest.ssh("sudo modprobe uinput")
        if client["read"]().get("event_ordinal") != 2:
            raise RuntimeError("shortcut keyboard lifecycle lacks its exact initial callback pair")
        first, second = Keyboard(), Keyboard()
        keyboard_overlap(first, second, lambda count: _events(guest, client, count))
        second.retire()
        evidence["vt_probe"] = _keyboard_vt(guest, client, deadline)
        unlock_session_if_needed(guest, "shortcut-keyboard-lifecycle")
        press_key(guest, "ctrl-f10")
        _events(guest, client, 12)
        evidence["stage"] = "overlap_removal_and_vt_completed"
        print("shortcut_input_witness " + record(), flush=True)
        return (3, 4, 5, 6, 7, 8, 9, 10, 12)

    return {
        ExperimentId.CHORD_DELIVERY: run(ExperimentId.CHORD_DELIVERY, ChordDelivery, chord),
        ExperimentId.KEYBOARD_LIFETIME: run(ExperimentId.KEYBOARD_LIFETIME, ClientExperiment, keyboards),
    }


def _keyboard_vt(guest, client, deadline):
    client["arm_vt_restore"]()
    probe = _vt_probe(guest, client["broker_session"], dict(client["binding"]), client["state"], deadline)
    client["probes"].append(probe)
    probe.start(deadline=deadline)
    for expected in (9, 10):
        value = probe.read(deadline=deadline)
        if (type(value) is not dict or set(value) != {"kind", "count"}
                or type(value["kind"]) is not str or value["kind"] != "events"
                or type(value["count"]) is not int or value["count"] != expected):
            raise RuntimeError("shortcut VT probe omitted its exact ordered callback stage")
        _events(guest, client, expected)
        probe.acknowledge(deadline=deadline)
    value = probe.read(deadline=deadline)
    if (type(value) is not dict or set(value) != {"kind", "vt"}
            or type(value["kind"]) is not str or value["kind"] != "restored"
            or type(value["vt"]) is not int or value["vt"] != 9):
        raise RuntimeError("shortcut VT probe omitted its original active console")
    probe.acknowledge(deadline=deadline)
    if probe.read(deadline=deadline) is not None:
        raise RuntimeError("shortcut VT probe published an unexpected later stage")
    probe.acknowledge(deadline=deadline)
    probe.finish(deadline=deadline)
    probe.retire(deadline=deadline)
    client["vt_restored"]()
    return {"identity": probe.identity, "result": probe.main_result}


def _vt_probe(guest, session, binding, state_path, deadline):
    # Shared guest-unit custody is supplied by the LED owner. Import lazily so
    # isolated protocol controls do not substitute an unqualified local owner.
    from .guest_probe_process import GuestProbeProcess

    if guest.observe_desktop().get("session_id") != session:
        raise RuntimeError("the shortcut VT experiment belongs to a replaced broker")
    return GuestProbeProcess(guest, session, SHORTCUT_KEYBOARD_PROBE,
        (state_path, str(HOST_DESKTOP_VT), json.dumps(binding), str(deadline.remaining)),
        lifetime=deadline)


def keyboard_overlap(first, second, expect):
    """Runs an ACK-fenced two-keyboard overlap schedule: re-pressing the first holder while the
    second is held guards against premature deactivation, and final release plus a fresh pair fence
    the immutable signal prefix.
    """
    def press(keyboard):
        keyboard.edge(29, True)
        keyboard.edge(68, True)

    def release(keyboard):
        keyboard.edge(68, False)
        keyboard.edge(29, False)

    press(first)
    expect(3)
    press(second)
    release(first)
    press(first)
    release(first)
    second.edge(29, False)
    expect(4)
    second.edge(68, False)
    press(first)
    expect(5)
    first.remove()
    expect(6)
    press(second)
    expect(7)
    release(second)
    expect(8)


SHORTCUT_KEYBOARD_PROBE = r'''
import json
from pathlib import Path
import subprocess
import sys
import time
from contextlib import ExitStack
from evdev import UInput, ecodes

path = Path(sys.argv[1])
identity = json.loads(sys.argv[3])
previous = None
deadline = time.monotonic() + float(sys.argv[4])

def remaining():
    left = deadline - time.monotonic()
    if left <= 0:
        raise TimeoutError("shortcut VT probe deadline expired")
    return left

def wait(description, predicate):
    while time.monotonic() < deadline:
        if predicate(): return
        time.sleep(.05)
    raise AssertionError(description)

def journal():
    return subprocess.check_output(["journalctl", "-t", "seeddesk", "-b", "-n", "2000", "-o", "cat", "--no-pager"], text=True, timeout=remaining())

def expect(count):
    wait(f"expected {count} shortcut events", lambda: len(json.loads(path.read_text())["events"]) >= count)
    state = json.loads(path.read_text())
    global previous
    assert all(state.get(name) == value for name, value in identity.items())
    assert type(state.get("sequence")) is int and state["sequence"] > 0
    assert state.get("event_ordinal") == len(state["events"])
    assert all(event["ordinal"] == index and event["session"] == identity["session"]
               and event["id"] == "talk"
               and event["event"] == ("activated" if index % 2 else "deactivated")
               for index, event in enumerate(state["events"], 1))
    if previous is not None:
        assert state["sequence"] > previous["sequence"]
        assert state["events"][:len(previous["events"])] == previous["events"]
    assert state["phase"] == "bound", state
    assert len(state["events"]) == count and not state.get("foreign"), state
    previous = state
    publish({"kind": "events", "count": count})

def emit(keyboard, key, down):
    keyboard.write(ecodes.EV_KEY, key, int(down))
    keyboard.syn()

def press(keyboard):
    emit(keyboard, ecodes.KEY_LEFTCTRL, True)
    emit(keyboard, ecodes.KEY_F10, True)

def release(keyboard):
    emit(keyboard, ecodes.KEY_F10, False)
    emit(keyboard, ecodes.KEY_LEFTCTRL, False)

with ExitStack() as stack:
    assert Path('/sys/class/tty/tty0/active').read_text().strip() == 'tty9'
    keyboards = []
    for number in (3,):
        name = "SeedDesk VM shortcut VT " + identity["allocation"]
        keyboard = stack.enter_context(UInput({ecodes.EV_KEY: list(range(1, 128))}, name=name))
        wait(f"libinput did not discover {name}", lambda: any("input_device_added" in line and name in line for line in journal().splitlines()))
        keyboards.append(keyboard)
    second, = keyboards
    press(second)
    expect(9)
    paused = journal().count('"event":"session_paused"')
    try:
        subprocess.run(["chvt", sys.argv[2]], check=True, timeout=remaining())
        wait("the requested VT was not active", lambda: Path('/sys/class/tty/tty0/active').read_text().strip() == 'tty' + sys.argv[2])
        wait("SeedDesk did not release its input devices", lambda: journal().count('"event":"session_paused"') > paused)
        expect(10)
        release(second)
        assert second.device.active_keys() == []
    finally:
        subprocess.run(["chvt", "9"], check=True, timeout=remaining())
    wait("the original VT was not restored", lambda: Path('/sys/class/tty/tty0/active').read_text().strip() == 'tty9')
publish({"kind": "restored", "vt": 9})
'''
