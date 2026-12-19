"""Tests scripts/human_docs_budget.py (enforced by make tree-check): human-facing Markdown must
total <=90 minutes of reading, excluding docs/agents/, AGENTS.md, provenance records, and asset-repo
files.
"""

from __future__ import annotations

import os
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
from human_docs_budget import BUDGET_WORDS, READING_MINUTES, WORDS_PER_MINUTE, counted, scanned, tree_findings, words  # noqa: E402


def _text(count: int) -> bytes:
    return ("word " * count).encode()


class TheBudgetCountsHumanDocumentsOnly(unittest.TestCase):
    def test_the_budget_is_ninety_minutes_of_ordinary_reading(self):
        self.assertEqual((READING_MINUTES, WORDS_PER_MINUTE, BUDGET_WORDS), (90, 240, 21_600))

    def test_human_markdown_anywhere_in_the_tree_is_counted(self):
        for path in ("README.md", "SUPPORT.md", "docs/MUTATOR.md", "apps/paint/NOTES.md", "root/README.md",
                     "crates/seeddesk-ui/src/GUIDE.md"):
            with self.subTest(path=path):
                self.assertTrue(counted(path))

    def test_agent_documents_material_records_and_repositories_are_not(self):
        for path in ("AGENTS.md", "docs/agents/validation.md", "docs/agents/reference/TESTING.md",
                     "third-party/smithay/README.md", "apps/seedterm/third-party/license-evidence/x/README.md",
                     "crates/seeddesk-text/fonts/README.md", "apps/settings/icons/README.md", "apps/x/data/README.md",
                     "apps/paint/fixtures/qr/README.md", "crates/apps/toolkit/src/sample_fixtures/README.md",
                     "app-repositories/our-apps/README.md", "docs/MUTATOR.txt", "docs/notes.markdown"):
            with self.subTest(path=path):
                self.assertFalse(counted(path))

    def test_only_directories_name_material_not_the_file_itself(self):
        self.assertTrue(counted("docs/fonts.md"))
        self.assertTrue(counted("docs/AGENTS.md"))

    def test_words_are_counted_as_wc_counts_them(self):
        self.assertEqual(words(b"one  two\nthree\t`four`\n\n- five"), 6)
        self.assertEqual(words(b""), 0)
        self.assertEqual(words("café naïve".encode()), 2)

    def test_scanned_lists_counted_paths_in_order(self):
        self.assertEqual(scanned(["docs/B.md", "AGENTS.md", "README.md", "docs/agents/x.md", "docs/A.md"]),
                         ["README.md", "docs/A.md", "docs/B.md"])


class TheBudgetReportsAnOverrun(unittest.TestCase):
    def test_documents_within_the_budget_pass(self):
        contents = {"README.md": _text(BUDGET_WORDS - 100), "docs/A.md": _text(100),
                    "docs/agents/reference/HUGE.md": _text(10 * BUDGET_WORDS)}
        self.assertEqual(tree_findings(contents), [])

    def test_an_overrun_names_the_total_the_excess_and_the_largest_documents(self):
        contents = {"README.md": _text(1_000), "docs/A.md": _text(BUDGET_WORDS), "docs/B.md": _text(500),
                    "AGENTS.md": _text(50_000)}
        [(path, finding, rule)] = tree_findings(contents)
        self.assertEqual(path, "docs/A.md")
        self.assertIn(f"{BUDGET_WORDS + 1_500:,} words, 1,500 over its budget of {BUDGET_WORDS:,}", finding)
        self.assertIn(f"docs/A.md {BUDGET_WORDS:,}, README.md 1,000, docs/B.md 500", finding)
        self.assertNotIn("AGENTS.md", finding)
        self.assertIn("docs/agents/reference/", rule)

    def test_the_listing_is_bounded(self):
        contents = {f"docs/D{index:02}.md": _text(BUDGET_WORDS // 10) for index in range(20)}
        [(_path, finding, _rule)] = tree_findings(contents)
        self.assertIn("docs/D07.md", finding)
        self.assertNotIn("docs/D08.md", finding)


if __name__ == "__main__":
    unittest.main()
