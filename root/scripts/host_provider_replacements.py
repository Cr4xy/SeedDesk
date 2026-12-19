"""Consent for, and the targets of, explicitly declared conflicting host providers."""
from __future__ import annotations

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import host_requirements as requirements

CONSENT_OPTION = "--replace-crash-handler"
NOTICE = (
    "SeedDesk needs systemd's crash recording. Installing systemd-coredump replaces "
    "Ubuntu's apport-core-dump-handler for every program on this computer while "
    "SeedDesk is installed. Ubuntu's own crash reports and 'System program problem "
    "detected' dialogs stop for crashing native programs. Uninstalling SeedDesk puts "
    "apport-core-dump-handler back."
)


def consent(*, accepted=False, input=None, output=None):
    input = sys.stdin if input is None else input
    output = sys.stdout if output is None else output
    print(NOTICE, file=output, flush=True)
    if accepted:
        return
    if input.isatty() and output.isatty():
        print("Replace the crash handler? Type yes to continue: ", end="", file=output, flush=True)
        if input.readline().strip() == "yes":
            return
    raise requirements.RequirementsError(
        f"Nothing was changed. Replacement needs an explicit yes in a terminal, or {CONSENT_OPTION} for an unattended install. {NOTICE}")


def replacement_targets(profile, tier):
    packages = profile.in_tiers(requirements.tiers_for(tier))
    names = [name for p in packages for name in p.replaces]
    if not names:
        return []
    present = requirements.installed_packages(names, backend=profile.backend)
    return [(p.name, name) for p in packages for name in p.replaces if name in present]
