#!/usr/bin/env python3
"""Ensures multi-minute launch phases announce themselves so terminals and Mutator's restart UI do
not appear hung. Covers scripts/canonical-runtime.sh because both run-fast and Mutator's restart
control run it.
"""

from __future__ import annotations

from pathlib import Path
import os
import pwd
import subprocess
import tempfile
import unittest
import atomic_file
from gate_script_fixture import copy_gate_scripts


ROOT = Path(__file__).resolve().parents[2]

# The launch commands that can take perceptible time, in the order the script
# reaches them. Instant bookkeeping between them needs no narration.
TIMED_LAUNCH_PHASES = (
    ("the host requirements check", "./scripts/host_requirements.py --root"),
    ("the Rust toolchain check", "as_user ./scripts/cargo.sh version"),
    (
        "the privileged controller build",
        "./scripts/cargo.sh --build-id \"$EXPECTED_BUILD_ID\" "
        "build --release --locked --no-default-features --bin seeddeskctl",
    ),
    ("this launch's controller preflight", '"$LAUNCH_CONTROLLER" preflight "$PREFLIGHT_MODE"'),
    ("the run-fast runtime build", "sh ./scripts/canonical-runtime.sh"),
    ("the complete acceptance gate", "./scripts/test-all.sh"),
    (
        "asking the Mutator to write its working chats down",
        "--seeddesk-mutator-launch-restart arm",
    ),
    ("installation and session start", '"$LAUNCH_CONTROLLER" launch '),
)

TIMED_RUNTIME_BUILD_PHASES = (
    ("the SDScheduler build-runtime submission", "sdscheduler-ensure.sh"),
    ("keeping the finished runtime", "retain-canonical-build"),
)


def announces(line: str) -> bool:
    statement = line.strip()
    return statement.startswith('echo "') and ">&2" not in statement


class LaunchNarrationTests(unittest.TestCase):
    def account_launch_before_build(self, arguments, requirements_status, *,
                                    account_groups='', login_groups=''):
        with tempfile.TemporaryDirectory() as temporary:
            checkout = Path(temporary) / 'checkout'
            commands = Path(temporary) / 'bin'
            commands.mkdir()
            copy_gate_scripts(checkout, 'run.sh',
                              stand_ins=('root_work_status.py', 'host_requirements.py'))
            atomic_file.write_text(commands / 'id',
                '#!/bin/sh\ncase "$1" in -u) echo 1000;; -un) /usr/bin/id -un;;\n'
                f'-Gn) if [ $# -eq 2 ]; then echo "{account_groups}"; else echo "{login_groups}"; fi;; esac\n')
            (commands / 'id').chmod(0o755)
            atomic_file.write_text(checkout / 'scripts/root_work_status.py',
                'print(\'{"due":false,"package_due":false,"selected":true,"pending":false,"reason":""}\')\n')
            atomic_file.write_text(checkout / 'scripts/host_requirements.py',
                'import os,sys\n'
                'print("BUILD_SEEDDESK_RESOURCE_CLASS=" + os.environ["SEEDDESK_RESOURCE_CLASS"], file=sys.stderr)\n'
                'print("missing: rustup; install the listed requirements before launching", file=sys.stderr)\n'
                f'raise SystemExit({requirements_status})\n')
            return subprocess.run(['/bin/sh', str(checkout / 'scripts/run.sh'), *arguments],
                env=dict(os.environ, PATH=f'{commands}:/usr/bin:/bin'),
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)

    def test_a_launch_names_the_command_the_person_ran_for_its_refusals(self) -> None:
        # scripts/cargo.sh hands SEEDDESK_INVOKED_AS to the dependency
        # precheck, whose refusal names the next command for it. Root setup's
        # own launch already set it to the sudo command the person ran.
        with tempfile.TemporaryDirectory() as temporary:
            checkout = Path(temporary) / 'checkout'
            commands = Path(temporary) / 'bin'
            commands.mkdir()
            copy_gate_scripts(checkout, 'run.sh', stand_ins=('root_work_status.py',))
            atomic_file.write_text(commands / 'id',
                '#!/bin/sh\ncase "$1" in -u) echo 1000;; *) /usr/bin/id "$@";; esac\n')
            (commands / 'id').chmod(0o755)
            atomic_file.write_text(checkout / 'scripts/root_work_status.py',
                'import json, os\n'
                'print(json.dumps(dict(due=True, package_due=False, selected=False, pending=False,\n'
                '                      reason="INVOKED_AS=" + os.environ.get("SEEDDESK_INVOKED_AS", "unset"))))\n'
                'raise SystemExit(3)\n')
            environment = {name: value for name, value in os.environ.items() if name != 'SEEDDESK_INVOKED_AS'}
            environment['PATH'] = f'{commands}:/usr/bin:/bin'
            for arguments, inherited, expected in (
                    ([], None, 'make run'),
                    (['--fast'], None, 'make run-fast'),
                    (['--fast'], 'sudo make run-fast', 'sudo make run-fast'),
                    ([], 'sudo make run', 'sudo make run')):
                with self.subTest(arguments=arguments, inherited=inherited):
                    result = subprocess.run(
                        ['/bin/sh', str(checkout / 'scripts/run.sh'), *arguments],
                        env={**environment, **({'SEEDDESK_INVOKED_AS': inherited} if inherited else {})},
                        stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
                    self.assertEqual(result.returncode, 3, result.stdout + result.stderr)
                    self.assertIn(f'INVOKED_AS={expected}\n', result.stderr)

    def test_launch_and_restart_declare_their_scheduling_class_before_building(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            commands = Path(temporary)
            fixtures = {
                "id": "#!/bin/sh\necho \"$FIXTURE_UID\"\n",
                "sudo": (
                    "#!/usr/bin/python3\nimport sys\n"
                    "if any('root_work_status.py' in a for a in sys.argv):\n"
                    "    print('{\"due\":true,\"package_due\":false,\"selected\":false,\"pending\":false,\"reason\":\"\"}'); raise SystemExit(0)\n"
                    "print('BUILD_' + next(arg for arg in sys.argv "
                    "if arg.startswith('SEEDDESK_RESOURCE_CLASS=')), file=sys.stderr)\n"
                    "raise SystemExit(37)\n"
                ),
                "git": (
                    "#!/bin/sh\ncase \"$1\" in\n"
                    "status) ;;\n*) echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ;;\nesac\n"
                ),
                "env": (
                    "#!/usr/bin/python3\nimport os,sys\n"
                    "if sys.argv[-1] == '--publish-unlock-policy': raise SystemExit(0)\n"
                    "os.execv('/usr/bin/env',['env',*sys.argv[1:]])\n"
                ),
                "python3": (
                    "#!/bin/sh\necho BUILD_SEEDDESK_RESOURCE_CLASS=$SEEDDESK_RESOURCE_CLASS >&2\nexit 37\n"
                ),
            }
            for name, source in fixtures.items():
                path = commands / name
                atomic_file.write_text(path, source)
                path.chmod(0o755)
            for script, arguments, uid, expected in (
                ("canonical-runtime.sh", ["--build-id", "a" * 40], "1000", "foreground"),
                ("test-all.sh", [], "0", "background"),
            ):
                with self.subTest(script=script, arguments=arguments):
                    # Strip ambient gate env vars so a running gate's worktree or integration
                    # context cannot trigger test-all's Flake Gate check against the fixture's
                    # incomplete git before root refusal.
                    environment = {
                        k: v for k, v in os.environ.items()
                        if k not in ("SEEDDESK_JOB_ID", "SEEDDESK_SDSCHEDULER_PLACED", "SEEDDESK_TEST_WORKER_CPUS")
                    }
                    environment.update(
                        PATH=f"{commands}:/usr/bin:/bin",
                        SUDO_USER=pwd.getpwuid(os.getuid()).pw_name,
                        SUDO_UID=str(os.getuid()),
                        FIXTURE_UID=uid, SEEDDESK_CANONICAL_OPERATION_LOCK_HELD="1",
                        SEEDDESK_MUTATOR_WORKTREE="", SEEDDESK_GATE_BASE_OID="",
                        SEEDDESK_RESOURCE_CLASS="foreground",
                    )
                    # test-all refuses root before doing work; its id probe
                    # also exposes the scheduling class set by the gate.
                    atomic_file.write_text(commands / "id",
                        "#!/bin/sh\necho SEEDDESK_RESOURCE_CLASS=$SEEDDESK_RESOURCE_CLASS >&2\n"
                        "echo \"$FIXTURE_UID\"\n"
                    )
                    result = subprocess.run(
                        ["/bin/sh", str(ROOT / "scripts" / script), *arguments],
                        env=environment, capture_output=True, text=True, timeout=60,
                    )
                    self.assertEqual(result.returncode, 1 if script == "test-all.sh" else 37,
                                     result.stdout + result.stderr)
                    prefix = "" if script == "test-all.sh" else "BUILD_"
                    self.assertIn(f"{prefix}SEEDDESK_RESOURCE_CLASS={expected}", result.stderr)
        for arguments, expected in ((['--fast'], 'foreground'), ([], 'background')):
            with self.subTest(route='account', arguments=arguments):
                result = self.account_launch_before_build(arguments, 37)
                self.assertEqual(result.returncode, 37, result.stdout + result.stderr)
                self.assertIn(f'BUILD_SEEDDESK_RESOURCE_CLASS={expected}', result.stderr)

    def test_a_machine_missing_packages_is_told_what_to_install_before_anything_compiles(self) -> None:
        """Outside a terminal, launch checks host requirements first and stops with install
        commands. --fast checks build and runtime packages only, whereas the validated launch also
        checks test packages.
        """
        for arguments in ([], ['--fast']):
            with self.subTest(route='account', arguments=arguments):
                result = self.account_launch_before_build(arguments, 3)
                self.assertEqual(result.returncode, 3, result.stdout + result.stderr)
                self.assertIn('missing: rustup', result.stderr)
                self.assertNotIn('Checking the Rust toolchain', result.stdout)

    def test_a_launch_brings_the_gate_runner_servers_to_its_pin_without_depending_on_them(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            checkout = Path(temporary) / 'checkout'
            commands = Path(temporary) / 'bin'
            commands.mkdir()
            copy_gate_scripts(checkout, 'run.sh', stand_ins=(
                'root_work_status.py', 'host_requirements.py', 'cargo.sh', 'rust_toolchain_hosts.py'))
            atomic_file.write_text(commands / 'id',
                '#!/bin/sh\ncase "$1" in -u) echo 1000;; -un) /usr/bin/id -un;; esac\n')
            atomic_file.write_text(checkout / 'scripts/root_work_status.py',
                'print(\'{"due":false,"package_due":false,"selected":true,"pending":false,"reason":""}\')\n')
            atomic_file.write_text(checkout / 'scripts/host_requirements.py', '')
            atomic_file.write_text(checkout / 'scripts/cargo.sh', '#!/bin/sh\necho "cargo.sh $*" >&2\n')
            atomic_file.write_text(checkout / 'scripts/rust_toolchain_hosts.py',
                'import os, sys\n'
                'print("hosts", *sys.argv[1:], file=sys.stderr)\n'
                'raise SystemExit(int(os.environ["HOSTS_STATUS"]))\n')
            for program in (commands / 'id', checkout / 'scripts/cargo.sh'):
                program.chmod(0o755)
            environment = {name: value for name, value in os.environ.items()
                           if name not in ('SEEDDESK_JOB_ID', 'SEEDDESK_MERGE_TOOLCHAIN_ROOT')}
            environment.update(PATH=f'{commands}:/usr/bin:/bin', LC_ALL='C')
            sync = f'hosts --root {checkout} --pinned --cached --best-effort-servers'
            failed = "The gate runner servers' Rust toolchain could not be checked; the next launch tries again."
            for arguments in ([], ['--fast']):
                for status, extra, expected in (
                        ('0', {}, [sync]),
                        ('1', {}, [sync, failed]),
                        ('1', {'SEEDDESK_JOB_ID': 'a-job'}, []),
                        ('1', {'SEEDDESK_MERGE_TOOLCHAIN_ROOT': '/protected'}, [])):
                    with self.subTest(arguments=arguments, status=status, extra=extra):
                        result = subprocess.run(
                            ['/bin/sh', str(checkout / 'scripts/run.sh'), *arguments],
                            env={**environment, 'HOSTS_STATUS': status, **extra},
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
                        said = result.stderr.splitlines()
                        # The launch went on to ask Git about a checkout that is none; on a mount
                        # boundary Git follows the fatal line with a filesystem-boundary notice.
                        git_index = next(
                            (i for i, line in enumerate(said) if 'not a git repository' in line),
                            None,
                        )
                        self.assertIsNotNone(git_index, result.stderr)
                        self.assertEqual(said[:git_index], ['cargo.sh version'] + expected, result.stderr)

    def test_groups_added_before_this_boot_ask_only_for_a_reboot_before_anything_compiles(self) -> None:
        for login_groups, stopped in (('fixture', True), ('fixture audio', True),
                                      ('fixture audio render', False)):
            with self.subTest(login_groups=login_groups):
                result = self.account_launch_before_build(
                    ['--fast'], 3, account_groups='fixture audio render', login_groups=login_groups)
                # Waiting for the reboot is no failure: make must not add an error line.
                self.assertEqual(result.returncode, 0 if stopped else 3, result.stdout + result.stderr)
                self.assertEqual('it only needs one reboot' in result.stdout, stopped)
                self.assertNotIn('reboot', result.stderr)
                self.assertEqual('missing: rustup' in result.stderr, not stopped)
        # Missing membership is the controller preflight's repair to name.
        result = self.account_launch_before_build(['--fast'], 3, account_groups='fixture', login_groups='fixture')
        self.assertEqual(result.returncode, 3, result.stdout + result.stderr)
        self.assertNotIn('reboot', result.stderr)

    def assert_phases_announce_themselves(self, script: str, phases) -> None:
        lines = (ROOT / script).read_text(encoding="utf-8").splitlines()

        cursor = 0
        for phase, command in phases:
            position = next(
                (
                    candidate
                    for candidate in range(cursor, len(lines))
                    if command in lines[candidate]
                ),
                None,
            )
            self.assertIsNotNone(
                position, f"{script} no longer runs {phase} as {command!r}"
            )
            self.assertTrue(
                [line for line in lines[cursor:position] if announces(line)],
                f"{phase} starts without saying so; the terminal goes quiet with "
                "nothing to explain the wait",
            )
            cursor = position + 1

    def test_every_timed_launch_phase_announces_itself_first(self) -> None:
        self.assert_phases_announce_themselves("scripts/run.sh", TIMED_LAUNCH_PHASES)

    def test_every_timed_runtime_build_phase_announces_itself_first(self) -> None:
        self.assert_phases_announce_themselves(
            "scripts/canonical-runtime.sh", TIMED_RUNTIME_BUILD_PHASES
        )

    def test_one_definition_builds_the_runtime_a_launch_and_a_restart_install(
        self,
    ) -> None:
        """The launch and the restart run the same script, or they can install
        different runtimes for one commit."""
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")
        restart = (
            ROOT / "crates/seeddesk-mutator/src/frontend/restart.rs"
        ).read_text(encoding="utf-8")

        self.assertIn("sh ./scripts/canonical-runtime.sh", launch)
        self.assertIn('"scripts/canonical-runtime.sh"', restart)
        # The fast path must not have grown a second copy of those builds.
        fast_branch = launch[
            launch.index('elif [ "$GATE" = fast ]') : launch.index(
                "# The VM harness runs as the desktop UID"
            )
        ]
        for command in ("app_catalog.py build", "xwayland_server.py build"):
            self.assertNotIn(command, fast_branch)

    def test_the_opening_line_names_which_launch_is_running(self) -> None:
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        first_build = launch.index("as_user ./scripts/cargo.sh version")
        self.assertLess(launch.index("Preparing this checkout's runtime as $RUN_USER."), first_build)
        self.assertLess(launch.index('echo "Checking that this machine'), first_build)
        self.assertLess(launch.index("root_work_status\n"), first_build)

    def test_the_launch_runs_the_checkouts_own_controller_and_never_the_installed_one(
        self,
    ) -> None:
        """Launch must use a root-owned copy of this checkout's or the retained validated
        controller, never an older installed one (even with a matching compatibility token) whose
        frozen executables could lack newly required identity files.
        """
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        self.assertNotIn("/var/lib/seeddesk/artifact", launch)
        self.assertNotIn("trusted_controller_available", launch)
        self.assertNotIn("EXPECTED_CONTROLLER_COMPATIBILITY", launch)

        copy = launch.index(
            '/usr/bin/install -m 0555 -- \\\n'
            '    "$LAUNCH_CONTROLLER_SOURCE" "$BOOTSTRAP_EXEC_DIRECTORY/seeddeskctl"'
        )
        assignment = launch.index(
            'LAUNCH_CONTROLLER="$BOOTSTRAP_EXEC_DIRECTORY/seeddeskctl"'
        )
        preflight = launch.index('"$LAUNCH_CONTROLLER" preflight "$PREFLIGHT_MODE"')
        gate = launch.index("./scripts/test-all.sh")
        session_start = launch.index('"$LAUNCH_CONTROLLER" launch ')
        self.assertLess(copy, assignment)
        self.assertLess(assignment, preflight)
        self.assertLess(preflight, gate, "the host is refused before the long gate")
        self.assertLess(gate, session_start)
        self.assertEqual(
            launch.count("LAUNCH_CONTROLLER="),
            2,
            "the controller is assigned once, from the root-owned copy, "
            "after its empty declaration",
        )
        source_block = launch[
            launch.rindex('if [ -n "$RETAINED_LAUNCH_DIRECTORY" ]', 0, copy) : copy
        ]
        self.assertIn(
            'LAUNCH_CONTROLLER_SOURCE="$RETAINED_LAUNCH_DIRECTORY/seeddeskctl"',
            source_block,
        )
        self.assertIn(
            'LAUNCH_CONTROLLER_SOURCE="$ROOT/target/release/seeddeskctl"',
            source_block,
        )

    def test_fast_launch_resolves_the_retained_build_before_any_rebuild(self) -> None:
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        resolution = launch.index("resolve-canonical-build")
        controller_build = launch.index(
            "./scripts/cargo.sh --build-id \"$EXPECTED_BUILD_ID\" "
            "build --release --locked --no-default-features --bin seeddeskctl"
        )
        self.assertLess(
            resolution,
            controller_build,
            "the retained-build check must come first, or the launch compiles "
            "a controller it may not need",
        )

        fast_guard = launch.rindex('if [ "$GATE" = fast ]', 0, resolution)
        resolution_block = launch[fast_guard:controller_build]
        self.assertIn(
            "canonical-builds/$FAST_HEAD",
            resolution_block,
            "the proof is keyed by the exact clean commit being launched",
        )
        self.assertIn(
            '"$RETAINED_CANDIDATE/seeddesk-merge-manager"',
            resolution_block,
            "the store's own runtime binary validates the proof",
        )
        self.assertIn(
            "building fresh artifacts",
            resolution_block,
            "a missing or refused proof must fall back to an ordinary build",
        )

    def test_reused_retained_output_is_installed_instead_of_rebuilt(self) -> None:
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        reuse = launch.index('LAUNCH_COMPOSITOR="$RETAINED_LAUNCH_DIRECTORY/seeddesk"')
        fast_build = launch.index("sh ./scripts/canonical-runtime.sh")
        self.assertLess(
            reuse,
            fast_build,
            "retained artifacts must be selected before the fast rebuild branch "
            "so reuse skips every build",
        )
        for artifact in ("seeddeskctl", "seeddesk-desktop", "Xwayland"):
            self.assertIn(f'"$RETAINED_LAUNCH_DIRECTORY/{artifact}"', launch)

    def test_reused_retained_output_supplies_its_runtime_build_identity(self) -> None:
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        retained_identity = launch.index(
            'EXPECTED_BUILD_ID=$(as_user '
            '"$RETAINED_LAUNCH_DIRECTORY/seeddesk-merge-manager" '
            "--seeddesk-build-id)"
        )
        controller_launch = launch.index('--expected-build-id "$EXPECTED_BUILD_ID"')
        self.assertLess(retained_identity, controller_launch)

        identity_block = launch[
            launch.rindex('if [ -n "$RETAINED_LAUNCH_DIRECTORY" ]', 0, retained_identity)
            : controller_launch
        ]
        self.assertIn(
            "documentation-only landing advances the accepted source commit",
            identity_block,
        )

    def test_the_mutator_is_asked_for_its_working_chats_before_either_handover(
        self,
    ) -> None:
        """Launch must arm Mutator restart before session handover, never after, so running Mutator
        persists working chats before the session ends and the next session resumes them.
        """
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        asked = launch.index("--seeddesk-mutator-launch-restart arm")
        for handover in (
            '"$LAUNCH_CONTROLLER" account-restart',
            '"$LAUNCH_CONTROLLER" launch ',
        ):
            with self.subTest(handover=handover):
                command = launch.index(handover)
                self.assertLess(asked, command)
                handed_over = launch.rindex("LAUNCH_HANDED_OVER=1", 0, command)
                self.assertLess(asked, handed_over)
                self.assertIn(
                    "settle_launch_restart",
                    launch[command : launch.index("exit ", command)],
                    "the launch command's answer does not settle the request",
                )

    def test_a_launch_withdraws_its_request_only_when_its_command_came_back(
        self,
    ) -> None:
        """Before handover, any exit withdraws the Mutator restart request; after handover, only a
        non-signal non-zero exit withdraws, since success or a signal (session tearing down the
        terminal) means replacement proceeded.
        """
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        def function(name: str) -> str:
            start = launch.index(f"{name}() {{\n")
            return launch[start : launch.index("\n}\n", start) + 3]

        functions = function("withdraw_launch_restart") + function(
            "settle_launch_restart"
        )
        cleanup = launch[launch.index("cleanup_bootstrap() {\n") :]
        withdraws_before_handover = cleanup[: cleanup.index("\n}\n")]
        self.assertIn(
            '[ -n "$LAUNCH_HANDED_OVER" ] || withdraw_launch_restart',
            withdraws_before_handover,
        )
        request = "0" * 31 + "1"
        for status, withdrawn in (
            (0, False),
            (1, True),
            (3, True),
            (129, False),
            (143, False),
        ):
            with self.subTest(status=status):
                with tempfile.TemporaryDirectory() as temporary:
                    calls = Path(temporary) / "calls"
                    script = (
                        "set -eu\n"
                        'as_user() { printf "%s\\n" "$*" >>"$CALLS"; }\n'  # atomic-write: exempt the test reads the record only after this shell exited
                        "MUTATOR_COMMAND_LINE_CLIENT=client\n"
                        f"LAUNCH_RESTART_REQUEST={request}\n"
                        + functions
                        + f"settle_launch_restart {status}\n"
                        'echo settled >>"$CALLS"\n'  # atomic-write: exempt the test reads the record only after this shell exited
                        "settle_launch_restart 1\n"
                    )
                    result = subprocess.run(
                        ["/bin/sh", "-c", script],
                        env=dict(os.environ, CALLS=str(calls)),
                        capture_output=True, text=True, timeout=60,
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    recorded = (
                        calls.read_text(encoding="utf-8").splitlines()
                        if calls.exists()
                        else []
                    )
                    withdrawal = (
                        f"client --seeddesk-mutator-launch-restart withdraw {request}"
                    )
                    # The request is withdrawn once at most: a launch that
                    # withdrew it never does again, and one that did not still
                    # holds it.
                    self.assertEqual(
                        recorded,
                        [withdrawal, "settled"] if withdrawn else ["settled", withdrawal],
                    )

    def test_full_launch_retains_the_exact_gated_quarantine_for_new_chats(self) -> None:
        launch = (ROOT / "scripts/run.sh").read_text(encoding="utf-8")

        gate = launch.index("./scripts/test-all.sh")
        retention = launch.index("retain-canonical-build")
        session_start = launch.index('"$LAUNCH_CONTROLLER" launch ')
        self.assertLess(gate, retention)
        self.assertLess(retention, session_start)

        retention_guard = launch.index('if [ "$GATE" = full ]', gate)
        self.assertLess(retention_guard, retention)
        retention_block = launch[retention_guard:session_start]
        self.assertIn(
            '"$ARTIFACT_QUARANTINE/seeddesk-merge-manager"', retention_block
        )
        self.assertIn(
            '--release-directory "$ARTIFACT_QUARANTINE"', retention_block
        )
