"""
Shared contract mixins for `scripts/*_check.py` tests (working-tree compliance, `scanned()`,
unreadable-file findings, and shrinking `LISTED`/`EXISTING` tables) so rule tests cannot drop
assertions.
"""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys
import textwrap
from typing import Any, Mapping, Sequence
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
_SCRIPTS = os.fspath(ROOT / "scripts")
if _SCRIPTS not in sys.path:
    sys.path.insert(0, _SCRIPTS)


def tracked_files(root: Path = ROOT) -> list[str]:
    return subprocess.run(["git", "-C", os.fspath(root), "ls-files"], check=True, capture_output=True,
                          text=True).stdout.split()


class CheckFinderMixin:

    check_module: Any
    default_path: str = ""
    split_finding: bool = True
    dedent_source: bool = True

    def found(self, source: str, path: str | None = None, **kwargs: Any) -> list[str]:
        body = textwrap.dedent(source) if self.dedent_source else source
        target = self.default_path if path is None else path
        pairs = self.check_module.findings(target, body.encode(), **kwargs)
        return [finding.split(": ", 1)[1] if self.split_finding else finding for finding, _rule in pairs]

    def raw_findings(self, source: str | bytes, path: str | None = None, **kwargs: Any) -> list[tuple[str, str]]:
        data = source if isinstance(source, bytes) else (textwrap.dedent(source) if self.dedent_source else source).encode()
        return self.check_module.findings(self.default_path if path is None else path, data, **kwargs)

    def sites(self, source: str, path: str | None = None) -> list[str]:
        target = self.default_path if path is None else path
        return [text for _line, text in self.check_module.sites(target, textwrap.dedent(source))]


class TreeCheckContractMixin(CheckFinderMixin):

    repo_failure_message: str | None = None
    repo_include_path: bool = False
    repo_require_nonempty: bool = False
    repo_check_tracked_gone: bool = False

    def test_repository_holds_to_the_rule(self) -> None:
        if self.repo_require_nonempty:
            self.assertTrue(self.check_module.scanned(tracked_files(ROOT)))
        raw = self.check_module.working_tree_findings(ROOT)
        found = [f"{path}: {finding}" if self.repo_include_path else finding for path, finding, _rule in raw]
        self.assertEqual(found, [], self.repo_failure_message if self.repo_failure_message is not None else "\n".join(found))
        if self.repo_check_tracked_gone:
            self.assertEqual(self.check_module.gone(tracked_files(ROOT)), [])


class ScannedPathsContractMixin:

    check_module: Any
    scanned_cases: Sequence[tuple[Sequence[str], list[str]]] = ()

    def test_scanned_paths(self) -> None:
        self.assertTrue(self.scanned_cases)
        for paths, expected in self.scanned_cases:
            self.assertEqual(self.check_module.scanned(paths), expected)


class UnreadableFileContractMixin:
    """Contract test verifying unreadable inputs become findings rather than silent passes."""

    check_module: Any
    default_path: str = ""
    unreadable_samples: Sequence[bytes | tuple[str, bytes]] = ()
    unreadable_kwargs: Mapping[str, Any] = {}
    unreadable_expected: Sequence[str] | None = None
    unreadable_prefix: str | None = None

    def test_an_unreadable_file_is_a_finding(self) -> None:
        self.assertTrue(self.unreadable_samples)
        for index, sample in enumerate(self.unreadable_samples):
            path, data = sample if isinstance(sample, tuple) else (self.default_path, sample)
            found = self.check_module.findings(path, data, **self.unreadable_kwargs)
            self.assertEqual(len(found), 1, found)
            if self.unreadable_expected is not None:
                self.assertEqual(found[0][0], self.unreadable_expected[index])
            if self.unreadable_prefix is not None:
                self.assertTrue(found[0][0].startswith(self.unreadable_prefix), found)


class ListedCheckContractMixin:
    """Contract tests for shrinking per-file `LISTED` tables (`ListedCheckRule`)."""

    check_module: Any
    default_path: str = ""
    listed_two_sites_source: str = ""
    listed_two_sites_lines: str = ""
    listed_two_unlisted_expected: Sequence[str] | None = None
    listed_clean_source: bytes = b"def nothing():\n    pass\n"
    listed_count_label: str = ""
    listed_self_path: str = ""
    listed_other_path: str = "tests/vm/test_other.py"
    listed_gone_path: str = "tests/vm/test_gone.py"
    listed_non_scanned_path: str = "scripts/gate.py"
    listed_gone_message: str = "a listed file is gone: remove its entry from LISTED"

    def test_listed_counts_only_shrink(self) -> None:
        path = self.default_path
        source = textwrap.dedent(self.listed_two_sites_source).encode()
        self.assertEqual(self.check_module.findings(path, source, {path: 2}), [])
        more = self.check_module.findings(path, source, {path: 1})
        self.assertEqual([finding for finding, _rule in more],
                         [f"{path}: 2 {self.listed_count_label} (lines {self.listed_two_sites_lines}), 1 listed"])
        if self.listed_two_unlisted_expected is not None:
            self.assertEqual([finding for finding, _rule in self.check_module.findings(path, source, {})],
                             list(self.listed_two_unlisted_expected))
        self.assertEqual(
            self.check_module.findings(path, source, {path: 3}),
            [(f"{path}: 2 {self.listed_count_label}, 3 listed",
              f"the list only shrinks: lower its count to 2 in LISTED ({self.listed_self_path})")])
        zero = self.check_module.findings(path, self.listed_clean_source, {path: 1})
        self.assertEqual([finding for finding, _rule in zero], [f"{path}: 0 {self.listed_count_label}, 1 listed"])
        self.assertIn("remove its entry", zero[0][1])

    def test_a_listed_file_that_is_gone_is_named_and_no_tree_finding(self) -> None:
        # A fixture tree a test builds holds none of the listed files: its check must pass.
        other, gone_path = self.listed_other_path, self.listed_gone_path
        self.assertEqual(self.check_module.tree_findings({other: b"x = 1\n"}, {gone_path: 1}), [])
        self.assertEqual(self.check_module.gone([other, self.listed_non_scanned_path], {other: 1, gone_path: 1}),
                         [gone_path])

    def test_the_list_holds_only_real_counts_of_files_the_tree_holds(self) -> None:
        self.assertTrue(all(count > 0 for count in self.check_module.LISTED.values()), self.check_module.LISTED)
        self.assertEqual(self.check_module.gone(self.check_module.working_tree_contents(ROOT)), [],
                         self.listed_gone_message)


class ExistingCheckContractMixin:
    """Contract tests for shrinking `EXISTING` (`path::owner`) tables (`ExistingCheckRule`)."""

    check_module: Any
    existing_path: str = ""
    existing_entry: str = ""
    existing_offending_source: str = ""
    existing_repaired_source: str = ""
    existing_other_path: str = "scripts/other.py"
    existing_gone_message: str | None = None

    def test_an_existing_entry_is_accepted_only_while_it_offends(self) -> None:
        path, entry = self.existing_path, self.existing_entry
        offending = textwrap.dedent(self.existing_offending_source).encode()
        repaired = textwrap.dedent(self.existing_repaired_source).encode()
        with mock.patch.object(self.check_module, "EXISTING", frozenset({entry})):
            self.assertEqual(self.check_module.tree_findings({path: offending}), [])
            self.assertEqual(self.check_module.stale_findings({path: offending}), [])
            expected = [(path, entry, self.check_module.STALE)]
            self.assertEqual(self.check_module.tree_findings({path: repaired}), expected)
            self.assertEqual(self.check_module.stale_findings({path: repaired}), expected)

    def test_a_listed_file_the_tree_does_not_hold_is_named_and_no_tree_finding(self) -> None:
        # Fixture trees hold none of the listed files: tree checks must pass while `gone` names them.
        path, entry = self.existing_path, self.existing_entry
        with mock.patch.object(self.check_module, "EXISTING", frozenset({entry})):
            self.assertEqual(self.check_module.tree_findings({self.existing_other_path: b"x = 1\n"}), [])
            self.assertEqual(self.check_module.stale_findings({}), [])
            self.assertEqual(self.check_module.gone([self.existing_other_path]), [entry])
            self.assertEqual(self.check_module.gone([path]), [])

    def test_every_listed_entry_is_in_a_file_the_repository_holds(self) -> None:
        gone = self.check_module.gone(self.check_module.working_tree_contents(ROOT))
        if self.existing_gone_message is not None:
            self.assertEqual(gone, [], self.existing_gone_message)
        else:
            self.assertEqual(gone, [])
