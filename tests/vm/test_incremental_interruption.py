#!/usr/bin/env python3
"""A gate that kills rustc mid-session must not break the next incremental build.

Authoritative gates once disabled incremental compilation on the claim that an
interrupted rustc leaves an incomplete incremental work product which a later
Cargo process links. Nothing had ever reproduced it. This test tries to: it
builds a small generated crate incrementally with the pinned toolchain, then
repeatedly kills the whole Cargo process group, which is how a gate reaps a
tree, while rustc is inside an incremental session, and requires every
following build to link and its test binaries to compute the current answer.

The interruptions are chosen by observed compiler state rather than by a
timer. During analysis the chosen rustc writes its warnings into a pipe nobody
drains, so it cannot finish its session and the kill cannot arrive late.
During code generation the wrapper stops rustc when it announces its metadata,
proves through /proc/locks that it still holds a live `-working` session, and
kills only then; a compiler that already finalised is let go and the round is
tried again with a fresh edit. A linker stand-in kills the group after writing
a truncated executable, the case Cargo's fingerprints must catch on their own.
Each round edits one module, so the next build mixes cached and recompiled
codegen units, and the expected sum reaches the test binaries at run time, so a
stale or lost object file cannot agree with it.

The same real debris is what `scripts/incremental_guard.py` looks for: every
killed session must be one the guard recognises, and a kill under the guard
must be removed by the next guarded build, which must still pass.
"""

from __future__ import annotations

from contextlib import ExitStack
import json
import os
from pathlib import Path
import pwd
import signal
import subprocess
import sys
import tempfile
import time
import unittest




ROOT = Path(__file__).resolve().parents[2]
GUARD = ROOT / "scripts/incremental_guard.py"
sys.path.insert(0, str(ROOT / "scripts"))
from incremental_guard import OWNERS_LEAF, interrupted_crates  # noqa: E402
from process_scope import descendant_scope, subreaper  # noqa: E402
import atomic_file
import rust_toolchain  # noqa: E402

TOOLCHAIN = rust_toolchain.read_pin(ROOT).release


# A hang guard for the whole scenario, not a measurement: about a dozen small
# Cargo commands normally finish in well under a minute, and the width only
# covers a gate host loaded far past its core count.
INTERRUPTION_SCENARIO_SECONDS = 900.0
CLEANUP_RESERVE_SECONDS = 30.0
INTERRUPTION_CYCLES = 2
MODULES = 4
FILLERS_PER_MODULE = 24
WARNINGS_PER_MODULE = 12

INTERRUPTING_RUSTC = r'''#!/usr/bin/python3
"""RUSTC_WRAPPER for the fixture: interrupt one chosen compilation."""
import fcntl
import json
import os
from pathlib import Path
import select
import signal
import sys
import time

F_SETPIPE_SZ = 1031


def unit(arguments):
    if "--crate-name" not in arguments:
        return None
    name = arguments[arguments.index("--crate-name") + 1]
    if name == "answer":
        return "integration"
    if name == "interrupted":
        return "unittests" if "--test" in arguments else "library"
    return None


def incremental_directory(arguments):
    for index, argument in enumerate(arguments):
        value = argument[2:] if argument.startswith("-C") else ""
        if argument == "-C" and index + 1 < len(arguments):
            value = arguments[index + 1]
        if value.startswith("incremental="):
            return Path(value[len("incremental="):])
    return None


def record(entry):
    with open(os.environ["INTERRUPT_RECORD"], "a", encoding="utf-8") as log:
        log.write(json.dumps(entry, sort_keys=True) + "\n")


def held_sessions(pid, incremental):
    held = set()
    with open("/proc/locks", encoding="ascii") as locks:
        for line in locks:
            fields = line.split()
            if len(fields) >= 6 and fields[1] == "FLOCK" and fields[3] == "WRITE" \
                    and fields[4] == str(pid):
                held.add(int(fields[5].rsplit(":", 1)[1]))
    sessions = []
    for lock in incremental.glob("*/s-*.lock"):
        try:
            if lock.stat().st_ino not in held:
                continue
        except FileNotFoundError:
            continue
        working = lock.with_name(lock.name[: -len(".lock")] + "-working")
        if working.is_dir():
            sessions.append(f"{lock.parent.name}/{working.name}")
    return sorted(sessions)


def state(pid):
    try:
        return Path(f"/proc/{pid}/stat").read_text().rpartition(") ")[2].split()[0]
    except FileNotFoundError:
        return "gone"


def forward(chunk):
    while chunk:
        chunk = chunk[os.write(2, chunk):]


def finish(child, read_end):
    while chunk := os.read(read_end, 65536):
        forward(chunk)
    status = os.waitstatus_to_exitcode(os.waitpid(child, 0)[1])
    raise SystemExit(status if status >= 0 else 128 - status)


def main():
    rustc, arguments = sys.argv[1], sys.argv[2:]
    own = unit(arguments)
    if own is not None:
        arguments = [*arguments, "-C", "linker=" + os.environ["INTERRUPT_LINKER"]]
    chosen = own is not None and own == os.environ.get("INTERRUPT_UNIT")
    phase = os.environ.get("INTERRUPT_PHASE", "")
    environment = {key: value for key, value in os.environ.items() if key != "INTERRUPT_LINK"}
    if chosen and phase == "link":
        environment["INTERRUPT_LINK"] = own
    if not chosen or phase == "link":
        os.execvpe(rustc, [rustc, *arguments], environment)
    incremental = incremental_directory(arguments)
    if incremental is None:
        record({"unit": own, "phase": phase, "outcome": "not-incremental"})
        raise SystemExit(97)
    deadline = time.monotonic() + float(os.environ["INTERRUPT_DEADLINE_SECONDS"])
    read_end, write_end = os.pipe()
    if phase == "analysis":
        fcntl.fcntl(write_end, F_SETPIPE_SZ, 4096)
    child = os.fork()
    if child == 0:
        os.dup2(write_end, 2)
        os.close(read_end)
        os.close(write_end)
        os.execvpe(rustc, [rustc, *arguments], environment)
    os.close(write_end)
    pending = b""
    while time.monotonic() < deadline:
        ready = select.select([read_end], [], [], 0.05)[0]
        if phase == "analysis":
            # Nothing here is drained: rustc blocks on its own warnings and
            # cannot leave the session it opened before emitting them.
            triggered = bool(ready)
        elif ready:
            chunk = os.read(read_end, 65536)
            if not chunk:
                record({"unit": own, "phase": phase, "outcome": "finished"})
                finish(child, read_end)
            forward(chunk)
            lines = (pending + chunk).split(b"\n")
            pending = lines.pop()
            triggered = any(b'"emit":"metadata"' in line for line in lines)
        else:
            triggered = False
        if not triggered:
            if state(child) in ("Z", "gone"):
                record({"unit": own, "phase": phase, "outcome": "finished"})
                finish(child, read_end)
            continue
        os.kill(child, signal.SIGSTOP)
        # The child stopping, or ending first, is reported to its parent;
        # neither is reaped here, so `finish` still collects its status.
        os.waitid(os.P_PID, child, os.WSTOPPED | os.WEXITED | os.WNOWAIT)
        sessions = held_sessions(child, incremental)
        if sessions:
            record({"unit": own, "phase": phase, "outcome": "interrupted",
                    "sessions": sessions})
            os.killpg(os.getpgrp(), signal.SIGKILL)
        os.kill(child, signal.SIGCONT)
        if phase == "codegen":
            record({"unit": own, "phase": phase, "outcome": "missed"})
            finish(child, read_end)
        # sleep: exempt a continued rustc announces nothing about the incremental session it opens, so it runs a moment before it is stopped and looked at again
        time.sleep(0.01)
    record({"unit": own, "phase": phase, "outcome": "timed-out"})
    os.killpg(os.getpgrp(), signal.SIGKILL)


main()
'''

INTERRUPTING_LINKER = r'''#!/usr/bin/python3
"""Linker for the fixture: link normally, or die mid-link like a reaped gate."""
import json
import os
import signal
import sys

arguments = sys.argv[1:]
interrupted = os.environ.get("INTERRUPT_LINK")
if not interrupted:
    os.execvp("cc", ["cc", *arguments])
output = arguments[arguments.index("-o") + 1]
with open(output, "wb") as partial:  # atomic-write: exempt the truncated executable a linker killed mid-link leaves in place, which Cargo's fingerprints must catch
    partial.write(b"\x7fELF" + bytes(60))
os.chmod(output, 0o755)
with open(os.environ["INTERRUPT_RECORD"], "a", encoding="utf-8") as log:
    log.write(json.dumps({"unit": interrupted, "phase": "link", "outcome": "interrupted",
                          "output": os.path.basename(output)}, sort_keys=True) + "\n")
os.killpg(os.getpgrp(), signal.SIGKILL)
'''

INTEGRATION_TEST = "\n".join(
    [
        "fn expected() -> u64 {",
        '    std::env::var("INTERRUPTED_EXPECTED_ANSWER").unwrap().parse().unwrap()',
        "}",
        "",
        "#[test]",
        "fn answer() {",
        "    assert_eq!(interrupted::answer(), expected());",
        "}",
        "",
        *(
            f"pub fn noisy_{index}() {{ let unused_{index} = {index}; }}"
            for index in range(WARNINGS_PER_MODULE)
        ),
        "",
    ]
)


def library_source(literals: list[int]) -> str:
    lines = [
        "pub fn answer() -> u64 {",
        "    " + " + ".join(f"m{index}::part()" for index in range(len(literals))),
        "}",
        "",
    ]
    for index, literal in enumerate(literals):
        lines.append(f"pub mod m{index} {{")
        lines.append(f"    pub fn part() -> u64 {{ {literal} }}")
        for filler in range(FILLERS_PER_MODULE):
            lines.append(
                f"    pub fn filler_{filler}(values: &[u64]) -> u64 {{ values.iter()"
                f".map(|value| value.wrapping_mul({filler + 1}) ^ {literal})"
                ".filter(|value| value % 3 != 0).sum() }"
            )
        for warning in range(WARNINGS_PER_MODULE):
            lines.append(
                f"    pub fn noisy_{warning}() {{ let unused_{warning} = {literal}; }}"
            )
        lines.append("}")
        lines.append("")
    lines += [
        "#[cfg(test)]",
        "mod tests {",
        "    #[test]",
        "    fn answer_matches() {",
        '        let expected: u64 = std::env::var("INTERRUPTED_EXPECTED_ANSWER")',
        "            .unwrap().parse().unwrap();",
        "        assert_eq!(super::answer(), expected);",
        "    }",
        "}",
        "",
    ]
    return "\n".join(lines)


class InterruptedIncrementalCompilationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.lifetime = ExitStack()
        self.addCleanup(self.lifetime.close)
        self.root = Path(self.lifetime.enter_context(tempfile.TemporaryDirectory()))
        self.lifetime.enter_context(subreaper())
        self.lifetime.enter_context(descendant_scope())
        self.expires = time.monotonic() + INTERRUPTION_SCENARIO_SECONDS
        self.crate = self.root / "crate"
        (self.crate / "src").mkdir(parents=True)
        (self.crate / "tests").mkdir()
        atomic_file.write_text(self.crate / "Cargo.toml",
            '[package]\nname = "interrupted"\nversion = "0.1.0"\nedition = "2021"\n\n'
            "[workspace]\n\n[profile.dev]\nincremental = true\n",
            encoding="utf-8",
        )
        atomic_file.write_text(self.crate / "tests/answer.rs", INTEGRATION_TEST, encoding="utf-8")
        self.target = self.root / "target"
        self.incremental = self.target / "debug/incremental"
        self.record = self.root / "interruptions.jsonl"
        wrapper = self.root / "interrupting-rustc"
        atomic_file.write_text(wrapper, INTERRUPTING_RUSTC, encoding="utf-8")
        wrapper.chmod(0o755)
        linker = self.root / "interrupting-linker"
        atomic_file.write_text(linker, INTERRUPTING_LINKER, encoding="utf-8")
        linker.chmod(0o755)
        home = pwd.getpwuid(os.getuid()).pw_dir
        self.environment = {
            "HOME": home,
            "PATH": "/usr/local/bin:/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "LC_ALL": "C.UTF-8",
            "TMPDIR": "/tmp",
            # A Merge Manager validation builds with its protected install,
            # which the account's own store need not hold.
            "RUSTUP_HOME": os.fspath(rust_toolchain.selected_rustup_home()),
            "RUSTUP_TOOLCHAIN": TOOLCHAIN,
            "CARGO_HOME": os.fspath(self.root / "cargo-home"),
            "CARGO_INCREMENTAL": "1",
            "CARGO_BUILD_JOBS": "2",
            "CARGO_NET_OFFLINE": "true",
            "CARGO_TERM_COLOR": "never",
            "RUST_TEST_THREADS": "1",
            "RUSTC_WRAPPER": os.fspath(wrapper),
            "INTERRUPT_LINKER": os.fspath(linker),
            "INTERRUPT_RECORD": os.fspath(self.record),
        }
        self.literals = [11 * (index + 1) for index in range(MODULES)]

    def remaining(self) -> float:
        remaining = self.expires - time.monotonic() - CLEANUP_RESERVE_SECONDS
        if remaining <= 0:
            self.fail("the interrupted-compilation scenario exceeded its hang guard")
        return remaining

    def edit(self, module: int) -> None:
        self.literals[module] += 1000
        atomic_file.write_text(self.crate / "src/lib.rs",
            library_source(self.literals), encoding="utf-8"
        )

    def records(self) -> list[dict[str, object]]:
        if not self.record.exists():
            return []
        return [json.loads(line) for line in self.record.read_text().splitlines()]

    def cargo_test(
        self, unit: str = "", phase: str = "", *, guarded: bool = False
    ) -> tuple[int, str]:
        remaining = self.remaining()
        guard = [
            sys.executable, "-B", os.fspath(GUARD),
            "--target-directory", os.fspath(self.target),
            "--profile-directory", "debug", "--",
        ]
        environment = dict(
            self.environment,
            INTERRUPTED_EXPECTED_ANSWER=str(sum(self.literals)),
            INTERRUPT_UNIT=unit,
            INTERRUPT_PHASE=phase,
            INTERRUPT_DEADLINE_SECONDS=str(remaining),
        )
        process = subprocess.Popen(
            [
                *(guard if guarded else ()),
                *rust_toolchain.rustup_command(), "run", TOOLCHAIN, "cargo", "test",
                "--manifest-path", os.fspath(self.crate / "Cargo.toml"),
                "--target-dir", os.fspath(self.target),
            ],
            cwd="/",
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        try:
            output, _ = process.communicate(timeout=remaining)
        except BaseException:
            # The leader is not reaped yet, so its group cannot be anyone
            # else's. A finished command's group died with it: Cargo waits
            # for its compilers, and every interruption kills the group.
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        return process.returncode, output.decode("utf-8", "replace")

    def assert_passes(self, label: str, *, guarded: bool = False) -> str:
        status, output = self.cargo_test(guarded=guarded)
        self.assertEqual(status, 0, f"{label}:\n{output[-6000:]}")
        self.assertIn("test tests::answer_matches ... ok", output, label)
        self.assertIn("test answer ... ok", output, label)
        return output

    def interrupt(self, unit: str, phase: str) -> dict[str, object]:
        before = len(self.records())
        status, output = self.cargo_test(unit, phase)
        entries = self.records()[before:]
        self.assertEqual(
            [entry["outcome"] for entry in entries],
            ["interrupted"],
            f"{unit} {phase}: {entries}\n{output[-6000:]}",
        )
        self.assertEqual(status, -signal.SIGKILL, output[-6000:])
        entry = entries[-1]
        self.assertEqual((entry["unit"], entry["phase"]), (unit, phase))
        return entry

    def interrupt_in_session(
        self, module: int, unit: str, phase: str, *, guarded: bool = False
    ) -> None:
        # A code-generation kill must land before rustc finalises its session.
        # A compiler that got there first is let go, and a fresh edit gives the
        # next attempt a session of its own; only the hang guard ends this.
        while True:
            self.edit(module)
            before = len(self.records())
            status, output = self.cargo_test(unit, phase, guarded=guarded)
            entries = self.records()[before:]
            if [entry["outcome"] for entry in entries] == ["missed"]:
                self.assertEqual(status, 0, output[-6000:])
                continue
            self.assertEqual(
                [entry["outcome"] for entry in entries],
                ["interrupted"],
                f"{unit} {phase}: {entries}\n{output[-6000:]}",
            )
            self.assertEqual(status, -signal.SIGKILL, output[-6000:])
            sessions = entries[-1]["sessions"]
            self.assertTrue(sessions)
            for session in sessions:
                self.assertTrue(
                    (self.incremental / session).is_dir(),
                    f"the killed rustc left no {session} behind",
                )
            recognised = {crate.name for crate in interrupted_crates(self.incremental)}
            self.assertLessEqual({session.split("/")[0] for session in sessions}, recognised)
            return

    def test_killing_rustc_mid_session_never_breaks_the_next_build(self) -> None:
        self.edit(0)
        self.assert_passes("the first incremental build")
        for cycle in range(INTERRUPTION_CYCLES):
            # Each kill leaves debris for the next, killing the integration test in analysis while
            # its library may still be in codegen; only the library emits metadata (the codegen
            # trigger).
            self.interrupt_in_session(1, "library", "analysis")
            self.interrupt_in_session(2, "library", "codegen")
            self.interrupt_in_session(3, "unittests", "analysis")
            self.interrupt_in_session(0, "integration", "analysis")
            # Link: rustc has finalised its session and the linker dies after
            # leaving a truncated executable where Cargo expects the test.
            self.edit(1)
            linked = self.interrupt("integration", "link")
            self.assertTrue(linked["output"].startswith("answer-"))
            output = self.assert_passes(f"cycle {cycle}: the build after five kills")
            self.assertIn("Compiling interrupted", output)

        # Put back the source of the last finalised session after a kill in
        # code generation: every unit is green again, so the next build reuses
        # that session wholesale and must not pick up the dead one's objects.
        finalised = list(self.literals)
        self.interrupt_in_session(2, "library", "codegen")
        self.literals = finalised
        atomic_file.write_text(self.crate / "src/lib.rs",
            library_source(self.literals), encoding="utf-8"
        )
        self.assert_passes("the build that returned to its finalised source")

    def test_the_guard_removes_a_killed_session_and_the_build_still_passes(self) -> None:
        self.edit(0)
        self.assert_passes("the first guarded build", guarded=True)
        owners = self.target / OWNERS_LEAF
        self.assertEqual(list(owners.glob("*.owner.json")), [])
        # The wrapper kills the guard along with Cargo, as a gate's reap does.
        self.interrupt_in_session(2, "library", "codegen", guarded=True)
        self.assertEqual(len(list(owners.glob("*.owner.json"))), 1)
        output = self.assert_passes("the guarded build after the kill", guarded=True)
        self.assertIn("Removed the incremental state an interrupted build left", output)
        self.assertEqual(interrupted_crates(self.incremental), [])
        self.assertEqual(list(owners.glob("*.owner.json")), [])
        self.edit(1)
        self.assert_passes("a guarded incremental build after the repair", guarded=True)
