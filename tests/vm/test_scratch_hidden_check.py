"""Tests scripts/scratch_hidden_check.py and enforces it via make tree-check: a sandbox mounting
fresh /dev, /tmp, or /run hides run scratch (e.g. PhysicalTargets failed under /dev/shm, passed
under /tmp) unless bound back.
"""

from __future__ import annotations

import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from tree_check_test_support import CheckFinderMixin, ScannedPathsContractMixin, TreeCheckContractMixin
import scratch_hidden_check as check  # noqa: E402
import sandbox_scratch  # noqa: E402

PATH = "tests/vm/test_fixture.py"


def _refused(line: int, places: str = "/dev", path: str = PATH) -> str:
    return f"{path}:{line}: a sandbox hides {places} without binding the run's scratch back"


class ASandboxThatHidesTheScratchIsRefused(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = check
    default_path = PATH
    split_finding = False
    repo_include_path = True
    scanned_cases = [(
        ["tests/vm/a.py", "tools/b/c.py", "scripts/d.py", "src/e.py", "tests/vm/f.rs", *check.OWN_FILES],
        ["tests/vm/a.py", "tools/b/c.py"],
    )]

    def test_the_met_case_is_refused_by_name(self):
        # The shape of assert_hidden_source_git before its repair.
        self.assertEqual(self.found('''
            import subprocess
            def assert_hidden_source_git(checkout, hidden):
                command = ["/usr/bin/bwrap", "--unshare-user", "--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev"]
                for path in hidden:
                    command.extend(("--tmpfs", str(path)))
                command.extend(("--", "/usr/bin/git", "-C", str(checkout), "show", "HEAD:fixture.txt"))
                return subprocess.run(command, capture_output=True, text=True)
        '''), [_refused(4)])

    def test_every_hidden_place_and_spelling_is_refused(self):
        self.assertEqual(self.found('''
            import asyncio, os, subprocess
            from process_scope import supervise
            def tmp(root):
                supervise(("bwrap", "--ro-bind", "/", "/", "--tmpfs", "/tmp", "--", "true"))
            def run(root):
                subprocess.Popen(["bwrap", "--perms", "0755", "--tmpfs", "/run", "true"])
            def bound_over(root):
                subprocess.check_call(["bwrap", "--bind", str(root), "/tmp", "true"])
            def home(root):
                os.execv("/usr/bin/bwrap", ["bwrap", "--tmpfs", str(Path.home()), "true"])
            def shell():
                subprocess.run("bwrap --ro-bind / / --dev /dev -- true", shell=True)
            def joined(name):
                subprocess.run(['/bin/sh', '-c', f'bwrap --dev /dev --tmpfs /tmp -- {name} & wait'])
            def added(root):
                subprocess.run(["bwrap", "--ro-bind", "/", "/"] + ["--tmpfs", "/home/person"] + ["true"])
            async def spawned():
                await asyncio.create_subprocess_exec(*["bwrap", "--dev", "/dev", "true"])
        '''), [_refused(5, "/tmp"), _refused(7, "/run"), _refused(9, "/tmp"), _refused(11, "the home"), _refused(13),
               _refused(15, "/dev, /tmp"), _refused(17, "the home"), _refused(19)])

    def test_a_shell_strings_quoted_words_are_read_as_its_arguments(self):
        self.assertEqual(self.found('''
            import subprocess
            subprocess.run("bwrap '--dev' \\"/dev\\" -- true", shell=True)
        '''), [_refused(3)])

    def test_a_scratch_bound_before_the_fresh_mount_is_covered_by_it_and_refused(self):
        self.assertEqual(self.found('''
            import subprocess
            from sandbox_scratch import scratch_bound
            def covered():
                subprocess.run(["bwrap", *scratch_bound(), "--dev", "/dev", "true"])
        '''), [_refused(5)])

    def test_a_tmpdir_bound_before_the_fresh_mount_is_covered_by_it_and_refused(self):
        self.assertEqual(self.found('''
            import os, subprocess
            def covered(scratch):
                subprocess.run(["bwrap", "--bind", str(scratch), str(scratch), "--dev", "/dev",
                                "--setenv", "TMPDIR", str(scratch), "true"])
            def covered_by_keyword(scratch):
                subprocess.run(["bwrap", "--bind", scratch, scratch, "--tmpfs", "/tmp", "true"],
                               env={**os.environ, "TMPDIR": scratch})
        '''), [_refused(4), _refused(7, "/tmp")])

    def test_a_sandbox_is_judged_by_what_it_binds_itself_not_by_another_in_its_function(self):
        # One sandbox binding its TMPDIR after its fresh /dev does not vouch for a second one that binds nothing, nor
        # for a list of mounts held apart from the list that binds.
        self.assertEqual(self.found('''
            import subprocess
            def two(scratch):
                subprocess.run(["bwrap", "--dev", "/dev", "--bind", str(scratch), str(scratch),
                                "--setenv", "TMPDIR", str(scratch), "true"])
                subprocess.run(["bwrap", "--dev", "/dev", "true"])
            def held_apart(scratch):
                views = {"absent": ["--dev", "/dev"]}
                for devices in views.values():
                    subprocess.run(["bwrap", *devices, "--bind", str(scratch), str(scratch),
                                    "--setenv", "TMPDIR", str(scratch), "--", "true"])
        '''), [_refused(6), _refused(8)])

    def test_a_tmpdir_the_sandbox_does_not_bind_is_refused(self):
        self.assertEqual(self.found('''
            import os, subprocess
            def elsewhere(scratch, other):
                subprocess.run(["bwrap", "--dev", "/dev", "--bind", str(other), str(other),
                                "--setenv", "TMPDIR", str(scratch), "true"])
        '''), [_refused(4)])

    def test_a_file_that_cannot_be_parsed_is_named(self):
        self.assertEqual(check.findings(PATH, b"subprocess.run(['bwrap', '--dev', '/dev'\n")[0][1],
                         "its sandboxes cannot be checked")


class ASandboxThatShowsTheScratchAgainPasses(CheckFinderMixin, unittest.TestCase):
    check_module = check
    default_path = PATH
    split_finding = False

    def test_the_helper_after_the_fresh_mounts_passes(self):
        self.assertEqual(self.found('''
            import subprocess
            from sandbox_scratch import scratch_bound, scratch_bound_text
            def listed(hidden):
                command = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--tmpfs", "/tmp",
                           *scratch_bound(read_only=True)]
                command.extend(("--tmpfs", str(hidden)))
                subprocess.run(command)
            def written():
                subprocess.Popen(['/bin/sh', '-c', 'bwrap --ro-bind / / --dev /dev '
                                  f'{scratch_bound_text()} -- sleep infinity & wait'])
            def held_apart(scratch):
                views = {"absent": ["--dev", "/dev", *scratch_bound()]}
                for devices in views.values():
                    subprocess.run(["bwrap", *devices, "--bind", str(scratch), str(scratch), "--", "true"])
        '''), [])

    def test_a_tmpdir_the_sandbox_binds_itself_passes_in_each_spelling(self):
        self.assertEqual(self.found('''
            import os, subprocess
            def set_inside(scratch):
                subprocess.run(["bwrap", "--dev", "/dev", "--bind", str(scratch), str(scratch),
                                "--setenv", "TMPDIR", str(scratch), "--", "true"])
            def keyword(temporary):
                env = dict(os.environ, TMPDIR="/tmp")
                subprocess.Popen(["bwrap", "--dev-bind", "/", "/", "--bind", str(temporary), "/tmp", "true"], env=env)
            def entry(scratch):
                subprocess.run(["bwrap", "--tmpfs", "/tmp", "--bind", scratch, scratch, "true"],
                               env={**os.environ, "TMPDIR": scratch})
            def assigned(scratch):
                environment = dict(os.environ)
                environment["TMPDIR"] = os.fspath(scratch)
                subprocess.run(["bwrap", "--tmpfs", "/run", "--ro-bind", str(scratch), str(scratch), "true"],
                               env=environment)
        '''), [])

    def test_a_list_only_compared_starts_nothing_and_passes(self):
        # As the launcher comparisons of test_scheduler_hosts.py and test_test_job_runner.py: no process is started
        # in the function that holds the list, so nothing it names is mounted.
        self.assertEqual(self.found('''
            def many_worktrees(root):
                binds = ["/usr/bin/bwrap", "--ro-bind", "/", "/"]
                binds += ["--tmpfs", "/tmp", "--dir", "/run/job"]
                return tuple(binds)
            class Masks:
                def test_masks(self):
                    expected = ("/usr/bin/bwrap", "--dev", "/dev", "--tmpfs", "/tmp")
                    self.assertEqual(launcher(), expected)
        '''), [])

    def test_a_command_run_in_a_virtual_machine_passes(self):
        self.assertEqual(self.found('''
            def desktop(guest):
                guest.run("bubblewrap", "bwrap --unshare-user --ro-bind / / --proc /proc --dev /dev -- /usr/bin/true")
        '''), [])

    def test_a_place_bound_at_itself_hides_nothing(self):
        self.assertEqual(self.found('''
            import subprocess
            subprocess.run(["bwrap", "--ro-bind", "/", "/", "--dev-bind", "/dev", "/dev", "true"])
        '''), [])

    def test_docstrings_and_comments_are_not_sandboxes(self):
        self.assertEqual(self.found('''
            import subprocess
            def documented():
                """bwrap --dev /dev hides a scratch below /dev."""
                # bwrap --tmpfs /tmp hides the gate's scratch
                subprocess.run(["true"])
        '''), [])

class TheHelperBindsTheScratchBack(unittest.TestCase):
    def test_it_binds_the_temporary_directory_at_its_own_path(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = os.path.realpath(temporary)
            with mock.patch.object(tempfile, "tempdir", directory):
                self.assertEqual(sandbox_scratch.scratch_bound(), ("--bind", directory, directory))
                self.assertEqual(sandbox_scratch.scratch_bound(read_only=True), ("--ro-bind", directory, directory))
                self.assertEqual(sandbox_scratch.scratch_bound_text(read_only=True),
                                 f"--ro-bind {directory} {directory}")

    def test_a_scratch_reached_through_a_link_is_bound_at_both_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            real = Path(temporary).resolve() / "real"
            real.mkdir()
            link = Path(temporary) / "link"
            link.symlink_to(real, target_is_directory=True)
            with mock.patch.object(tempfile, "tempdir", os.fspath(link)):
                self.assertEqual(sandbox_scratch.scratch_bound(),
                                 ("--bind", os.fspath(real), os.fspath(real), "--bind", os.fspath(real), os.fspath(link)))


if __name__ == "__main__":
    unittest.main()
