#!/usr/bin/env python3
"""
Tests parsing restored display layouts from the journal: stopping at connectors can read the prior
session's `requested:false` 1ms before the new `requested:true`.
Also ensures the broker's bare-name event copy (which omits layout fields and can arrive first) is
ignored.
"""

from __future__ import annotations

import inspect
import unittest

from vm_acceptance import desktop_helpers


def _connected(pid: int, output: str, restored: bool) -> str:
    return (
        f"seeddesk[{pid}]: "
        '{"fields":{"event":"output_connected",'
        f'"output":"{output}","width":1280,"height":800,"refresh_mhz":60000,'
        f'"restored":{str(restored).lower()}}}}}'
    )


def _laid_out(pid: int, requested: bool) -> str:
    return (
        f"seeddesk[{pid}]: "
        '{"fields":{"event":"output_layout_changed","outputs":2,'
        f'"requested":{str(requested).lower()}}}}}'
    )


def _copy(pid: int, event: str) -> str:
    """The bare copy of an event the broker writes beside its record."""
    return f"seeddesk[{pid}]: " + '{"fields":{"event":"' + event + '"}}'


PREVIOUS_SESSION = [
    _connected(42727, "Virtual-1", False),
    _connected(42727, "Virtual-2", False),
    _laid_out(42727, False),
]
RESTORED_CONNECTORS = [
    _connected(43238, "Virtual-1", True),
    _connected(43238, "Virtual-2", True),
]


class RestoredSessionLayoutTests(unittest.TestCase):
    def test_the_connectors_alone_do_not_end_the_wait(self) -> None:
        # Exactly the journal the failed gate judged.
        journal = "\n".join(PREVIOUS_SESSION + RESTORED_CONNECTORS)
        self.assertEqual(
            [display["restored"] for display in desktop_helpers.connected_displays(journal)],
            [True, True],
        )
        self.assertFalse(desktop_helpers.restored_session_laid_out(journal))

    def test_the_restored_sessions_own_layout_ends_it(self) -> None:
        journal = "\n".join(
            PREVIOUS_SESSION + RESTORED_CONNECTORS + [_laid_out(43238, True)]
        )
        self.assertTrue(desktop_helpers.restored_session_laid_out(journal))

    def test_an_earlier_sessions_layout_never_counts(self) -> None:
        journal = "\n".join(RESTORED_CONNECTORS[:1] + PREVIOUS_SESSION + RESTORED_CONNECTORS)
        self.assertFalse(desktop_helpers.restored_session_laid_out(journal))

    def test_a_journal_with_no_restored_display_is_not_laid_out(self) -> None:
        self.assertFalse(
            desktop_helpers.restored_session_laid_out("\n".join(PREVIOUS_SESSION))
        )

    def test_a_bare_copy_of_the_layout_does_not_end_the_wait(self) -> None:
        # The copy can reach the journal before the record it copies.
        journal = "\n".join(
            PREVIOUS_SESSION + RESTORED_CONNECTORS + [_copy(43238, "output_layout_changed")]
        )
        self.assertFalse(desktop_helpers.restored_session_laid_out(journal))
        self.assertFalse(desktop_helpers.restored_layout_was_requested(journal))

    def test_the_layout_is_judged_by_its_record_not_its_copy(self) -> None:
        # Exactly the order the failed gate's journal held: the record, then
        # its copy.
        journal = "\n".join(
            PREVIOUS_SESSION
            + RESTORED_CONNECTORS
            + [_laid_out(43238, True), _copy(43238, "output_layout_changed")]
        )
        self.assertTrue(desktop_helpers.restored_session_laid_out(journal))
        self.assertTrue(desktop_helpers.restored_layout_was_requested(journal))

    def test_an_unrequested_last_layout_still_fails_the_check(self) -> None:
        journal = "\n".join(
            RESTORED_CONNECTORS
            + [_laid_out(43238, True), _copy(43238, "output_layout_changed")]
            + [_laid_out(43238, False), _copy(43238, "output_layout_changed")]
        )
        self.assertFalse(desktop_helpers.restored_layout_was_requested(journal))

    def test_the_restart_check_waits_for_that_layout(self) -> None:
        source = inspect.getsource(
            desktop_helpers.verify_arranged_desktop_survives_a_restart
        )
        self.assertIn("restored_session_laid_out(log)", source)
        self.assertIn("restored_layout_was_requested(journal)", source)
