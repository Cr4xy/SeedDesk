"""Tests `scripts/fixture_admission_check.py`, which catches tests whose admission depends on the
caller's shell so manual runs of `test_process_scope.RealCargoTests` do not hit the 1800s timeout
waiting on a busy machine's Test Worker Pool.
"""

from __future__ import annotations

import re
import textwrap
import unittest

from tree_check_test_support import ROOT, ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import fixture_admission_check  # noqa: E402
from fixture_admission_check import ADMISSION, PROGRAMS, PROVIDER_DOUBLES, findings, starts, tree_findings  # noqa: E402

PATH = "tests/vm/test_some_fixture.py"
# Spelled in parts, so that this file's own text names no start the check would read.
WRAPPER = "cargo" + ".sh"


def _source(source: str) -> str:
    return textwrap.dedent(source).replace("WRAPPER", WRAPPER).replace("ADMISSION", ADMISSION)


def _found(source: str) -> list[tuple[int, str]]:
    return [(line, name) for line, name, _verdict in starts(_source(source), PATH)]


class TheCheckFindsThePrograms(unittest.TestCase):
    def test_the_wrapper_is_found_however_its_path_is_built(self):
        self.assertEqual(_found('''
            import os, subprocess
            subprocess.run([str(root / "scripts/WRAPPER"), "build"], cwd=root)
            subprocess.run([os.fspath(root / "scripts" / "WRAPPER"), "test"])
            subprocess.Popen([f"{root}/scripts/WRAPPER", "check"])
            subprocess.check_output(["./scripts/WRAPPER", "clippy"])
            '''), [(3, WRAPPER), (4, WRAPPER), (5, WRAPPER), (6, WRAPPER)])

    def test_every_program_is_found_after_an_interpreter_or_shell(self):
        self.assertEqual(_found('''
            import subprocess, sys
            subprocess.run(["python3", "-I", "-B", "scripts/test_jobs.py", "job", "x"])
            subprocess.run([sys.executable, "-B", "scripts/sdscheduler_client.py", "run", "--", "true"])
            subprocess.run(["/bin/sh", str(scripts / "WRAPPER"), "build"])
            subprocess.call(["/usr/bin/make", "check"])
            subprocess.check_call(["seeddeskctl", "status"])
            '''), [(3, "test_jobs.py"), (4, "sdscheduler_client.py"), (5, WRAPPER), (6, "make"), (7, "seeddeskctl")])

    def test_a_shell_line_names_its_program_as_a_word_given_alone_or_after_dash_c(self):
        self.assertEqual(_found('''
            import subprocess
            subprocess.run("cd apps/demo && ../../scripts/WRAPPER build", shell=True)
            subprocess.run("make check", shell=True)
            subprocess.run("remake everything && echo makeshift", shell=True)
            subprocess.run(["sh", "-c", "make check"])
            subprocess.run(["/bin/bash", "-ec", f"{root}/scripts/WRAPPER build"])
            subprocess.run(["sh", "-c", "echo makeshift"])
            '''), [(3, WRAPPER), (4, "make"), (6, "make"), (7, WRAPPER)])

    def test_prefix_programs_their_options_assignments_and_values_are_passed_over(self):
        self.assertEqual(_found('''
            import subprocess
            subprocess.run(["env", "-i", "X=1", "make", "check"])
            subprocess.run(["/usr/bin/env", "-u", "HOME", str(root / "scripts/WRAPPER"), "build"])
            subprocess.run(["nice", "-n", "10", "make", "check"])
            subprocess.run(["timeout", "--signal=TERM", "60", "make", "check"])
            subprocess.run(["setsid", "-w", "taskset", "-c", "4-15", "ionice", "-c", "3", "make", "job"])
            subprocess.run(["stdbuf", "-oL", "chrt", "-i", "0", "make", "job"])
            subprocess.run(["timeout", "60", "git", "status"])
            '''), [(3, "make"), (4, WRAPPER), (5, "make"), (6, "make"), (7, "make"), (8, "make")])

    def test_names_are_followed_in_the_function_then_the_module(self):
        self.assertEqual(_found('''
            import subprocess
            CARGO = ROOT / "scripts/WRAPPER"
            def build(root):
                command = ["git", "status"]
                subprocess.run(command)
                command = [str(root / "scripts/WRAPPER"), "test"]
                subprocess.run(command)
                subprocess.run([*command, "--list"])
                wrapper = root / "scripts/WRAPPER"
                subprocess.run([wrapper, "build"])
                subprocess.run([CARGO, "build"])
            '''), [(8, WRAPPER), (9, WRAPPER), (11, WRAPPER), (12, WRAPPER)])

    def test_starts_under_other_names_and_through_asyncio_and_exec_are_found(self):
        self.assertEqual(_found('''
            import asyncio, os, subprocess
            import subprocess as process
            from subprocess import run as start
            process.run(["make", "job", "ID=x"])
            start(["make", "job", "ID=x"])
            asyncio.create_subprocess_exec("make", "check")
            os.execvp("make", ["make", "check"])
            subprocess.run(args=["make", "check"])
            '''), [(5, "make"), (6, "make"), (7, "make"), (8, "make"), (9, "make")])

    def test_other_programs_and_commands_it_cannot_follow_are_no_finding(self):
        self.assertEqual(_found('''
            import subprocess, sys
            subprocess.run(["git", "commit", "-qm", "fixture"])
            subprocess.run([sys.executable, "-B", str(ROOT / "scripts/rust_test_runtime.py"), target])
            subprocess.run([sys.executable, "-c", "print('make')"])
            subprocess.run(self.command())
            subprocess.run(command_from_elsewhere)
            '''), [])


class WhatSettlesTheAdmission(unittest.TestCase):
    def test_the_shells_environment_inherited_or_copied_is_refused(self):
        self.assertEqual(starts(_source('''
            import os, subprocess
            subprocess.run(["make", "check"])
            subprocess.run(["make", "check"], env=dict(os.environ, EXTRA="1"))
            subprocess.run(["make", "check"], env={**os.environ, "EXTRA": "1"})
            subprocess.run(["make", "check"], env={k: v for k, v in os.environ.items() if k != "HOME"})
            subprocess.run(["make", "check"], env=os.environ.copy())
            '''), PATH), [(3, "make", "shell"), (4, "make", "shell"), (5, "make", "shell"), (6, "make", "shell"),
                          (7, "make", "shell")])

    def test_a_forged_admission_is_refused(self):
        self.assertEqual(starts(_source('''
            import os, subprocess
            subprocess.run(["make", "check"], env=dict(os.environ, ADMISSION="2"))
            subprocess.run(["make", "check"], env={"PATH": "/usr/bin", pool.ADMITTED_ENV: "3"})
            '''), PATH), [(3, "make", "forged"), (4, "make", "forged")])

    def test_an_admission_of_the_tests_own_is_accepted(self):
        self.assertEqual(_found('''
            import os, subprocess
            from pool_host_stand_in import fixture_run, own_admission
            fixture_run([str(root / "scripts/WRAPPER"), "build"], cwd=root)
            fixture_run([str(root / "scripts/WRAPPER"), "build"], env={"PATH": "/usr/bin"},
                        unadmitted_through=(root / "scripts/test_worker_pool.py",))
            with own_admission(directory) as admitted:
                subprocess.run([str(root / "scripts/WRAPPER"), "build"], env=admitted(os.environ))
            class Case:
                def setUp(self):
                    granted = self.enterContext(own_admission(directory))
                    environment = granted(os.environ)
                    subprocess.run(["make", "check"], env={**environment, "EXTRA": "1"})
            '''), [])

    def test_a_fresh_environment_leaves_the_start_unadmitted_and_is_refused(self):
        # Unadmitted, a real wrapper asks a pool that reads the machine, in a
        # gate and by hand alike; only fixture_run(unadmitted_through=...)
        # proves first that what it reaches is a stand-in.
        self.assertEqual(starts(_source('''
            import os, subprocess
            subprocess.run(["make", "check"], env={"PATH": os.environ["PATH"], "HOME": os.environ.get("HOME", "/")})
            class Case:
                def setUp(self):
                    self.environment = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}
                def test(self):
                    subprocess.run(["make", "check"], env=self.environment)
                    subprocess.run(["make", "check"], env={**self.environment, "EXTRA": "1"})
            '''), PATH), [(3, "make", "fresh"), (8, "make", "fresh"), (9, "make", "fresh")])

    def test_an_admission_cleared_on_purpose_leaves_the_start_unadmitted_and_is_refused(self):
        self.assertEqual(starts(_source('''
            import os, subprocess
            subprocess.run(["make", "check"], env=dict(os.environ, ADMISSION=""))
            subprocess.run(["make", "check"], env={**os.environ, pool.ADMITTED_ENV: ""})
            subprocess.run(["make", "check"], env={k: v for k, v in os.environ.items() if k != pool.ADMITTED_ENV})
            def clear():
                environment = dict(os.environ)
                environment.pop("ADMISSION", None)
                subprocess.run(["make", "check"], env=environment)
            '''), PATH), [(3, "make", "unadmitted"), (4, "make", "unadmitted"), (5, "make", "unadmitted"),
                          (9, "make", "unadmitted")])

    def test_a_parameter_is_followed_to_every_call_of_its_function_in_the_file(self):
        self.assertEqual(starts(_source('''
            import os, subprocess
            def run(command, environment):
                return subprocess.run(["make", *command], env=environment)
            run(["check"], {"PATH": "/usr/bin"})
            run(["job"], environment=os.environ)
            def unadmitted(command, environment={"PATH": "/usr/bin"}):
                return subprocess.run(["make", *command], env=environment)
            unadmitted(["check"])
            def nobody_calls(environment):
                return subprocess.run(["make", "check"], env=environment)
            def mixed(extra):
                return subprocess.run(["make", "check"], env=dict(os.environ, **extra))
            mixed({})
            '''), PATH), [(4, "make", "shell"), (8, "make", "fresh"), (11, "make", "unknown"), (13, "make", "shell")])

    def test_an_environment_a_helper_of_the_file_returns_is_followed_and_one_from_elsewhere_is_refused(self):
        self.assertEqual(starts(_source('''
            import os, subprocess
            def shells():
                return dict(os.environ)
            def terminal(**extra):
                environment = {name: value for name, value in os.environ.items() if not name.startswith("SEEDDESK_")}
                environment.update(extra)
                return environment
            class Case:
                def environment(self):
                    return {"PATH": "/usr/bin"}
                def test(self):
                    subprocess.run(["make", "check"], env=shells())
                    subprocess.run(["make", "check"], env=terminal(EXTRA="1"))
                    subprocess.run(["make", "check"], env=terminal(**{pool.ADMITTED_ENV: "2"}))
                    subprocess.run(["make", "check"], env=self.environment())
                    subprocess.run(["make", "check"], env=make_environment())
            '''), PATH), [(13, "make", "shell"), (14, "make", "unadmitted"), (15, "make", "forged"),
                          (16, "make", "fresh"), (17, "make", "unknown")])

    def test_a_filter_that_keeps_the_admission_settles_nothing(self):
        self.assertEqual(_found('''
            import os, subprocess
            subprocess.run(["make", "check"], env={k: v for k, v in os.environ.items() if k == "ADMISSION"})
            subprocess.run(["make", "check"], env={k: v for k, v in os.environ.items() if k in ("ADMISSION",)})
            '''), [(3, "make"), (4, "make")])

    def test_what_a_loop_name_holds_and_what_a_function_updates_a_name_with_are_read(self):
        self.assertEqual(starts(_source('''
            import subprocess
            for environment in ({"PATH": "/usr/bin"}, {"ADMISSION": "4"}):
                subprocess.run(["make", "check"], env=environment)
            def update():
                environment = {"PATH": "/usr/bin"}
                environment.update({"ADMISSION": "3"})
                subprocess.run(["make", "check"], env=environment)
            def store():
                environment = {"PATH": "/usr/bin"}
                environment["ADMISSION"] = "3"
                subprocess.run(["make", "check"], env=environment)
            '''), PATH), [(4, "make", "forged"), (8, "make", "forged"), (12, "make", "forged")])


class TheChecksReach(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin, unittest.TestCase
):
    check_module = fixture_admission_check
    default_path = PATH
    scanned_cases = [(
        [PATH, "tests/vm/fake_codex.py", "tests/vm/fake_mcp.py", "scripts/sdscheduler_client.py",
         "tools/fresh-install/fresh_install.py", "tests/vm/pool_host_stand_in.py"],
        [PATH, "tests/vm/pool_host_stand_in.py"],
    )]
    unreadable_samples = (b"\xff\xfe", b"subprocess.run(['make'\n")

    def test_the_provider_doubles_left_out_are_the_ones_the_hosted_tests_copy_into_a_chats_home(self):
        # A provider double runs inside the agent's sandbox, from a HOME of the hosted test's own (or from a VM
        # guest's /usr/share/seeddesk-vm-doubles), which holds none of this repository's test helpers. The set
        # left out is the product's own, never a list kept by hand.
        hosted = (ROOT / "crates/seeddesk-mutator/src/frontend/headless/hosted.rs").read_text(encoding="utf-8")
        declared = re.search(r"const PROVIDER_DOUBLES: \[&str; \d+\] = \[(.*?)\];", hosted, re.S)
        self.assertIsNotNone(declared, "hosted.rs no longer declares PROVIDER_DOUBLES")
        self.assertEqual(set(PROVIDER_DOUBLES),
                         {f"tests/vm/{name}" for name in re.findall(r'"([^"]+)"', declared.group(1))})

    def test_every_program_that_asks_for_admission_is_named(self):
        self.assertEqual(set(PROGRAMS), {WRAPPER, "make", "sdscheduler_client.py", "test_jobs.py", "seeddeskctl"})

    def test_a_helper_counts_only_when_imported_from_the_stand_in_module(self):
        # A function of the file's own that is merely named like the helper proves nothing.
        self.assertEqual(_found('''
            import os, subprocess
            def unadmitted_environment(environment, *stand_ins):
                return dict(os.environ)
            def own_admission(directory):
                return lambda base: dict(base)
            subprocess.run(["make", "check"], env=unadmitted_environment(os.environ, root / "x"))
            with own_admission(directory) as admitted:
                subprocess.run(["make", "check"], env=admitted(os.environ))
            '''), [(7, "make"), (9, "make")])
        self.assertEqual(_found('''
            import os, subprocess
            import pool_host_stand_in as helpers
            from pool_host_stand_in import unadmitted_environment as proven
            subprocess.run(["make", "check"], cwd=root, env=proven(os.environ, ["make", "check"], root / "x", cwd=root))
            subprocess.run(["make", "check"], cwd=root,
                           env=helpers.unadmitted_environment(os.environ, ["make", "check"], root / "x", cwd=root))
            '''), [])

    def test_there_is_no_exemption_mark(self):
        self.assertEqual(_found('''
            import subprocess
            # pool admission: the wrapper is a stand-in
            subprocess.run([str(root / "scripts/WRAPPER"), "build"])
            '''), [(4, WRAPPER)])

    def test_a_finding_names_the_line_the_program_and_what_to_do_instead(self):
        source = _source('''
            import subprocess
            subprocess.run([str(root / "scripts/WRAPPER"), "build"])
            ''')
        [(finding, rule)] = findings(PATH, source.encode())
        self.assertEqual(finding, f'{PATH}:3: starts {WRAPPER} with its shell\'s admission: '
                                  f'subprocess.run([str(root / "scripts/{WRAPPER}"), "build"])')
        self.assertIn("fixture_run", rule)
        self.assertIn("own_admission", rule)

    def test_a_planted_start_in_a_tree_is_refused(self):
        planted = f'import subprocess\nsubprocess.run(["./scripts/{WRAPPER}", "build"])\n'.encode()
        found = tree_findings({PATH: planted, "scripts/elsewhere.py": planted})
        self.assertEqual([(path, finding.split(": ", 1)[0]) for path, finding, _rule in found], [(PATH, f"{PATH}:2")])


if __name__ == "__main__":
    unittest.main()
