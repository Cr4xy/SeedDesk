"""
Tests scripts/dated_comment_check.py (run via make tree-check) and holds the repo to it.
Refuses dates in comments, docstrings, and Markdown prose while keeping string literals, data files,
code spans/blocks, provenance records beside their material, and the Unix epoch.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import dated_comment_check  # noqa: E402
from dated_comment_check import MARKER, RULE, dates, findings  # noqa: E402

# The dates below are assembled, so that this module's own comments and strings carry none the rule would read.
DAY = "2026" + "-11-12"


def lines(path: str, source: str) -> list[int]:

    return [int(finding.split(":")[1]) for finding, _rule in findings(path, source.encode())]


class TheRuleReadsDates(unittest.TestCase):
    def test_every_common_written_form_is_a_date(self):
        for written in (DAY, DAY + "T22:22:48", "12 November 2026", "November 12, 2026", "Nov 12 2026",
                        "Nov. 12, 2026", "12th November 2026", "November 2026", "12.11.2026", "11/12/2026",
                        "2026/11/12"):
            with self.subTest(written=written):
                self.assertEqual(len(dates(f"seen on {written} under load")), 1, written)

    def test_versions_counts_and_the_epoch_are_no_dates(self):
        for text in ("Unicode 18.0.0", "1.99.0-x", "version 2026.11", "May 2026 be".lower(), "20261112",
                     "counted from 1970-01-01", "pass 12 of 2026 runs", "Nov 2026"):
            with self.subTest(text=text):
                self.assertEqual(dates(text), [], text)

    def test_a_code_span_holds_a_value_not_a_date(self):
        self.assertEqual(dates(f"wall time starts at `{DAY} 12:00 UTC`"), [])
        self.assertEqual(dates(f"run ``--since {DAY}`` to see it"), [])
        self.assertEqual(dates(f"seen on {DAY}, see `x`"), [DAY])


class TheRuleReadsCommentsOnly(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = dated_comment_check
    scanned_cases = [(
        ["AGENTS.md", "README.md", "docs/agents/validation.md", "docs/TESTING.md", "scripts/a.py", "Makefile",
         "crates/a/src/lib.rs", "sdscheduler/src/a.cpp", "root/a.sh", "supply-chain/audits.toml",
         "crates/a/fonts/README.md", "apps/x/third-party/spelling/README.md", "third-party/harfrust/src/a.rs",
         "app-repositories/x/src/main.rs",
         "TestJobDefinitions.json", "tests/vm/fixtures.json"],
        ["AGENTS.md", "Makefile", "README.md", "crates/a/src/lib.rs", "docs/TESTING.md",
         "docs/agents/validation.md", "root/a.sh", "scripts/a.py", "sdscheduler/src/a.cpp",
         "supply-chain/audits.toml"],
    )]

    def test_rust_comments_are_read_and_strings_are_not(self):
        source = "\n".join((
            f'let a = "{DAY}"; // fixed on {DAY}',
            f"/// Seen on {DAY}.",
            f'let b = r#"// {DAY}"#;',
            f"let c = 'x'; /* nested /* {DAY} */ still */",
            f"fn f<'a>(x: &'a str) {{}} // {DAY}",
            f'let d = b"\\"// {DAY}";',
            "",
        ))
        self.assertEqual(lines("crates/a/src/lib.rs", source), [1, 2, 4, 5])

    def test_cpp_raw_strings_are_skipped(self):
        source = f'auto s = R"x(// {DAY})x"; // {DAY}\nint n = 1; /* {DAY}\n */\n'
        self.assertEqual(lines("sdscheduler/src/a.cpp", source), [1, 2])

    def test_python_comments_and_docstrings_are_read_and_strings_are_not(self):
        source = "\n".join((
            f'"""Module, seen on {DAY}."""',
            f'VALUE = "{DAY}"  # set on {DAY}',
            "def f():",
            f'    """Changed on {DAY}."""',
            f'    return "{DAY}"',
            "",
        ))
        self.assertEqual(lines("scripts/a.py", source), [1, 2, 4])

    def test_a_docstrings_literal_block_is_code(self):
        source = f'"""Run it so::\n\n    tool --since {DAY}\n\nIt changed on {DAY}.\n"""\n'
        self.assertEqual(lines("scripts/a.py", source), [5])

    def test_hash_comments_skip_quoted_text(self):
        self.assertEqual(lines("scripts/a.sh", f'echo "# {DAY}" # {DAY}\nx=1#{DAY}\n'), [1])
        self.assertEqual(lines("supply-chain/a.toml", f'who = "approved on {DAY}" # {DAY}\nnotes = """\n# {DAY}\n"""\n'),
                         [1])

    def test_a_fenced_block_is_code(self):
        markdown = f"Changed on {DAY}.\n\n```\ntool --since {DAY}\n```\n\nText `{DAY}`.\n"
        self.assertEqual(lines("docs/agents/A.md", markdown), [1])
        rust = f"/// ```\n/// let day = parse({DAY});\n/// ```\n/// Fixed on {DAY}.\nfn f() {{}}\n"
        self.assertEqual(lines("crates/a/src/lib.rs", rust), [4])

    def test_a_kept_date_needs_a_reason(self):
        self.assertEqual(lines("README.md", f"Release on {DAY}. <!-- {MARKER} the planned release -->\n"), [])
        self.assertEqual(lines("README.md", f"Release on {DAY}. <!-- {MARKER} -->\n"), [1])

    def test_the_refusal_names_file_line_date_and_what_to_write(self):
        (found,) = findings("scripts/a.py", f"# failed on {DAY}\n".encode())
        self.assertEqual(found, (f"scripts/a.py:1: dates its text with `{DAY}`; say what the code does and why "
                                 "instead", RULE))
        self.assertIn("without the date", RULE)


if __name__ == "__main__":
    unittest.main()
