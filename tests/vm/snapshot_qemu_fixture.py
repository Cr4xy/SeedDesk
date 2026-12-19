"""
Software-QEMU fixture for snapshot/runstate tests needing neither KVM nor a provisioned image (uses
standard QEMU tools and PC BIOS).
Its boot sector increments a RAM counter so stopped-state checks verify actual instruction
execution.
"""
from __future__ import annotations

from contextlib import ExitStack
from pathlib import Path
import re
import subprocess
import tempfile

from host_pressure import dilated, timeout_report
from idle_guest import idle_guest
from vm_acceptance.causal_wait import await_condition
from vm_acceptance.operation import Deadline, operation_scope
from vm_transport import QmpSession, TransportMetrics


class CounterMachine:
    def __init__(self, directory: Path, image: Path, incarnation: int):
        self.resources = ExitStack()
        # The Guest's own constructor builds it in this directory, never started; the
        # software QEMU and its monitor below are this machine's.
        self.guest = idle_guest(self.resources.callback, work=directory)
        try:
            self.log_path = directory / f"qemu-{incarnation}.log"
            log = self.resources.enter_context(self.log_path.open("w"))  # atomic-write: exempt a live log, appended to as it runs
            endpoint = directory / f"qmp-{incarnation}.sock"
            process = subprocess.Popen(
                ["qemu-system-x86_64", "-machine", "pc,accel=tcg", "-m", "32",
                 "-smp", "1", "-nodefaults", "-display", "none", "-serial", "none",
                 "-monitor", "none", "-S", "-no-reboot", "-drive",
                 f"file={image},format=qcow2,if=ide", "-qmp",
                 f"unix:{endpoint},server=on,wait=off"],
                stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                close_fds=True,
            )
            self.guest.process = process
            self.resources.callback(self.stop_process)
            self.guest._qemu_incarnation = incarnation
            self.guest.qmp_session = QmpSession(endpoint, TransportMetrics())
            self.resources.callback(self.guest.qmp_session.close)
            with operation_scope(Deadline.after(10)):
                self.connect()
        except BaseException:
            self.close()
            raise

    def connect(self):
        def connected():
            if self.guest.process.poll() is not None:
                raise RuntimeError("Software QEMU exited during startup: " + self.log_path.read_text())
            try:
                self.guest.qmp_session.connect()
                return True
            except (FileNotFoundError, ConnectionRefusedError):
                return False

        await_condition(connected, bool, boundary="software QEMU QMP startup",
                        seconds=10, interval=0.01)

    def stop_process(self):
        process = self.guest.process
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()

    def close(self):
        self.resources.close()

    def memory(self):
        answer = self.guest.qmp("human-monitor-command", {"command-line": "xp /2xw 0x500"})
        match = re.fullmatch(r"[0-9a-f]+:\s+(0x[0-9a-f]+)\s+(0x[0-9a-f]+)\s*",
                             answer.get("return", ""))
        if "error" in answer or match is None:
            raise RuntimeError(f"QEMU returned invalid counter memory: {answer!r}")
        return tuple(int(value, 16) for value in match.groups())

    def await_boot(self):
        return await_condition(self.memory, lambda memory: memory[1] == 0xB007,
                               boundary="counter guest boot", seconds=10, interval=0.01)

    def await_advance(self, before):
        return await_condition(self.memory, lambda memory: memory != before and memory[1] == 0xB007,
                               boundary="counter guest execution", seconds=10, interval=0.01)


class SnapshotQemuFixture:
    def __init__(self):
        self.resources = ExitStack()
        self.machine = None
        self.incarnation = 0
        try:
            self.directory = Path(self.resources.enter_context(
                tempfile.TemporaryDirectory(prefix="seeddesk-snapshot-qemu-")))
            self.resources.callback(self.stop)
            # cli; initialize DS/SS/SP; clear counter at 0x500; set marker at
            # 0x504; increment dword [0x500] forever. No interrupt or host clock
            # drives this counter: only executing guest instructions does.
            code = bytes.fromhex(
                "fa31c08ed88ed0bc007c66c706000500000000c706040507b066ff060005ebf9")
            raw = self.directory / "guest.raw"
            raw.write_bytes(code + b"\0" * (510 - len(code)) + b"\x55\xaa"  # atomic-write: exempt written before the process that reads it starts
                            + b"\0" * ((1 << 20) - 512))
            self.image = self.directory / "guest.qcow2"
            # Converting one mebibyte is quick on a quiet disk; no operation is
            # open here and only the conversion ends it, so this is a stall
            # budget that names the stall when it is spent.
            budget = dilated(10)
            try:
                subprocess.run(["qemu-img", "convert", "-f", "raw", "-O", "qcow2",
                                str(raw), str(self.image)], check=True,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=budget)
            except subprocess.TimeoutExpired as stalled:
                raise RuntimeError(timeout_report("qemu-img convert", 10, budget)) from stalled
        except BaseException:
            self.close()
            raise

    def start(self):
        self.stop()
        self.incarnation += 1
        self.machine = CounterMachine(self.directory, self.image, self.incarnation)
        return self.machine

    def stop(self):
        machine, self.machine = self.machine, None
        if machine is not None:
            machine.close()

    def close(self):
        self.resources.close()

    def __enter__(self):
        return self

    def __exit__(self, *_error):
        self.close()
