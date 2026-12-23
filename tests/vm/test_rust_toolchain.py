from __future__ import annotations

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
for _path in (ROOT / "scripts", Path(__file__).resolve().parent):
    if os.fspath(_path) not in sys.path:
        sys.path.insert(0, os.fspath(_path))
import private_pulse_server  # noqa: E402
import rust_toolchain  # noqa: E402
import rust_toolchain_hosts  # noqa: E402
import rust_toolchain_upgrade_turn  # noqa: E402
import project_upgrade_turn  # noqa: E402
import scripted_turn_support  # noqa: E402
from scripted_turn_support import Log, TurnFailure  # noqa: E402
from pool_host_stand_in import fixture_run  # noqa: E402
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    capture_streams,
    patch_attrs,
    read_json,
    temp_dir,
    write_file,
    write_json,
    write_script,
)

PIN = """# A comment the pin keeps.
[toolchain]
channel = "1.97.1"
profile = "minimal"
components = ["clippy", "rustfmt", "llvm-tools"]
"""

MANIFEST = """manifest-version = "2"
date = "2026-10-01"

[pkg.cargo]
version = "0.100.0 (5f94df478 2026-08-27)"

[pkg.rust]
version = "1.99.0 (b940084d7 2026-09-28)"
git_commit_hash = "b940084d7eb6a299eb4bfeb8e34901bc051e7ac4"

[pkg.rust.target.x86_64-unknown-linux-gnu]
available = true

[pkg.rust-analyzer-preview]
version = "0.3.2600-standalone (b940084d7 2026-09-28)"
"""


#: A staged target of these tests' own: what SeedDesk stages at the moment is
#: not theirs to know.
STAGED = "riscv64gc-unknown-none-elf"
SHIPPED_STAGE = rust_toolchain.STAGED_TARGETS


def stage(case: unittest.TestCase, *targets: str) -> None:
    patcher = mock.patch.object(rust_toolchain, "STAGED_TARGETS", targets)
    patcher.start()
    case.addCleanup(patcher.stop)


class PinTests(unittest.TestCase):
    def test_the_repository_pins_one_exact_release_with_what_the_gate_needs(self) -> None:
        pin = rust_toolchain.read_pin(ROOT)
        rust_toolchain.release_key(pin.release)
        self.assertEqual(pin.profile, "minimal")
        self.assertTrue({"clippy", "rustfmt", "llvm-tools"} <= set(pin.components))

    def test_only_an_exact_release_on_one_line_of_its_own_is_a_pin(self) -> None:
        self.assertEqual(rust_toolchain.parse_pin(PIN).release, "1.97.1")
        for refused in (
            '[toolchain]\nchannel = "stable"\n',
            '[toolchain]\nchannel = "nightly-2026-09-01"\n',
            '[toolchain]\nchannel = "1.97"\n',
            '[toolchain]\nchannel="1.97.1"\n',
            '[toolchain]\nchannel = "1.97.1"\npath = "/opt/rust"\n',
            '[toolchain]\nchannel = "1.97.1"\nprofile = "everything"\n',
            '[toolchain]\nchannel = "1.97.1"\ncomponents = ["clippy", "clippy"]\n',
            '[toolchain]\nchannel = "1.97.1"\n[other]\nchannel = "1.98.0"\n',
            'channel = "1.97.1"\n',
            "not toml at all [",
        ):
            with self.subTest(refused=refused), self.assertRaises(rust_toolchain.PinError):
                rust_toolchain.parse_pin(refused)

    def test_the_wrapper_reads_the_release_the_reader_does_and_refuses_what_it_refuses(self) -> None:
        from test_dependency_security import write_attempt_project

        root = temp_dir(self)
        write_attempt_project(root)
        current_release = rust_toolchain.read_pin(ROOT).release
        installed = rust_toolchain.installed_targets(current_release)
        self.assertTrue(installed, f"expected at least one installed target for Rust {current_release}")
        host_target = sorted(installed)[0]
        cases = [
            (current_release, PIN.replace('"1.97.1"', f'"{current_release}"')),
            (
                current_release,
                PIN.replace('"1.97.1"', f'"{current_release}"')
                + f'targets = ["{host_target}"]\n',
            ),
            (None, None),
            ("stable", PIN.replace('"1.97.1"', '"stable"')),
            ("1.97", PIN.replace('"1.97.1"', '"1.97"')),
            ("1.97.1-beta.2", PIN.replace('"1.97.1"', '"1.97.1-beta.2"')),
        ]
        for text, pin in cases:
            with self.subTest(text=text, pin=pin):
                if pin is None:
                    (root / rust_toolchain.PIN_FILE).unlink(missing_ok=True)
                else:
                    write_file(root / rust_toolchain.PIN_FILE, pin)
                completed = fixture_run(
                    [os.fspath(root / "scripts/cargo.sh"), "version"],
                    capture_output=True, text=True, check=False, timeout=120,
                )
                refused = "names no exact Rust release" in completed.stderr
                try:
                    accepted = pin is not None and rust_toolchain.parse_pin(pin) is not None
                except rust_toolchain.PinError:
                    accepted = False
                self.assertEqual(refused, not accepted, completed.stderr)
                if accepted:
                    self.assertEqual(completed.returncode, 0, completed.stderr)
                    self.assertTrue(completed.stdout.startswith(f"cargo {text} "), completed.stdout)

        # A valid pinned target absent from the host toolchain must be refused with the repair command.
        write_file(
            root / rust_toolchain.PIN_FILE,
            PIN.replace('"1.97.1"', f'"{current_release}"')
            + 'targets = ["nonexistent-unknown-none"]\n',
        )
        missing = fixture_run(
            [os.fspath(root / "scripts/cargo.sh"), "version"],
            capture_output=True, text=True, check=False, timeout=120,
        )
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("missing pinned target nonexistent-unknown-none", missing.stderr)
        self.assertIn("scripts/cargo.sh install-toolchain", missing.stderr)

    def test_optional_targets_are_parsed_validated_and_preserved(self) -> None:
        omitted = rust_toolchain.parse_pin(PIN)
        self.assertEqual(omitted.targets, ())
        self.assertEqual(
            omitted,
            rust_toolchain.Pin("1.97.1", "minimal", ("clippy", "rustfmt", "llvm-tools")),
        )
        self.assertEqual(rust_toolchain.parse_pin(PIN + "targets = []\n").targets, ())

        single = rust_toolchain.parse_pin(PIN + 'targets = ["wasm32-unknown-unknown"]\n')
        self.assertEqual(single.targets, ("wasm32-unknown-unknown",))

        pin_with_targets = PIN + 'targets = ["wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"]\n'
        multi = rust_toolchain.parse_pin(pin_with_targets)
        self.assertEqual(multi.targets, ("wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"))

        max_target = "a" * 64
        self.assertEqual(
            rust_toolchain.parse_pin(f'[toolchain]\nchannel = "1.97.1"\ntargets = ["{max_target}"]\n').targets,
            (max_target,),
        )

        for refused in (
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["wasm32-unknown-unknown", "wasm32-unknown-unknown"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = [""]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["-wasm32-unknown-unknown"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["_wasm32-unknown-unknown"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["Wasm32-unknown-unknown"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["wasm32.unknown"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["wasm32/unknown"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["wasm32 unknown"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["all"]\n',
            f'[toolchain]\nchannel = "1.97.1"\ntargets = ["{"a" * 65}"]\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = "wasm32-unknown-unknown"\n',
            '[toolchain]\nchannel = "1.97.1"\ntargets = [7]\n',
        ):
            with self.subTest(refused=refused), self.assertRaises(rust_toolchain.PinError):
                rust_toolchain.parse_pin(refused)

        moved = rust_toolchain.with_release(pin_with_targets, "1.99.0")
        self.assertEqual(moved, pin_with_targets.replace('"1.97.1"', '"1.99.0"'))
        self.assertEqual(rust_toolchain.parse_pin(moved).targets,
                         ("wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"))

        root = temp_dir(self)
        write_file(root / rust_toolchain.PIN_FILE, pin_with_targets)
        rust_toolchain.write_release(root, "1.100.0")
        reloaded = rust_toolchain.read_pin(root)
        self.assertEqual(reloaded.release, "1.100.0")
        self.assertEqual(reloaded.targets, ("wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"))

    def test_moving_the_pin_changes_its_channel_line_and_nothing_else(self) -> None:
        moved = rust_toolchain.with_release(PIN, "1.99.0")
        self.assertEqual(moved, PIN.replace('"1.97.1"', '"1.99.0"'))
        with self.assertRaises(rust_toolchain.PinError):
            rust_toolchain.with_release(PIN, "stable")
        root = temp_dir(self)
        write_file(root / rust_toolchain.PIN_FILE, PIN)
        rust_toolchain.write_release(root, "1.100.0")
        self.assertEqual(rust_toolchain.read_pin(root).release, "1.100.0")
        self.assertIn("# A comment the pin keeps.", (root / rust_toolchain.PIN_FILE).read_text())

    def test_a_checkout_from_before_the_pin_built_with_stable(self) -> None:
        root = temp_dir(self)
        self.assertEqual(rust_toolchain.checkout_toolchain(root), rust_toolchain.LEGACY_TOOLCHAIN)
        write_file(root / rust_toolchain.PIN_FILE, PIN)
        self.assertEqual(rust_toolchain.checkout_toolchain(root), "1.97.1")
        write_file(root / rust_toolchain.PIN_FILE, '[toolchain]\nchannel = "stable"\n')
        with self.assertRaises(rust_toolchain.PinError):
            rust_toolchain.checkout_toolchain(root)

    def test_releases_compare_by_number(self) -> None:
        self.assertLess(rust_toolchain.release_key("1.99.0"), rust_toolchain.release_key("1.100.0"))
        self.assertEqual(rust_toolchain.releases_to_remove(["1.95.0", "1.96.2", "1.97.1", "1.99.0"], "1.97.1"),
                         ["1.95.0", "1.96.2"])


class SelectorTests(unittest.TestCase):

    SHIPPED = rust_toolchain.parse_selector(rust_toolchain.SELECTOR_FILE.read_text(encoding="utf-8"))

    @staticmethod
    def verify(facts):
        def walk(paths, *, label, absent):
            [path] = paths
            fact = facts.get(path, "absent")
            if fact == "absent":
                raise private_pulse_server.ExecutableAbsent(f"{absent}: {path}")
            if fact == "unsafe":
                raise ValueError(f"unsafe {label} path: {path}")
            return path
        return walk

    def test_the_list_is_rustup_then_rustup_init_named_rustup(self) -> None:
        self.assertEqual(self.SHIPPED, (rust_toolchain.Candidate("/usr/bin/rustup"),
                                        rust_toolchain.Candidate("/usr/bin/rustup-init", "rustup")))
        self.assertEqual(rust_toolchain.selector_document(),
                         json.loads(rust_toolchain.SELECTOR_FILE.read_text(encoding="utf-8")))

    def test_a_candidate_that_would_not_run_as_rustup_is_refused(self) -> None:
        for candidates in ([{"path": "/usr/bin/rustup-init"}],
                           [{"path": "/usr/bin/rustup-init", "argv0": "rustup-init"}],
                           [{"path": "/usr/bin/../bin/rustup"}], [{"path": "rustup"}], [],
                           [{"path": "/usr/bin/rustup", "shell": "/bin/sh"}]):
            with self.subTest(candidates=candidates), self.assertRaises(rust_toolchain.SelectorUnavailable):
                rust_toolchain.parse_selector(json.dumps({"schema": 1, "candidates": candidates}))

    def test_the_first_present_candidate_is_selected_in_order(self) -> None:
        everything = {"/usr/bin/rustup": "ok", "/usr/bin/rustup-init": "ok", "/usr/bin/bash": "ok"}
        ubuntu = rust_toolchain.select(self.SHIPPED, verify=self.verify(everything))
        self.assertEqual(ubuntu.command("run", "1.97.1", "cargo"), ["/usr/bin/rustup", "run", "1.97.1", "cargo"])
        fedora = rust_toolchain.select(self.SHIPPED, verify=self.verify(
            {"/usr/bin/rustup-init": "ok", "/usr/bin/bash": "ok"}))
        self.assertEqual(fedora.command("run", "1.97.1", "cargo"),
                         ["/usr/bin/bash", "-p", "-c", rust_toolchain.ARGV0_SCRIPT, "rustup",
                          "/usr/bin/rustup-init", "run", "1.97.1", "cargo"])
        self.assertEqual(fedora.lines(), "/usr/bin/rustup-init\nrustup\n/usr/bin/bash\n"
                         + rust_toolchain.ARGV0_SCRIPT + "\n")
        self.assertEqual(ubuntu.lines(), "/usr/bin/rustup\n\n\n\n")
        with self.assertRaises(rust_toolchain.SelectorAbsent):
            rust_toolchain.select(self.SHIPPED, verify=self.verify({}))
        with self.assertRaisesRegex(rust_toolchain.SelectorUnavailable, "must run as rustup"):
            rust_toolchain.select(self.SHIPPED, verify=self.verify({"/usr/bin/rustup-init": "ok"}))

    def test_an_unsafe_candidate_refuses_rather_than_give_way(self) -> None:
        for facts in ({"/usr/bin/rustup": "unsafe", "/usr/bin/rustup-init": "ok", "/usr/bin/bash": "ok"},
                      {"/usr/bin/rustup-init": "ok", "/usr/bin/bash": "unsafe"}):
            with self.subTest(facts=facts), self.assertRaisesRegex(rust_toolchain.SelectorUnavailable, "unsafe") \
                    as refused:
                rust_toolchain.select(self.SHIPPED, verify=self.verify(facts))
            self.assertNotIsInstance(refused.exception, rust_toolchain.SelectorAbsent)

    def test_account_owned_and_group_writable_candidates_fail_the_protected_walk(self) -> None:
        program = write_script(temp_dir(self) / "rustup", "#!/bin/sh\n")
        real = Path.lstat
        facts = {}

        def metadata(path):
            # Every directory above the fixture is root's and protected,
            # so only the candidate itself decides the verdict.
            entry = real(path)
            uid, extra = facts.get("owner", 0), facts.get("mode", 0) if path == program else 0
            return SimpleNamespace(st_uid=uid if path == program else 0,
                                   st_mode=(entry.st_mode & ~0o022) | extra)

        candidates = (rust_toolchain.Candidate(str(program)),)
        with mock.patch.object(Path, "lstat", metadata):
            self.assertEqual(rust_toolchain.select(candidates).path, str(program))
            for case in ({"owner": os.getuid() or 1000}, {"mode": 0o020}, {"mode": 0o002}):
                facts.clear()
                facts.update(case)
                with self.subTest(case=case), self.assertRaisesRegex(rust_toolchain.SelectorUnavailable,
                                                                     "unsafe Rust toolchain selector path"):
                    rust_toolchain.select(candidates)

    def test_a_multi_call_selector_runs_only_under_the_name_rustup(self) -> None:
        # Python reports the argv[0] it was started with, as rustup-init
        # dispatches on it: the selected program never sees its own name.
        selector = rust_toolchain.Selector("/usr/bin/python3", "rustup", "/usr/bin/bash")
        completed = subprocess.run(selector.command("-I", "-c", "import sys; print(sys.orig_argv[0])"),
                                   capture_output=True, text=True, check=True, env={"BASH_ENV": "/nonexistent"})
        self.assertEqual(completed.stdout, "rustup\n")
        for candidate in self.SHIPPED:
            command = rust_toolchain.select((candidate,), verify=self.verify(
                {candidate.path: "ok", "/usr/bin/bash": "ok"})).command("run")
            name = command[4] if candidate.argv0 else command[0]
            self.assertEqual(Path(name).name, "rustup", candidate)
            self.assertNotIn("rustup-init", Path(name).name)

    def test_a_multi_call_selector_run_prepends_the_toolchains_bin_directory(self) -> None:
        temporary = temp_dir(self)
        toolchain_bin = temporary / "toolchains/1.97.1-x86_64-unknown-linux-gnu/bin"
        fake = write_script(
            temporary / "rustup-init",
            "#!/usr/bin/python3\n"
            "import os, sys\n"
            "if sys.argv[1:] == ['which', '--toolchain', '1.97.1', 'rustc']:\n"
            "    assert os.environ.get('RUSTUP_AUTO_INSTALL') == '0'\n"
            f"    print({str(toolchain_bin / 'rustc')!r})\n"
            "elif sys.argv[1:3] == ['which', '--toolchain']:\n"
            "    raise SystemExit(1)\n"
            "else:\n"
            "    print(' '.join(sys.argv[1:]))\n"
            "    print(os.environ.get('PATH', ''))\n",
        )
        selector = rust_toolchain.Selector(str(fake), "rustup", "/usr/bin/bash")
        self.assertNotIn("\n", rust_toolchain.ARGV0_SCRIPT)
        base_env = {"PATH": "/usr/bin:/bin", "BASH_ENV": "/nonexistent"}

        def run_selector(*args: str, path: str | None = None) -> list[str]:
            env = base_env if path is None else {**base_env, "PATH": path}
            return subprocess.run(selector.command(*args), capture_output=True, text=True, check=True, env=env).stdout.splitlines()

        expected_path = f"{toolchain_bin}:/usr/bin:/bin"
        self.assertEqual(run_selector("run", "1.97.1", "cargo", "build"), ["run 1.97.1 cargo build", expected_path])
        self.assertEqual(run_selector("run", "1.97.1", "cargo", "build", path=expected_path),
                         ["run 1.97.1 cargo build", expected_path])
        for args in (("toolchain", "list"), ("run", "1.99.9", "cargo")):
            self.assertEqual(run_selector(*args), [" ".join(args), "/usr/bin:/bin"])


class RunPathTests(unittest.TestCase):
    def test_only_a_multi_call_selector_puts_the_toolchain_bin_first(self) -> None:
        bin_directory = "/home/a/.rustup/toolchains/1.99.0-x86_64-unknown-linux-gnu/bin"
        own_name = rust_toolchain.Selector("/usr/bin/rustup")
        multi_call = rust_toolchain.Selector("/usr/bin/rustup-init", "rustup", "/usr/bin/bash")
        self.assertEqual(rust_toolchain.run_path(bin_directory, "/usr/bin:/bin", own_name), "/usr/bin:/bin")
        self.assertEqual(rust_toolchain.run_path(bin_directory, "/usr/bin:/bin", multi_call),
                         bin_directory + ":/usr/bin:/bin")
        with mock.patch.object(rust_toolchain, "select", return_value=multi_call):
            self.assertEqual(rust_toolchain.run_path(Path(bin_directory)), bin_directory + ":" + rust_toolchain.PATH)


class StagedTargetTests(unittest.TestCase):
    """A staged target is installed beside the pin's own and asked for by nothing else."""

    def setUp(self) -> None:
        stage(self, STAGED, "wasm32-unknown-unknown")
        self.pin = rust_toolchain.parse_pin(PIN + 'targets = ["wasm32-unknown-unknown"]\n')

    def prepare(self, installed, *, fails=()):
        """Runs a launch's preparation over a store holding the release and `installed`."""

        store, commands = set(installed), []

        def run(step, command):
            commands.append(command)
            added = command[command.index("--toolchain") + 2:] if "target" in command else []
            if set(fails) & set(command):
                raise rust_toolchain.ToolchainError(f"rustup failed while {step}")
            store.update(added)

        with patch_attrs(
            rust_toolchain,
            has_rustup_store=mock.Mock(return_value=True),
            installed_release=mock.Mock(return_value=self.pin.release),
            installed_targets=mock.Mock(side_effect=lambda *a: frozenset(store)),
        ), capture_streams() as (_, stderr):
            rust_toolchain.prepare_for_launch(self.pin, {}, run)
        return commands, stderr.getvalue()

    def test_the_shipped_stage_names_only_targets_a_pin_could_name(self) -> None:
        for target in SHIPPED_STAGE:
            self.assertRegex(target, rust_toolchain.TARGET)
            self.assertNotEqual(target, "all")

    def test_each_desired_target_is_named_once_with_the_pins_first(self) -> None:
        self.assertEqual(rust_toolchain.desired_targets(self.pin), ("wasm32-unknown-unknown", STAGED))
        stage(self)
        self.assertEqual(rust_toolchain.desired_targets(self.pin), self.pin.targets)
        self.assertEqual(rust_toolchain.staged_pin(self.pin), self.pin)

    def test_a_missing_staged_target_is_no_problem_of_the_pin(self) -> None:
        with patch_attrs(
            rust_toolchain,
            has_rustup_store=mock.Mock(return_value=True),
            installed_release=mock.Mock(return_value=self.pin.release),
            installed_targets=mock.Mock(return_value=frozenset({"wasm32-unknown-unknown"})),
        ):
            self.assertTrue(rust_toolchain.pin_complete(self.pin, {}))
            self.assertFalse(rust_toolchain.pin_complete(rust_toolchain.staged_pin(self.pin), {}))

    def test_cargo_sh_is_told_only_the_pins_own_targets(self) -> None:
        root = temp_dir(self)
        write_file(root / rust_toolchain.PIN_FILE, PIN)
        with redirect_stdout(io.StringIO()) as said:
            self.assertEqual(rust_toolchain.main(["targets", "--root", str(root)]), 0)
        self.assertEqual(said.getvalue(), "")

    def test_preparing_a_toolchain_installs_and_rechecks_the_staged_targets(self) -> None:
        run = mock.Mock()
        with patch_attrs(
            rust_toolchain,
            installed_release=mock.Mock(side_effect=[None, "1.99.0"]),
            installed_targets=mock.Mock(return_value=frozenset({"wasm32-unknown-unknown"})),
        ), self.assertRaisesRegex(rust_toolchain.ToolchainError, STAGED):
            rust_toolchain.prepare_toolchain(self.pin, "1.99.0", {}, run)
        [call] = run.call_args_list
        self.assertEqual(call.args[1], rust_toolchain.install_command(rust_toolchain.staged_pin(self.pin), "1.99.0"))
        self.assertEqual(call.args[1][-4:], ["--target", "wasm32-unknown-unknown", "--target", STAGED])

    def test_a_launch_adds_the_staged_targets_after_the_pin(self) -> None:
        commands, _ = self.prepare(())
        target_add = rust_toolchain.rustup_command("target", "add", "--toolchain", self.pin.release)
        self.assertEqual(commands[1:], [[*target_add, "wasm32-unknown-unknown"], [*target_add, STAGED]])

    def test_only_a_staged_target_may_fail_a_launchs_preparation(self) -> None:
        _, said = self.prepare(("wasm32-unknown-unknown",), fails=(STAGED,))
        self.assertIn(f"adding {STAGED}", said)
        for needed in ("clippy", "wasm32-unknown-unknown"):
            with self.subTest(needed=needed), self.assertRaises(rust_toolchain.ToolchainError):
                self.prepare((), fails=(needed,))


class RustupTests(unittest.TestCase):
    def setUp(self) -> None:
        stage(self)

    def test_an_install_names_the_release_and_everything_the_pin_declares(self) -> None:
        command = rust_toolchain.install_command(rust_toolchain.parse_pin(PIN), "1.99.0")
        self.assertEqual(
            command,
            rust_toolchain.rustup_command("toolchain", "install", "1.99.0", "--profile", "minimal",
                                          "--no-self-update", "--component", "clippy", "--component", "rustfmt",
                                          "--component", "llvm-tools"),
        )
        self.assertNotIn("--target", command)

        pin_with_targets = rust_toolchain.parse_pin(
            PIN + 'targets = ["wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"]\n'
        )
        self.assertEqual(
            rust_toolchain.install_command(pin_with_targets, "1.99.0"),
            rust_toolchain.rustup_command("toolchain", "install", "1.99.0", "--profile", "minimal",
                                          "--no-self-update", "--component", "clippy", "--component", "rustfmt",
                                          "--component", "llvm-tools", "--target", "wasm32-unknown-unknown",
                                          "--target", "x86_64-unknown-linux-gnu"),
        )

    def test_an_installed_compiler_still_gets_every_component_and_is_rechecked(self) -> None:
        pin = rust_toolchain.parse_pin(PIN)
        command = rust_toolchain.rustup_command("component", "add", "--toolchain", pin.release, *pin.components)
        for after in (pin.release, None, "1.99.0"):
            with self.subTest(after=after), mock.patch.object(
                    rust_toolchain, "installed_release", side_effect=[pin.release, after]) as probe:
                run = mock.Mock()
                if after == pin.release:
                    rust_toolchain.prepare_toolchain(pin, pin.release, {}, run)
                else:
                    with self.assertRaises(rust_toolchain.ToolchainError):
                        rust_toolchain.prepare_toolchain(pin, pin.release, {}, run)
                self.assertEqual([call.args[1] for call in run.call_args_list], [command])
                self.assertEqual(probe.call_count, 2)

    def test_an_installed_compiler_also_gets_every_pinned_target(self) -> None:
        pin = rust_toolchain.parse_pin(
            PIN + 'targets = ["wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"]\n'
        )
        expected_commands = [
            rust_toolchain.rustup_command("component", "add", "--toolchain", pin.release, *pin.components),
            rust_toolchain.rustup_command("target", "add", "--toolchain", pin.release, *pin.targets),
        ]
        with mock.patch.object(rust_toolchain, "installed_release", side_effect=[pin.release, pin.release]), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  return_value=frozenset(pin.targets)):
            run = mock.Mock()
            rust_toolchain.prepare_toolchain(pin, pin.release, {}, run)
        self.assertEqual([call.args[1] for call in run.call_args_list], expected_commands)

        # Still missing a pinned target after preparing fails explicitly.
        with mock.patch.object(rust_toolchain, "installed_release", side_effect=[pin.release, pin.release]), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  return_value=frozenset({"x86_64-unknown-linux-gnu"})):
            with self.assertRaisesRegex(rust_toolchain.ToolchainError, "wasm32-unknown-unknown"):
                rust_toolchain.prepare_toolchain(pin, pin.release, {}, mock.Mock())

        targets_only = rust_toolchain.parse_pin(
            '[toolchain]\nchannel = "1.97.1"\ntargets = ["wasm32-unknown-unknown"]\n'
        )
        with mock.patch.object(rust_toolchain, "installed_release", side_effect=["1.97.1", "1.97.1"]), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  return_value=frozenset({"wasm32-unknown-unknown"})):
            run = mock.Mock()
            rust_toolchain.prepare_toolchain(targets_only, "1.97.1", {}, run)
        self.assertEqual(
            [call.args[1] for call in run.call_args_list],
            [rust_toolchain.rustup_command("target", "add", "--toolchain", "1.97.1", "wasm32-unknown-unknown")],
        )

        with mock.patch.object(rust_toolchain, "installed_release", side_effect=[None, pin.release]), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  return_value=frozenset(pin.targets)):
            run = mock.Mock()
            rust_toolchain.prepare_toolchain(pin, pin.release, {}, run)
        self.assertEqual(
            [call.args[1] for call in run.call_args_list],
            [rust_toolchain.install_command(pin, pin.release)],
        )

    def test_readiness_checks_verify_pinned_targets_without_mutating_missing_stores(self) -> None:
        empty_home = temp_dir(self)
        env_without_store = rust_toolchain.rustup_environment(empty_home)
        pin_with_target = rust_toolchain.parse_pin(PIN + 'targets = ["wasm32-unknown-unknown"]\n')
        pin_without_target = rust_toolchain.parse_pin(PIN)

        with mock.patch.object(rust_toolchain.subprocess, "run",
                               side_effect=AssertionError("must not invoke rustup without settings.toml")):
            self.assertIsNone(rust_toolchain.installed_targets("1.97.1", env_without_store))
            self.assertEqual(
                rust_toolchain.missing_targets(pin_with_target, env_without_store),
                ("wasm32-unknown-unknown",),
            )
            self.assertEqual(rust_toolchain.missing_targets(pin_without_target, env_without_store), ())
            self.assertFalse(rust_toolchain.pin_complete(pin_with_target, env_without_store))
            self.assertIn("1.97.1", rust_toolchain.pin_problem(pin_with_target, env_without_store))
        self.assertFalse((empty_home / ".rustup").exists())

        write_file(empty_home / ".rustup/settings.toml", 'version = "12"\n')
        with mock.patch.object(rust_toolchain, "installed_release", return_value="1.97.1"), \
                mock.patch.object(rust_toolchain.subprocess, "run", return_value=subprocess.CompletedProcess(
                    [], 0, stdout="x86_64-unknown-linux-gnu\n", stderr="")) as run:
            self.assertEqual(
                rust_toolchain.missing_targets(pin_with_target, env_without_store),
                ("wasm32-unknown-unknown",),
            )
            self.assertFalse(rust_toolchain.pin_complete(pin_with_target, env_without_store))
            self.assertIn("wasm32-unknown-unknown",
                          rust_toolchain.pin_problem(pin_with_target, env_without_store))
            self.assertEqual(
                run.call_args.args[0],
                rust_toolchain.rustup_command("target", "list", "--installed", "--toolchain", "1.97.1"),
            )
            self.assertEqual(run.call_args.kwargs["env"]["RUSTUP_AUTO_INSTALL"], "0")

        with mock.patch.object(rust_toolchain, "installed_release", return_value="1.97.1"), \
                mock.patch.object(rust_toolchain.subprocess, "run", return_value=subprocess.CompletedProcess(
                    [], 0, stdout="x86_64-unknown-linux-gnu\nwasm32-unknown-unknown\n", stderr="")):
            self.assertEqual(rust_toolchain.missing_targets(pin_with_target, env_without_store), ())
            self.assertTrue(rust_toolchain.pin_complete(pin_with_target, env_without_store))
            self.assertIsNone(rust_toolchain.pin_problem(pin_with_target, env_without_store))

        with mock.patch.object(rust_toolchain, "installed_release", return_value="1.97.1"), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  side_effect=AssertionError("empty targets needs no target probe")):
            self.assertTrue(rust_toolchain.pin_complete(pin_without_target, env_without_store))

        checkout = temp_dir(self)
        write_file(checkout / rust_toolchain.PIN_FILE,
                   PIN + 'targets = ["wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"]\n')
        with capture_streams() as (stdout, stderr):
            self.assertEqual(rust_toolchain.main(["targets", "--root", str(checkout)]), 0)
        self.assertEqual(stdout.getvalue().splitlines(),
                         ["wasm32-unknown-unknown", "x86_64-unknown-linux-gnu"])
        self.assertEqual(stderr.getvalue(), "")

        with mock.patch.object(rust_toolchain, "pin_problem", return_value="Rust 1.97.1 is missing pinned target(s) wasm32-unknown-unknown"), \
                capture_streams() as (_, stderr):
            self.assertEqual(rust_toolchain.main(["check", "--root", str(checkout)]), 1)
        self.assertIn("wasm32-unknown-unknown", stderr.getvalue())
        with mock.patch.object(rust_toolchain, "pin_problem", return_value=None):
            self.assertEqual(rust_toolchain.main(["check", "--root", str(checkout)]), 0)

    def test_install_treats_component_failure_as_setup_failure(self) -> None:
        with patch_attrs(
            rust_toolchain,
            read_pin=mock.Mock(return_value=rust_toolchain.parse_pin(PIN)),
            rustup_environment=mock.Mock(return_value={}),
            installed_release=mock.Mock(return_value="1.97.1"),
        ), mock.patch.object(rust_toolchain.subprocess, "run", return_value=mock.Mock(returncode=1)):
            with self.assertRaisesRegex(rust_toolchain.ToolchainError, "components"):
                rust_toolchain.install(ROOT)

    def test_install_treats_target_failure_as_setup_failure(self) -> None:
        pin = rust_toolchain.parse_pin(PIN + 'targets = ["wasm32-unknown-unknown"]\n')
        with patch_attrs(
            rust_toolchain,
            read_pin=mock.Mock(return_value=pin),
            rustup_environment=mock.Mock(return_value={}),
            installed_release=mock.Mock(return_value="1.97.1"),
        ), mock.patch.object(
            rust_toolchain.subprocess,
            "run",
            side_effect=[mock.Mock(returncode=0), mock.Mock(returncode=1)],
        ):
            with self.assertRaisesRegex(rust_toolchain.ToolchainError, "targets"):
                rust_toolchain.install(ROOT)

    def test_only_exact_releases_are_listed_for_removal(self) -> None:
        listing = ("stable-x86_64-unknown-linux-gnu (default)\nnightly-x86_64-unknown-linux-gnu\n"
                   "1.97.1-x86_64-unknown-linux-gnu\n1.95.0-x86_64-unknown-linux-gnu (active)\n"
                   "my-custom-toolchain\n")
        with mock.patch.object(rust_toolchain.subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 0, stdout=listing, stderr="")):
            self.assertEqual(rust_toolchain.installed_releases({}), ["1.95.0", "1.97.1"])

    def test_asking_for_a_version_never_installs_one(self) -> None:
        with mock.patch.object(rust_toolchain.subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 0, stdout="rustc 1.97.1 (8bab26f4f 2026-07-14)\n", stderr="")) as run:
            self.assertEqual(rust_toolchain.installed_release("1.97.1", {"HOME": "/home/a"}), "1.97.1")
        self.assertEqual(run.call_args.args[0], rust_toolchain.rustup_command("run", "1.97.1", "rustc", "--version"))
        self.assertEqual(run.call_args.kwargs["env"]["RUSTUP_AUTO_INSTALL"], "0")
        self.assertEqual(run.call_args.kwargs["cwd"], "/")
        with mock.patch.object(rust_toolchain.subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 1, stdout="", stderr="toolchain '1.99.0' is not installed")):
            self.assertIsNone(rust_toolchain.installed_release("1.99.0", {}))


class ScanTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = temp_dir(self)
        self.root = self.directory / "checkout"
        write_file(self.root / rust_toolchain.PIN_FILE, PIN)
        self.home = self.directory / "home"
        write_file(self.home / ".rustup/settings.toml", 'version = "12"\n')
        self.notification = self.home / ".local/state/seeddesk/rust-toolchain-upgrade.json"
        self.record = self.home / ".local/state/seeddesk/rust-stable-release.json"

    def scan(self, now: int, fetch) -> dict:
        with mock.patch.object(rust_toolchain, "has_toolchain_store",
                               side_effect=lambda home: (home / ".rustup/settings.toml").is_file()):
            rust_toolchain.scan(self.root, self.notification, self.record, now=now, home=self.home, fetch=fetch)
        return read_json(self.notification)

    def test_the_manifest_names_the_rust_package_release(self) -> None:
        self.assertEqual(rust_toolchain.published_release(MANIFEST), "1.99.0")
        self.assertIsNone(rust_toolchain.published_release("[pkg.cargo]\nversion = \"0.100.0 (x)\"\n"))

    def test_a_newer_release_is_offered_with_the_chat_that_moves_to_it(self) -> None:
        document = self.scan(1_000_000, lambda: "1.99.0")
        self.assertEqual(document["schema"], 1)
        self.assertEqual(document["root"], os.fspath(self.root))
        notice = document["notice"]
        self.assertEqual((notice["key"], notice["release"], notice["pinned"]), ("1.99.0", "1.99.0", "1.97.1"))
        self.assertEqual(notice["title"], "Rust 1.99.0 is out; SeedDesk builds with 1.97.1")
        self.assertIn("Move SeedDesk to Rust 1.99.0", notice["opening"])
        self.assertIn("installs Rust 1.99.0 beside Rust 1.97.1", notice["opening"])

    def test_a_pin_at_or_past_the_release_offers_nothing(self) -> None:
        self.assertIsNone(self.scan(1_000_000, lambda: "1.97.1")["notice"])
        self.record.unlink()
        self.assertIsNone(self.scan(1_000_000, lambda: "1.96.0")["notice"])

    def test_the_server_is_asked_hours_apart_and_offline_keeps_the_last_answer(self) -> None:
        asks = []

        def answer(release):
            def fetch():
                asks.append(release)
                if release is None:
                    raise rust_toolchain.ToolchainError("offline")
                return release
            return fetch

        start = 1_000_000
        self.assertEqual(self.scan(start, answer("1.99.0"))["notice"]["key"], "1.99.0")
        self.scan(start + rust_toolchain.RELEASE_REFRESH_SECONDS - 1, answer("1.100.0"))
        self.assertEqual(asks, ["1.99.0"], "an answer stands for hours")
        later = start + rust_toolchain.RELEASE_REFRESH_SECONDS
        with capture_streams():
            self.assertEqual(self.scan(later, answer(None))["notice"]["key"], "1.99.0",
                             "offline, the last answer stands")
        self.scan(later + rust_toolchain.RELEASE_RETRY_SECONDS - 1, answer("1.100.0"))
        self.assertEqual(asks, ["1.99.0", None], "a failed ask is retried an hour later, not sooner")
        self.assertEqual(self.scan(later + rust_toolchain.RELEASE_RETRY_SECONDS, answer("1.100.0"))
                         ["notice"]["key"], "1.100.0")

    def test_a_machine_without_a_toolchain_store_asks_nobody_and_shows_nothing(self) -> None:
        (self.home / ".rustup/settings.toml").unlink()

        def fetch():
            raise AssertionError("a machine that does not develop SeedDesk asks nothing")

        document = self.scan(1_000_000, fetch)
        self.assertIsNone(document["notice"])
        self.assertEqual(document["checked_unix"], 1_000_000, "nothing to ask is a current answer")
        self.assertFalse(self.record.exists())

    def test_the_notice_says_when_the_server_last_answered(self) -> None:
        def offline():
            raise rust_toolchain.ToolchainError("offline")

        start = 1_000_000
        with capture_streams():
            self.assertIsNone(self.scan(start, offline)["checked_unix"], "it never has")
        answered = start + rust_toolchain.RELEASE_RETRY_SECONDS
        self.assertEqual(self.scan(answered, lambda: "1.99.0")["checked_unix"], answered)
        self.assertEqual(self.scan(answered + 60, lambda: "1.100.0")["checked_unix"], answered,
                         "an answer that still stands is not asked again")
        with capture_streams():
            document = self.scan(answered + rust_toolchain.RELEASE_REFRESH_SECONDS, offline)
        self.assertEqual(document["checked_unix"], answered,
                         "a failed ask keeps when the server last answered")
        self.assertEqual(document["notice"]["key"], "1.99.0")
        self.assertEqual(rust_toolchain.read_record(self.record).checked, answered)

    def test_a_record_from_before_it_kept_the_answer_time_still_reads(self) -> None:
        for answered, checked in ((True, 5), (False, None)):
            write_json(self.record, {"schema": 1, "asked": 5, "answered": answered, "published": "1.99.0"})
            self.assertEqual(rust_toolchain.read_record(self.record),
                             rust_toolchain.Record(asked=5, answered=answered, published="1.99.0",
                                                   checked=checked))

    def test_an_unusable_record_reads_as_never_asked(self) -> None:
        for text in ("", "{", '{"schema": 2, "asked": 1, "answered": true, "published": null}',
                     '{"schema": 1, "asked": 1, "answered": true, "published": "stable"}',
                     '{"schema": 1, "asked": 1, "answered": true, "published": null, "checked": "1"}',
                     '{"schema": 1, "asked": 1, "answered": true, "published": null, "later": 1}'):
            write_file(self.record, text)
            self.assertEqual(rust_toolchain.read_record(self.record), rust_toolchain.Record())


class UpgradeProgramTests(unittest.TestCase):
    def setUp(self) -> None:
        stage(self)
        self.directory = temp_dir(self)
        self.repo = FixtureRepo(
            self.directory / "checkout",
            user_name="Fixture",
            user_email="fixture@example.invalid",
            files={rust_toolchain.PIN_FILE: PIN, "lib.rs": "pub fn f() {}\n"},
            commit_message="base",
        )
        self.root = self.repo.root
        self.log = Log(self.directory / "upgrade.log")
        self.addCleanup(self.log.close)
        self.commands: list[list[str]] = []

    def git(self, *arguments: str) -> str:
        return self.repo.git(*arguments, strip=False)

    def perform(self, *, published="1.99.0", installed=(None, "1.99.0"), gate=None, fmt=None, defer_gate=False):
        progress = rust_toolchain_upgrade_turn.Progress()
        answers = list(installed)

        def record(log, step, command, **kwargs):
            self.commands.append(command)
            if command == ["make", "fmt"]:
                if fmt is not None:
                    raise fmt
                write_file(self.root / "lib.rs", "pub fn f() {}\n// formatted\n")

        with patch_attrs(
            rust_toolchain,
            fetch_published=mock.Mock(return_value=published),
            installed_release=mock.Mock(side_effect=lambda *a: answers.pop(0)),
            installed_releases=mock.Mock(return_value=["1.95.0", "1.97.1", "1.99.0"]),
            rustup_environment=mock.Mock(return_value={"HOME": "/home/a"}),
        ), mock.patch.object(rust_toolchain_upgrade_turn, "run", side_effect=record), \
                mock.patch.object(rust_toolchain_upgrade_turn, "run_the_gate", side_effect=gate) as gated, \
                redirect_stdout(io.StringIO()):
            try:
                return rust_toolchain_upgrade_turn.perform(self.log, self.root, progress, gate=not defer_gate), progress, gated
            except TurnFailure as failure:
                return failure, progress, gated

    def test_a_newer_release_is_installed_pinned_formatted_committed_and_gated(self) -> None:
        result, progress, gated = self.perform()
        self.assertEqual(result["outcome"], "succeeded")
        self.assertFalse(result["nothing_to_do"])
        self.assertEqual(rust_toolchain.read_pin(self.root).release, "1.99.0")
        self.assertEqual(self.commands[0], rust_toolchain.install_command(rust_toolchain.parse_pin(PIN), "1.99.0"))
        self.assertIn(rust_toolchain.rustup_command("toolchain", "uninstall", "1.95.0"), self.commands)
        self.assertNotIn(rust_toolchain.rustup_command("toolchain", "uninstall", "1.97.1"), self.commands,
                         "the release the pin named before is kept for checkouts still on it")
        self.assertIn(["make", "fmt"], self.commands)
        self.assertEqual(self.git("status", "--porcelain"), "", "the pin and the formatting are committed")
        self.assertEqual(self.git("log", "-1", "--format=%s"), "Build SeedDesk with Rust 1.99.0\n")
        self.assertEqual(set(self.git("show", "--name-only", "--format=", "HEAD").split()),
                         {rust_toolchain.PIN_FILE, "lib.rs"})
        gated.assert_called_once()
        self.assertEqual(progress.commits, [self.git("rev-parse", "HEAD").strip()])
        self.assertIn("Removed Rust 1.95.0", result["summary"])

    def test_nothing_newer_changes_nothing_and_installs_nothing(self) -> None:
        head = self.git("rev-parse", "HEAD")
        result, _, gated = self.perform(published="1.97.1")
        self.assertTrue(result["nothing_to_do"])
        self.assertEqual(self.commands, [])
        gated.assert_not_called()
        self.assertEqual(self.git("rev-parse", "HEAD"), head)

    def test_the_combined_upgrade_can_defer_acceptance_until_dependencies_are_committed(self) -> None:
        result, progress, gated = self.perform(defer_gate=True)
        self.assertFalse(result["nothing_to_do"])
        self.assertTrue(progress.pin_moved)
        self.assertEqual(self.git("status", "--porcelain"), "")
        gated.assert_not_called()
        self.assertNotIn("gate passed", result["summary"])

    def test_a_failed_gate_after_the_pin_moved_is_handed_to_the_model(self) -> None:
        failure = TurnFailure("running the authoritative build and test gate", "make check",
                              "error: this lint is new")
        recorded: list[list[str]] = []
        real_run = scripted_turn_support.run

        def capture(log, step, command, **kwargs):
            recorded.append(list(command))
            return real_run(log, step, command, **kwargs)

        with mock.patch.object(scripted_turn_support, "run", side_effect=capture):
            result, progress, _ = self.perform(gate=failure)
        self.assertIs(result, failure)
        self.assertTrue(progress.pin_moved, "what is left is the model's work")
        self.assertIn("pins it instead of Rust 1.97.1", progress.document()["applied_summary"])
        self.assertEqual(len(progress.commits), 1)
        commit_commands = [cmd for cmd in recorded if "commit" in cmd]
        self.assertEqual(len(commit_commands), 1)
        self.assertEqual(commit_commands[0][:5], ["/usr/bin/git", *scripted_turn_support.GIT_DEFAULTS])

    def test_a_failed_install_changes_nothing_and_hands_nothing_over(self) -> None:
        head = self.git("rev-parse", "HEAD")
        result, progress, gated = self.perform(installed=(None, None))
        self.assertIsInstance(result, TurnFailure)
        self.assertFalse(progress.pin_moved, "nothing changed, so nothing is handed over")
        self.assertEqual(rust_toolchain.read_pin(self.root).release, "1.97.1")
        self.assertEqual(self.git("rev-parse", "HEAD"), head)
        self.assertEqual(self.git("status", "--porcelain"), "")
        gated.assert_not_called()

    def test_an_already_installed_release_is_not_downloaded_again(self) -> None:
        result, _, _ = self.perform(installed=("1.99.0", "1.99.0"))
        self.assertEqual(result["outcome"], "succeeded")
        self.assertEqual(self.commands[0], rust_toolchain.rustup_command("component", "add", "--toolchain",
                                                                          "1.99.0", "clippy", "rustfmt", "llvm-tools"))
        start = len(rust_toolchain.rustup_command())
        self.assertNotIn("install", [command[start + 1] for command in self.commands if len(command) > start + 1])

    def test_upgrade_updates_the_privileged_pin_through_its_process_interface(self) -> None:
        self.repo.commit_file("root/scripts/rust_toolchain.py", "# fixture process interface\n", "root script")
        root_script = self.root / "root/scripts/rust_toolchain.py"
        result, _, _ = self.perform()
        self.assertEqual(result["outcome"], "succeeded")
        expected = [
            "/usr/bin/python3", "-I", "-B", str(root_script), "set-release",
            "--root", str(self.root), "--release", "1.99.0",
        ]
        self.assertIn(expected, self.commands)


class HostPreparationTests(unittest.TestCase):

    def setUp(self) -> None:
        stage(self)
        self.root = temp_dir(self)
        write_file(self.root / rust_toolchain.PIN_FILE, PIN)
        self.servers = self.root / "gate-runner-servers.json"
        self.commands: list[list[str]] = []

    def prepare(self, *, published="1.99.0", installed=(None, "1.99.0"), outcomes=None) -> str:
        outcomes = outcomes or {}

        def record(command, **kwargs):
            self.commands.append(command)
            self.assertIs(kwargs["stdin"], subprocess.DEVNULL)
            self.assertIs(kwargs["stdout"], sys.stderr, "rustup's output is never the chat's voice")
            outcome = outcomes.get((command[-2], command[-1] == "true"), 0)
            if isinstance(outcome, Exception):
                raise outcome
            return subprocess.CompletedProcess(command, outcome)

        with patch_attrs(
            rust_toolchain,
            fetch_published=mock.Mock(return_value=published),
            installed_release=mock.Mock(side_effect=list(installed)),
            rustup_environment=mock.Mock(return_value={"HOME": "/home/a"}),
        ), mock.patch.object(rust_toolchain_hosts.subprocess, "run", side_effect=record), \
                redirect_stdout(io.StringIO()) as said:
            rust_toolchain_hosts.prepare(self.root, self.servers)
        return said.getvalue()

    def write_servers(self, *entries: dict) -> None:
        write_json(self.servers, {"schema": 1, "servers": list(entries)})

    def test_the_new_release_is_installed_here_and_on_every_enabled_server(self) -> None:
        self.write_servers({"alias": "builder"}, {"alias": "resting", "enabled": False})
        said = self.prepare()
        install = rust_toolchain.install_command(rust_toolchain.parse_pin(PIN), "1.99.0")
        self.assertEqual(self.commands[0], install)
        self.assertEqual(self.commands[1], [*rust_toolchain_hosts.SSH, "--", "builder", "true"])
        self.assertEqual(self.commands[2][:-1], [*rust_toolchain_hosts.SSH, "--", "builder"])
        self.assertEqual(
            self.commands[2][-1],
            rust_toolchain_hosts.server_command(*install) + " && " + rust_toolchain_hosts.server_command(
                *rust_toolchain.rustup_command("run", "1.99.0", "rustc", "--version")))
        self.assertIn('RUSTUP_HOME="$HOME/.rustup"', self.commands[2][-1])
        self.assertEqual(len(self.commands), 3, "a disabled server is never reached")
        self.assertIn("builder", said)
        self.assertNotIn("resting", said)
        self.assertEqual(rust_toolchain.read_pin(self.root).release, "1.97.1", "installing moves no pin")

    def test_without_a_newer_release_or_servers_nothing_is_reached(self) -> None:
        self.assertEqual(self.prepare(published="1.97.1"), "")
        self.assertEqual(self.commands, [])
        self.prepare()
        self.assertEqual(len(self.commands), 1)

    def test_pinned_targets_are_completed_here_and_on_servers_without_a_release_bump(self) -> None:
        pin_text = PIN + 'targets = ["wasm32-unknown-unknown"]\n'
        write_file(self.root / rust_toolchain.PIN_FILE, pin_text)
        self.write_servers({"alias": "builder"}, {"alias": "resting", "enabled": False})
        pin = rust_toolchain.parse_pin(pin_text)

        def record(command, **kwargs):
            self.commands.append(command)
            self.assertIs(kwargs["stdin"], subprocess.DEVNULL)
            self.assertIs(kwargs["stdout"], sys.stderr)
            return subprocess.CompletedProcess(command, 0)

        # Case 1: release already installed locally, pinned target missing locally; no newer upstream release.
        self.commands.clear()
        with patch_attrs(
            rust_toolchain,
            fetch_published=mock.Mock(return_value="1.97.1"),
            has_rustup_store=mock.Mock(return_value=True),
            installed_release=mock.Mock(return_value="1.97.1"),
            installed_targets=mock.Mock(side_effect=[
                frozenset({"x86_64-unknown-linux-gnu"}),
                frozenset({"x86_64-unknown-linux-gnu", "wasm32-unknown-unknown"}),
            ]),
            rustup_environment=mock.Mock(return_value={"HOME": "/home/a"}),
        ), mock.patch.object(rust_toolchain_hosts.subprocess, "run", side_effect=record), \
                redirect_stdout(io.StringIO()):
            rust_toolchain_hosts.prepare(self.root, self.servers)
        self.assertEqual(
            self.commands[0],
            rust_toolchain.rustup_command("component", "add", "--toolchain", "1.97.1", *pin.components),
        )
        self.assertEqual(
            self.commands[1],
            rust_toolchain.rustup_command("target", "add", "--toolchain", "1.97.1", "wasm32-unknown-unknown"),
        )
        self.assertEqual(self.commands[2], [*rust_toolchain_hosts.SSH, "--", "builder", "true"])
        self.assertEqual(self.commands[3][:-1], [*rust_toolchain_hosts.SSH, "--", "builder"])
        remote_line = self.commands[3][-1]
        self.assertIn('test -f "$HOME/.rustup/settings.toml"', remote_line)
        self.assertIn("target list --installed --toolchain 1.97.1", remote_line)
        self.assertIn("--target wasm32-unknown-unknown", remote_line)
        self.assertEqual(len(self.commands), 4)

        # Case 2: local host already complete; skips local install and still checks enabled servers.
        self.commands.clear()
        with patch_attrs(
            rust_toolchain,
            fetch_published=mock.Mock(return_value="1.97.1"),
            has_rustup_store=mock.Mock(return_value=True),
            installed_release=mock.Mock(return_value="1.97.1"),
            installed_targets=mock.Mock(return_value=frozenset({"wasm32-unknown-unknown"})),
            rustup_environment=mock.Mock(return_value={"HOME": "/home/a"}),
        ), mock.patch.object(rust_toolchain_hosts.subprocess, "run", side_effect=record), \
                redirect_stdout(io.StringIO()):
            rust_toolchain_hosts.prepare(self.root, self.servers)
        self.assertEqual(len(self.commands), 2)
        self.assertEqual(self.commands[0], [*rust_toolchain_hosts.SSH, "--", "builder", "true"])

        # Case 3: --pinned mode never queries the upstream release manifest.
        self.commands.clear()
        with patch_attrs(
            rust_toolchain,
            fetch_published=mock.Mock(side_effect=AssertionError("--pinned must not fetch upstream manifest")),
            has_rustup_store=mock.Mock(return_value=True),
            installed_release=mock.Mock(return_value="1.97.1"),
            installed_targets=mock.Mock(side_effect=[
                frozenset({"x86_64-unknown-linux-gnu"}),
                frozenset({"x86_64-unknown-linux-gnu", "wasm32-unknown-unknown"}),
            ]),
            rustup_environment=mock.Mock(return_value={"HOME": "/home/a"}),
        ), mock.patch.object(rust_toolchain_hosts.subprocess, "run", side_effect=record), \
                redirect_stdout(io.StringIO()):
            rust_toolchain_hosts.prepare(self.root, self.servers, pinned_only=True,
                                         synced_path=self.root / "synced.json")
        self.assertEqual(
            self.commands[1],
            rust_toolchain.rustup_command("target", "add", "--toolchain", "1.97.1", "wasm32-unknown-unknown"),
        )
        self.assertEqual(self.commands[2], [*rust_toolchain_hosts.SSH, "--", "builder", "true"])

    def test_an_unreachable_server_is_named_and_skipped(self) -> None:
        self.write_servers({"alias": "away"}, {"alias": "waiting"}, {"alias": "dropped"}, {"alias": "builder"})
        said = self.prepare(outcomes={
            ("away", True): 255,
            ("waiting", True): subprocess.TimeoutExpired("ssh", 30),
            ("dropped", False): 255,
        })
        for alias in ("away", "waiting", "dropped"):
            self.assertIn(f"{alias} could not be reached", said)
        self.assertNotIn("builder could not", said)
        self.assertEqual(self.commands[-1][-2], "builder")

    def test_a_server_that_cannot_install_it_stops_the_update(self) -> None:
        self.write_servers({"alias": "builder"})
        with self.assertRaisesRegex(rust_toolchain.ToolchainError, "builder"):
            self.prepare(outcomes={("builder", False): 1})

    def test_a_failed_installation_here_reaches_no_server(self) -> None:
        self.write_servers({"alias": "builder"})
        with self.assertRaises(rust_toolchain.ToolchainError):
            self.prepare(installed=(None, None))
        self.assertFalse(any("builder" in command for command in self.commands))

    def test_a_server_list_that_cannot_be_used_is_refused(self) -> None:
        self.assertEqual(rust_toolchain_hosts.enabled_servers(self.servers), [])
        for text in ("not json", '{"schema": 2, "servers": []}', '{"schema": 1, "servers": [{"alias": "-oX"}]}',
                     '{"schema": 1, "servers": [7]}', '{"schema": 1, "servers": {}}'):
            with self.subTest(text=text):
                write_file(self.servers, text)
                with self.assertRaises(rust_toolchain.ToolchainError):
                    rust_toolchain_hosts.enabled_servers(self.servers)

    def test_the_list_is_found_where_the_scheduler_finds_it(self) -> None:
        self.assertEqual(rust_toolchain_hosts.servers_file({"XDG_CONFIG_HOME": "/cfg"}),
                         Path("/cfg/seeddesk/gate-runner-servers.json"))
        with mock.patch.object(rust_toolchain, "trusted_home", return_value=Path("/home/a")):
            self.assertEqual(rust_toolchain_hosts.servers_file({"XDG_CONFIG_HOME": ""}),
                             Path("/home/a/.config/seeddesk/gate-runner-servers.json"))


class PinnedServerTests(unittest.TestCase):
    """`--pinned`, as every launch runs it."""

    def setUp(self) -> None:
        stage(self, STAGED)
        self.root = temp_dir(self)
        self.servers = self.root / "gate-runner-servers.json"
        self.synced = self.root / "cache/seeddesk/synced.json"
        self.write_pin()
        self.write_servers("one", "two")
        #: What an SSH command to this alias ends with; 0 without an entry.
        self.outcomes: dict[tuple[str, bool], int] = {}
        self.local_targets = {STAGED}
        self.local_failure = False

    def write_pin(self, release="1.97.1", extra="") -> None:
        write_file(self.root / rust_toolchain.PIN_FILE, PIN.replace("1.97.1", release) + extra)

    def write_servers(self, *aliases, disabled=()) -> None:
        write_json(self.servers, {"schema": 1, "servers": [
            {"alias": alias, "enabled": alias not in disabled} for alias in aliases]})

    def launch(self, *, cached=True, best_effort=True):
        """One launch: the servers reached, in order, and everything said."""

        reached, local = [], []

        def run(command, **kwargs):
            if command[0] != "ssh":
                local.append(command)
                if self.local_failure:
                    return subprocess.CompletedProcess(command, 1)
                if "target" in command:
                    self.local_targets.update(command[command.index("--toolchain") + 2:])
                return subprocess.CompletedProcess(command, 0)
            login = command[-1] == "true"
            if login:
                reached.append(command[-2])
            return subprocess.CompletedProcess(command, self.outcomes.get((command[-2], login), 0))

        with patch_attrs(
            rust_toolchain,
            fetch_published=mock.Mock(side_effect=AssertionError("a launch asks for no newer release")),
            has_rustup_store=mock.Mock(return_value=True),
            installed_release=mock.Mock(side_effect=lambda release, *a: release),
            installed_targets=mock.Mock(side_effect=lambda *a: frozenset(self.local_targets)),
            rustup_environment=mock.Mock(return_value={"HOME": "/home/a"}),
        ), mock.patch.object(rust_toolchain_hosts.subprocess, "run", side_effect=run), \
                capture_streams() as (stdout, stderr):
            try:
                rust_toolchain_hosts.prepare(self.root, self.servers, pinned_only=True, cached=cached,
                                             best_effort_servers=best_effort, synced_path=self.synced)
            finally:
                self.local = local
                self.said = stdout.getvalue() + stderr.getvalue()
        return reached

    def test_verified_servers_are_not_reached_again_and_nothing_is_said(self) -> None:
        self.assertEqual(self.launch(), ["one", "two"])
        self.assertEqual(self.launch(), [])
        self.assertEqual((self.local, self.said), ([], ""))
        self.assertEqual(read_json(self.synced)["servers"]["one"], {
            "release": "1.97.1", "profile": "minimal", "components": ["clippy", "rustfmt", "llvm-tools"],
            "targets": [STAGED]})
        self.assertEqual(self.launch(cached=False), ["one", "two"], "without --cached every server is asked")

    def test_this_accounts_store_is_always_asked(self) -> None:
        self.launch()
        self.local_targets.clear()
        self.assertEqual(self.launch(), [])
        self.assertEqual(self.local[-1],
                         rust_toolchain.rustup_command("target", "add", "--toolchain", "1.97.1", STAGED))

    def test_anything_else_the_pin_names_reaches_every_server_again(self) -> None:
        for change in (lambda: self.write_pin("1.99.0"),
                       lambda: self.write_pin("1.99.0", 'targets = ["wasm32-unknown-unknown"]\n'),
                       lambda: stage(self, STAGED, "aarch64-unknown-none")):
            self.launch()
            change()
            self.assertEqual(self.launch(), ["one", "two"])
            self.assertEqual(self.launch(), [])

    def test_moving_a_staged_target_into_the_pin_reaches_no_server(self) -> None:
        self.launch()
        self.write_pin(extra=f'targets = ["{STAGED}"]\n')
        stage(self)
        self.assertEqual(self.launch(), [])

    def test_a_changed_server_list_or_an_unusable_record_is_verified_again(self) -> None:
        self.write_servers("one", "two", disabled=("two",))
        self.assertEqual(self.launch(), ["one"])
        self.write_servers("one", "two")
        self.assertIn("two", self.launch())
        self.assertEqual(self.launch(), [])
        for text in ("", "[]", '{"schema": 2}', '{"schema": 1, "servers": []}'):
            with self.subTest(text=text):
                write_file(self.synced, text)
                self.assertEqual(self.launch(), ["one", "two"])
                self.assertEqual(self.launch(), [])

    def test_an_unreachable_server_is_tried_by_the_next_launch(self) -> None:
        self.outcomes = {("one", True): 255}
        self.assertEqual(self.launch(), ["one", "two"])
        self.assertIn("one could not be reached", self.said)
        self.assertEqual(self.launch(), ["one"])
        self.outcomes = {("one", False): 255}
        self.assertEqual(self.launch(), ["one"], "a connection lost meanwhile verified nothing")
        self.outcomes = {}
        self.assertEqual(self.launch(), ["one"])
        self.assertEqual(self.launch(), [])

    def test_a_server_that_cannot_install_it_stops_only_a_strict_run(self) -> None:
        self.outcomes = {("one", False): 1}
        self.local_targets.clear()
        self.assertEqual(self.launch(), ["one", "two"])
        self.assertIn(STAGED, self.local_targets, "this account is prepared all the same")
        self.assertIn("could not be installed on the gate runner server one", self.said)
        self.assertNotIn("one", read_json(self.synced)["servers"])
        self.assertEqual(self.launch(), ["one"])
        with self.assertRaisesRegex(rust_toolchain.ToolchainError, "server one"):
            self.launch(best_effort=False)

    def test_a_failure_forgets_what_an_earlier_launch_verified(self) -> None:
        self.launch()
        self.outcomes = {("one", False): 1}
        self.assertEqual(self.launch(cached=False), ["one", "two"])
        self.outcomes = {}
        self.assertEqual(self.launch(), ["one"])

    def test_a_server_list_that_cannot_be_used_stops_only_a_strict_run(self) -> None:
        write_file(self.servers, "not json")
        self.assertEqual(self.launch(), [])
        self.assertIn("cannot be used", self.said)
        with self.assertRaises(rust_toolchain.ToolchainError):
            self.launch(best_effort=False)

    def test_what_the_pin_itself_misses_here_stops_a_launch(self) -> None:
        self.write_pin(extra='targets = ["wasm32-unknown-unknown"]\n')
        self.local_failure = True
        with self.assertRaises(rust_toolchain.ToolchainError):
            self.launch()

    def test_a_server_missing_only_a_component_is_completed(self) -> None:
        bin_directory = self.root / "bin"
        bin_directory.mkdir()
        installed = self.root / "installed"
        rustup = write_script(bin_directory / "rustup", (
            "#!/bin/sh\n"
            f"echo \"$*\" >> '{installed}'\n"  # atomic-write: exempt a call log read after the shell ends
            "case \"$*\" in\n"
            "'run '*) echo 'rustc 1.97.1 (fixture)' ;;\n"
            f"'target list '*) echo {STAGED} ;;\n"
            "'component list '*) printf 'clippy-x86_64-unknown-linux-gnu\\nrustfmt-preview\\n'\n"
            f"    grep -q '^toolchain install' '{installed}' && echo llvm-tools-x86_64-unknown-linux-gnu || : ;;\n"
            "esac\n"))
        write_file(self.root / ".rustup/settings.toml", "")
        pin = rust_toolchain.staged_pin(rust_toolchain.read_pin(self.root))
        real = subprocess.run

        def run(command, **kwargs):
            # The server's own shell, with this fixture as its home.
            return real(["/bin/sh", "-c", command[-1]], env={"HOME": str(self.root), "PATH": "/usr/bin:/bin"},
                        stdin=subprocess.DEVNULL, capture_output=True, check=False)

        with mock.patch.object(rust_toolchain, "select", return_value=rust_toolchain.Selector(str(rustup))), \
                mock.patch.object(rust_toolchain_hosts.subprocess, "run", side_effect=run), \
                redirect_stdout(io.StringIO()):
            for installs in (1, 1):
                self.assertTrue(rust_toolchain_hosts.prepare_server("one", pin, pin.release, only_if_incomplete=True))
                self.assertEqual(sum(line.startswith("toolchain install")
                                     for line in installed.read_text(encoding="utf-8").splitlines()), installs)

    def test_a_link_or_a_pipe_in_the_records_place_is_never_followed_nor_replaced(self) -> None:
        self.launch()
        record = self.synced.read_bytes()
        precious = write_file(self.root / "precious", record.decode())
        self.synced.unlink()
        for kind, place in (("link", lambda: self.synced.symlink_to(precious)),
                            ("dangling", lambda: self.synced.symlink_to(self.root / "absent")),
                            ("pipe", lambda: os.mkfifo(self.synced)),
                            ("directory", self.synced.mkdir)):
            with self.subTest(kind=kind):
                place()
                before = self.synced.lstat()
                self.assertEqual(self.launch(), ["one", "two"], "what lies there vouches for no server")
                self.assertIn("could not be written", self.said)
                self.assertEqual(self.synced.lstat().st_ino, before.st_ino)
                self.assertEqual(precious.read_bytes(), record)
                self.assertFalse((self.root / "absent").exists())
                self.assertEqual(os.listdir(self.synced.parent), [self.synced.name])
                self.synced.rmdir() if kind == "directory" else self.synced.unlink()

    def test_a_linked_cache_directory_is_written_to_by_nothing(self) -> None:
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        self.synced.parent.parent.mkdir()
        self.synced.parent.symlink_to(elsewhere, target_is_directory=True)
        self.assertEqual(self.launch(), ["one", "two"])
        self.assertIn("could not be written", self.said)
        self.assertEqual(os.listdir(elsewhere), [])

    def test_two_launches_keep_what_each_other_verified(self) -> None:
        pin = rust_toolchain.staged_pin(rust_toolchain.read_pin(self.root))
        _, digest = rust_toolchain_hosts.read_servers(self.servers)
        first, second = (rust_toolchain_hosts.Synced.read(self.synced, self.servers, digest) for _ in range(2))
        first.note("one", pin, True)
        second.note("two", pin, True)
        self.assertEqual(self.launch(), [])
        first.note("one", pin, False)
        self.assertEqual(self.launch(), ["one"])

    def test_neither_root_nor_a_foreign_store_is_prepared(self) -> None:
        arguments = ["--root", str(self.root), "--pinned", "--cached", "--best-effort-servers"]
        with mock.patch.object(rust_toolchain_hosts, "prepare") as prepare, capture_streams() as (_, stderr):
            for variable in ("SEEDDESK_MERGE_TOOLCHAIN_ROOT", "SEEDDESK_JOB_ID"):
                with mock.patch.dict(os.environ, {variable: "set"}, clear=True):
                    self.assertEqual(rust_toolchain_hosts.main(arguments), 0)
            with mock.patch.dict(os.environ, {}, clear=True), \
                    mock.patch.object(rust_toolchain_hosts.os, "geteuid", return_value=0):
                self.assertEqual(rust_toolchain_hosts.main(arguments), 1)
            prepare.assert_not_called()
            self.assertIn("without sudo", stderr.getvalue())
            with mock.patch.dict(os.environ, {}, clear=True), \
                    mock.patch.object(rust_toolchain_hosts.os, "geteuid", return_value=1000):
                self.assertEqual(rust_toolchain_hosts.main(arguments), 0)
            prepare.assert_called_once()

    def test_a_relative_xdg_directory_is_ignored(self) -> None:
        with mock.patch.object(rust_toolchain, "trusted_home", return_value=Path("/home/a")):
            for relative in ("cache", "./cache", "../cache"):
                self.assertEqual(rust_toolchain_hosts.synced_file({"XDG_CACHE_HOME": relative}),
                                 Path("/home/a/.cache/seeddesk/rust-toolchain-hosts-synced.json"))
                self.assertEqual(rust_toolchain_hosts.servers_file({"XDG_CONFIG_HOME": relative}),
                                 Path("/home/a/.config/seeddesk/gate-runner-servers.json"))

    def test_the_record_lies_in_the_accounts_cache(self) -> None:
        self.assertEqual(rust_toolchain_hosts.synced_file({"XDG_CACHE_HOME": "/cache"}),
                         Path("/cache/seeddesk/rust-toolchain-hosts-synced.json"))
        with mock.patch.object(rust_toolchain, "trusted_home", return_value=Path("/home/a")):
            self.assertEqual(rust_toolchain_hosts.synced_file({}),
                             Path("/home/a/.cache/seeddesk/rust-toolchain-hosts-synced.json"))

    def test_the_launch_options_belong_to_the_pinned_release_only(self) -> None:
        for option in ("--cached", "--best-effort-servers"):
            with self.subTest(option=option), capture_streams(), self.assertRaises(SystemExit):
                rust_toolchain_hosts.main(["--root", str(self.root), option])


class ProjectUpgradeProgramTests(unittest.TestCase):
    def test_both_upgrade_steps_finish_before_one_gate_and_all_commits_are_retained(self) -> None:
        for rust_changes, dependency_changes in [(True, True), (True, False), (False, True), (False, False)]:
            with self.subTest(rust=rust_changes, dependencies=dependency_changes):
                root = temp_dir(self)
                log = Log(root / "update.log")
                self.addCleanup(log.close)
                progress = project_upgrade_turn.Progress()
                steps = []

                def rust_step(log, checkout, part, *, gate):
                    self.assertFalse(gate)
                    steps.append("rust")
                    part.commits = ["rust-commit"] if rust_changes else []
                    return {"nothing_to_do": not rust_changes}

                def dependency_step(log, checkout, directory, part, *, gate):
                    self.assertFalse(gate)
                    self.assertEqual(steps, ["rust"])
                    steps.append("dependencies")
                    part.commits = ["dependency-commit"] if dependency_changes else []
                    if dependency_changes:
                        part.repository_commits["fixture-apps"] = "app-commit"
                    return {"nothing_to_do": not dependency_changes}

                def final_gate(log, checkout, message, commits):
                    self.assertEqual(steps, ["rust", "dependencies"])
                    steps.append("gate")

                with mock.patch.object(project_upgrade_turn.rust, "perform", side_effect=rust_step), \
                     mock.patch.object(project_upgrade_turn.dependencies, "perform", side_effect=dependency_step), \
                     mock.patch.object(project_upgrade_turn, "run_the_gate", side_effect=final_gate) as gate:
                    result = project_upgrade_turn.perform(log, root, progress)
                self.assertEqual(gate.call_count, int(rust_changes or dependency_changes))
                self.assertEqual(result["nothing_to_do"], not (rust_changes or dependency_changes))
                self.assertEqual("rust-commit" in result["commits"], rust_changes)
                self.assertEqual("app-commit in fixture-apps" in result["commits"], dependency_changes)

    def test_any_failed_step_hands_the_evidence_and_completed_work_to_the_model(self) -> None:
        for failed in ["rust", "dependencies", "gate"]:
            with self.subTest(failed=failed):
                root = temp_dir(self)
                result_path = root / "result.json"
                arguments = ["upgrade", "--root", str(root), "--log", str(root / "update.log"), "--result", str(result_path)]

                def rust_step(log, checkout, progress, **kwargs):
                    if failed == "rust":
                        raise TurnFailure("preparing Rust", "rustup", "download refused")
                    progress.commits.append("rust-commit")
                    return {"nothing_to_do": False}

                def dependency_step(log, checkout, directory, progress, **kwargs):
                    if failed == "dependencies":
                        raise TurnFailure("updating dependencies", "resolver", "source migration needed")
                    progress.commits.append("dependency-commit")
                    return {"nothing_to_do": False}

                with mock.patch.object(sys, "argv", arguments), \
                     mock.patch.object(project_upgrade_turn.rust, "perform", side_effect=rust_step), \
                     mock.patch.object(project_upgrade_turn.dependencies, "perform", side_effect=dependency_step), \
                     mock.patch.object(project_upgrade_turn, "run_the_gate", side_effect=TurnFailure("validating updates", "make check", "compiler error")), \
                     redirect_stdout(io.StringIO()):
                    self.assertEqual(project_upgrade_turn.main(), 1)
                result = read_json(result_path)
                self.assertEqual(result["outcome"], "failed")
                self.assertTrue(result["hand_over"])
                self.assertIn("command", result)
                self.assertTrue(result["output_tail"])
                self.assertEqual("rust-commit" in result["commits"], failed != "rust")
                self.assertEqual("dependency-commit" in result["commits"], failed == "gate")
