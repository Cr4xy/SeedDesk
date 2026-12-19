"""Failed app payloads carried only by proof-free keep-going diagnostics."""

from __future__ import annotations

import json
import re

ENVIRONMENT = "SEEDDESK_VM_FAILED_APP_BUILDS"
_APP = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
_JOB = re.compile(r"[a-zA-Z0-9_-]+\Z")


def decode(value: str | None) -> dict[str, str]:
    """Validate the explicit app-to-failed-job map, never guess from outputs."""
    if value is None:
        return {}
    document = json.loads(value)
    if not isinstance(document, dict) or any(
        not isinstance(app, str) or not _APP.fullmatch(app)
        or not isinstance(job, str) or not _JOB.fullmatch(job)
        for app, job in document.items()
    ):
        raise ValueError("Failed VM application builds must name applications and failed jobs.")
    return document
