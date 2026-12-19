"""Fresh-prompt fence for raw-guest lock/wake sequences (presses Return and waits for the PAM
password prompt). Kept separate from the migrated PAM-unlock body because that module's boundary
admits only data and operation imports.
"""
from __future__ import annotations

from .core import require
from .journal import await_journal_event, journal_event_count, journal_snapshot
from .keyboard import press_key


def begin_unlock(guest) -> None:
    """Wait for a fresh password question, fenced before Return is pressed."""
    baseline = journal_snapshot(guest)
    # Only the password asks the field anything; the fingerprint and
    # security-key checks beside it log prompts of their own.
    before = journal_event_count(
        baseline, "session_authentication_prompt", credential="password"
    )
    press_key(guest, "ret")
    prompts = await_journal_event(
        guest, "session_authentication_prompt", before + 1, credential="password"
    )
    require(
        len(prompts) > before and prompts[-1].get("style") == "masked",
        "the dedicated PAM service did not ask for the guest password",
        "inspect the configured seeddesk-unlock service and helper outcome",
        "journalctl -t seeddesk -o cat | grep session_authentication",
    )
