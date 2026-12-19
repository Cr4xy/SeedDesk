"""Tests scripts/socket_table_text_check.py and enforces it via make tree-check: /proc/net/unix can
hold non-text bytes (a build dependency precheck binds one), so reading it as text is refused.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import socket_table_text_check as check  # noqa: E402

TABLE = "/proc/net/unix"


class ReadingTheTableAsTextIsRefused(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = check
    repo_include_path = True
    scanned_cases = [(["a.rs", "b.py", "c.sh", "d.md", *check.OWN_FILES], ["a.rs", "b.py"])]

    def test_rust_that_reads_the_table_as_text_is_refused(self):
        source = f'fn look() {{\n    let table = std::fs::read_to_string("{TABLE}")?;\n}}\n'.encode()
        self.assertEqual(check.findings("crates/a/src/lib.rs", source),
                         [("crates/a/src/lib.rs:2: reads /proc/net/unix as text", check.RULE)])

    def test_python_that_reads_the_table_as_text_is_refused(self):
        for line in (f'rows = Path("{TABLE}").read_text().splitlines()',
                     f"rows = Path('{TABLE}').read_text(encoding='utf-8')",
                     f'with open("{TABLE}") as table:',
                     f'with open("{TABLE}", "r") as table:',
                     f'with open("{TABLE}", mode="rt") as table:',
                     f'with open("{TABLE}", encoding="utf-8") as table:',
                     f'rows = Path("{TABLE}").read_bytes().decode().splitlines()'):
            with self.subTest(line=line):
                self.assertEqual(check.findings("scripts/a.py", f"import os\n{line}\n".encode()),
                                 [("scripts/a.py:2: reads /proc/net/unix as text", check.RULE)])

    def test_rust_that_decodes_the_bytes_strictly_is_refused(self):
        source = f'let table = String::from_utf8(std::fs::read("{TABLE}")?)?;\n'.encode()
        self.assertEqual(check.findings("crates/a/src/lib.rs", source),
                         [("crates/a/src/lib.rs:1: reads /proc/net/unix as text", check.RULE)])

    def test_reading_the_table_as_bytes_passes(self):
        for path, line in (("crates/a/src/lib.rs", f'let table = std::fs::read("{TABLE}")?;'),
                           ("scripts/a.py", f'rows = os.fsdecode(Path("{TABLE}").read_bytes()).splitlines()'),
                           ("scripts/a.py", f'with open("{TABLE}", "rb") as table:'),
                           ("scripts/a.py", f'rows = Path("{TABLE}").read_bytes().decode(errors="surrogateescape")'),
                           ("crates/a/src/lib.rs", f'let table = String::from_utf8_lossy(&std::fs::read("{TABLE}")?);'),
                           ("scripts/a.py", 'text = Path("/proc/net/dev").read_text()')):
            with self.subTest(line=line):
                self.assertEqual(check.findings(path, f"{line}\n".encode()), [])

    def test_a_listed_file_may_keep_its_count_and_must_lower_it(self):
        from unittest import mock
        path = "tools/example/listed_reader.py"
        text = f"rows = Path('{TABLE}').read_text().splitlines()\n".encode()
        with mock.patch.dict(check.LISTED, {path: 1}):
            self.assertEqual(check.findings(path, text), [])
            self.assertEqual(check.findings(path, text * 2)[0][0], f"{path}:1: reads /proc/net/unix as text")
            lowered = check.findings(path, b"rows = []\n")
            self.assertEqual(lowered, [(f"{path}: has 0 such lines, 1 listed",
                                        "the list only shrinks: remove its entry in LISTED "
                                        "(scripts/socket_table_text_check.py)")])

if __name__ == "__main__":
    unittest.main()
