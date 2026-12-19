"""/proc/<pid>/cmdline holds parent args until execve drops the image, then empty until new args are
set, causing early readers to miss processes (as abandonment once did);
scripts/command_line_check.py (via make tree-check) rejects readers that omit those states.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import (
    ExistingCheckContractMixin, ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin,
)
import command_line_check  # noqa: E402
from command_line_check import MARKER  # noqa: E402


class TheCheckerFindsCommandLineReaders(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin,
    ExistingCheckContractMixin, unittest.TestCase
):
    check_module = command_line_check
    default_path = "scripts/t.py"
    scanned_cases = [(
        ["scripts/a.py", "tools/fresh-install/b.py", "tools/fresh-install/test_b.py",
         "tests/vm/test_c.py", "scripts/command_line_check.py", "src/d.rs"],
        ["scripts/a.py", "tools/fresh-install/b.py"],
    )]
    unreadable_samples = (b"def f(:\n    return 'cmdline'\n",)
    existing_path = "scripts/t.py"
    existing_entry = "scripts/t.py::Reader.command"
    existing_offending_source = """
        class Reader:
            def command(self, pid):
                return (self.proc / str(pid) / "cmdline").read_bytes()
        """
    existing_repaired_source = f"""
        class Reader:
            def command(self, pid):
                # {MARKER} display only
                return (self.proc / str(pid) / "cmdline").read_bytes()
        """
    existing_gone_message = "remove the entries of files that are gone from EXISTING (scripts/command_line_check.py)"
    repo_failure_message = (
        "say where a process's command line is read how its parent's image and an empty "
        f"command line count, with `{MARKER} <reason>` (scripts/command_line_check.py)"
    )

    def test_a_reader_that_finds_a_process_by_its_new_arguments_is_refused(self):
        # _process_naming as it was: a supervisor inside its execve read empty and was not found.
        self.assertEqual(self.found("""
            def _process_naming(argument):
                for entry in os.scandir("/proc"):
                    with open(f"/proc/{entry.name}/cmdline", "rb") as stream:
                        argv = stream.read().split(b"\\0")
                    if os.fsencode(argument) in argv[1:]:
                        return int(entry.name)
            class Reader:
                def command(self, pid):
                    return (self.proc / str(pid) / "cmdline").read_bytes()
            """), ["_process_naming", "Reader.command"])

    def test_an_explained_reader_and_the_kernels_own_command_line_are_accepted(self):
        self.assertEqual(self.found(f"""
            def launched(pid):
                # {MARKER} the parent's image and an empty command line both count
                return (PROC / str(pid) / "cmdline").read_bytes()
            def shown(pid):  # {MARKER} display only, a moment's miss shows nothing wrong
                return (PROC / str(pid) / "cmdline").read_bytes()
            def boot():
                return Path("/proc/cmdline").read_text()
            """), [])
        self.assertEqual(self.found(f"""
            def launched(pid):
                # {MARKER}
                return (PROC / str(pid) / "cmdline").read_bytes()
            """), ["launched"])
