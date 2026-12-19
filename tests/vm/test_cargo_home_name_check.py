"""Tests scripts/cargo_home_name_check.py: scripts/cargo.sh creates each Cargo command's private
home under /tmp, compiler-input witnesses match it only while build_inputs.PRIVATE_CARGO_HOME
recognizes that name, and make tree-check rejects mismatches.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import cargo_home_name_check  # noqa: E402
from cargo_home_name_check import RULE, findings  # noqa: E402


def _wrapper(*assignments: str) -> bytes:
    lines = ["#!/bin/sh", "INVOKING_UID=$(/usr/bin/id -u)"]
    lines += [f'PRIVATE_CARGO_HOME=$(/usr/bin/mktemp -d "{template}")' for template in assignments]
    lines += ['exec 9<"$PRIVATE_CARGO_HOME"', ""]
    return "\n".join(lines).encode()


class TheCheckerReadsTheWrappersCargoHome(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = cargo_home_name_check
    scanned_cases = [(
        ["scripts/cargo.sh", "scripts/build_inputs.py", "root/scripts/cargo.sh", "tests/vm/cargo.sh"],
        ["scripts/cargo.sh"],
    )]

    def test_the_wrappers_own_template_is_recognised(self):
        self.assertEqual(findings("scripts/cargo.sh", _wrapper("/tmp/seeddesk-cargo-home.$INVOKING_UID.XXXXXXXXXXXX")), [])

    def test_a_home_made_elsewhere_or_named_otherwise_is_refused(self):
        for template in ("${TMPDIR:-/tmp}/seeddesk-cargo-home.$INVOKING_UID.XXXXXXXXXXXX",
                         "/var/tmp/seeddesk-cargo-home.$INVOKING_UID.XXXXXXXXXXXX",
                         "/tmp/seeddesk-cargo-home.$INVOKING_UID.XXXXXXXX",
                         "/tmp/seeddesk-cargo.$INVOKING_UID.XXXXXXXXXXXX"):
            with self.subTest(template=template):
                found = findings("scripts/cargo.sh", _wrapper(template))
                self.assertEqual(len(found), 1, found)
                self.assertIn(f"scripts/cargo.sh:3: makes its Cargo home as {template!r}", found[0][0])
                self.assertEqual(found[0][1], RULE)

    def test_a_wrapper_without_exactly_one_home_is_refused(self):
        for assignments in ((), ("/tmp/seeddesk-cargo-home.$INVOKING_UID.XXXXXXXXXXXX",) * 2):
            with self.subTest(homes=len(assignments)):
                found = findings("scripts/cargo.sh", _wrapper(*assignments))
                self.assertEqual([finding for finding, _rule in found],
                                 [f"scripts/cargo.sh: sets PRIVATE_CARGO_HOME from {len(assignments)} "
                                  '`mktemp -d "..."` lines, not one'])


if __name__ == "__main__":
    unittest.main()
