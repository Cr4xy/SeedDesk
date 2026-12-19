#!/usr/bin/python3 -I
"""Package-owned VT9 login entry; user programs are selected and run as that user."""

from __future__ import annotations

import json
import os
from pathlib import Path
import pwd
import sys
import tempfile

UNIT_PATH = "usr/lib/systemd/system/seeddesk-login@.service"
ENTRY_PATH = "usr/lib/seeddesk/console-login"
RULE_PATH = "usr/share/polkit-1/rules.d/60-seeddesk-console-login.rules"
PROGRAM_RECORD = ".local/state/seeddesk/session-program"

from root_package_client import call

def files(*args, **kwargs):
    return call("host_console_login", "files", *args, **kwargs)


def select_program(home: Path, program: Path) -> None:
    """Publish one account-owned pointer, after privilege drop, without shell code."""
    if not program.is_absolute() or "\n" in os.fspath(program):
        raise ValueError("The SeedDesk session program must have an absolute path.")
    record = home / PROGRAM_RECORD
    record.parent.mkdir(parents=True, exist_ok=True)
    # Renaming a sibling file preserves the old selection until the new one is
    # complete. Every operation here has only the desktop account's authority.
    descriptor, temporary = tempfile.mkstemp(prefix=".session-program-", dir=record.parent)
    staged = Path(temporary)
    try:
        with os.fdopen(descriptor, "w") as output:
            output.write(os.fspath(program) + "\n")
        staged.replace(record)
    finally:
        staged.unlink(missing_ok=True)


def main(arguments: list[str] | None = None) -> int:
    if arguments is None:
        arguments = sys.argv[1:]
    if os.geteuid() == 0:
        raise ValueError("SeedDesk's console login entry runs as the desktop account, never as root.")
    # NSS, rather than inherited HOME or XDG variables, chooses the account.
    home = Path(pwd.getpwuid(os.geteuid()).pw_dir)
    if len(arguments) == 2 and arguments[0] == "--select":
        select_program(home, Path(arguments[1]))
        return 0
    # Login dispatch is the package-owned implementation, including the
    # protected mode reader. This tooling entry only publishes selections.
    program = Path("/") / ENTRY_PATH
    os.execv(program, [os.fspath(program), *arguments])
    return 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError) as error:
        print(f"SeedDesk could not open its console login: {error}. "
              "Run sudo make run-fast from your SeedDesk checkout.", file=sys.stderr)
        raise SystemExit(1)
