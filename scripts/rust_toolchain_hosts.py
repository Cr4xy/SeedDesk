#!/usr/bin/env python3
"""Install the Rust release an update moves to on every machine that builds it.

A Rust update's program runs in its chat's sandbox, whose rustup store is the
chat's own. The gate's jobs build elsewhere: SDScheduler binds the account's
`~/.rustup` read-only on this computer and the login account's on each gate
runner server, with rustup's automatic installation off. So before the program
starts, the Mutator runs this outside the sandbox, as the account
(`ScriptedTurnProgram::host_preparation`): it installs the newest stable
release, with the profile and components the canonical checkout pins, beside
whatever is installed here and on every enabled server. Nothing builds with it
until a commit pins it.

Servers are reached as SDScheduler reaches them: the person's own OpenSSH
configuration in batch mode, as the login account and without root. A server
that cannot be reached is named and skipped, since SDScheduler places no job
there either. A server that answers and cannot install the release fails the
preparation, because its jobs would fail the gate after all the other work.

Standard output is the chat's voice, one plain sentence a line; what rustup
and SSH print goes to standard error, which the chat shows only on failure.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import rust_toolchain  # noqa: E402
from scripted_turn_support import say  # noqa: E402


SERVERS_SCHEMA = 1
MAX_SERVERS_BYTES = 256 * 1024
#: SDScheduler's own options (`SshConnections::sshBase`): no prompt, no agent
#: forwarding, and a lost connection noticed within about 15 seconds.
SSH = ("ssh", "-T", "-o", "BatchMode=yes", "-o", "ForwardAgent=no", "-o", "LogLevel=ERROR",
       "-o", "ConnectTimeout=5", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3")
#: What ssh itself ends with when it has no connection.
SSH_FAILED = 255
#: Tailscale SSH's browser check connects and then waits without ending. The
#: installation has no such bound: it downloads a few hundred megabytes.
SSH_ANSWER_SECONDS = 30


def servers_file(environment=None) -> Path:
    """The person's server list, where SDScheduler reads it."""

    environment = os.environ if environment is None else environment
    configured = environment.get("XDG_CONFIG_HOME")
    base = Path(configured) if configured else rust_toolchain.trusted_home() / ".config"
    return base / "seeddesk" / "gate-runner-servers.json"


def enabled_servers(path: Path) -> list[str]:

    try:
        with path.open("rb") as stream:
            data = stream.read(MAX_SERVERS_BYTES + 1)
    except FileNotFoundError:
        return []
    except OSError as error:
        raise rust_toolchain.ToolchainError(f"the gate runner server list {path} cannot be read: {error}") from error
    try:
        document = json.loads(data) if len(data) <= MAX_SERVERS_BYTES else None
    except ValueError:
        document = None
    if not isinstance(document, dict) or document.get("schema") != SERVERS_SCHEMA:
        raise rust_toolchain.ToolchainError(f"the gate runner server list {path} cannot be used")
    entries = document.get("servers", [])
    aliases = []
    for entry in entries if isinstance(entries, list) else [None]:
        alias = entry.get("alias") if isinstance(entry, dict) else None
        if not isinstance(alias, str) or not alias or alias.startswith("-"):
            raise rust_toolchain.ToolchainError(f"the gate runner server list {path} cannot be used")
        if entry.get("enabled", True) is True:
            aliases.append(alias)
    return aliases


def server_command(*arguments: str) -> str:
    """The shell line that runs the server's rustup on its login account's
    store, the one SDScheduler binds into that server's jobs."""

    return ('cd / && RUSTUP_AUTO_INSTALL=0 RUSTUP_HOME="$HOME/.rustup" '
            + shlex.join(arguments))


def prepare_server(alias: str, pin: rust_toolchain.Pin, release: str) -> None:
    say(f"Installing Rust {release} on the gate runner server {alias}.")

    def skip(reason: str) -> None:
        print(f"{alias}: {reason}", file=sys.stderr, flush=True)
        say(f"{alias} could not be reached, so Rust {release} was not installed there. Its jobs cannot "
            "build this update until it is.")

    try:
        reached = subprocess.run([*SSH, "--", alias, "true"], stdin=subprocess.DEVNULL, stdout=sys.stderr,
                                 timeout=SSH_ANSWER_SECONDS, check=False)
    except subprocess.TimeoutExpired:
        return skip("the SSH login did not finish; it may be waiting for a sign-in")
    except OSError as error:
        return skip(str(error))
    if reached.returncode != 0:
        return skip(f"ssh ended with {reached.returncode}")
    line = server_command(*rust_toolchain.install_command(pin, release))
    # A compiler that does not run is as missing as one that is not there.
    line += " && " + server_command(*rust_toolchain.rustup_command("run", release, "rustc", "--version"))
    completed = subprocess.run([*SSH, "--", alias, line], stdin=subprocess.DEVNULL, stdout=sys.stderr, check=False)
    if completed.returncode == SSH_FAILED:
        return skip("the SSH connection was lost")
    if completed.returncode != 0:
        raise rust_toolchain.ToolchainError(
            f"Rust {release} could not be installed on the gate runner server {alias}. Install it there, or turn "
            "the server off under Servers in Mutator Settings, then start the update again")


def prepare(root: Path, servers: Path) -> None:

    pin = rust_toolchain.read_pin(root)
    release = rust_toolchain.fetch_published()
    if rust_toolchain.release_key(release) <= rust_toolchain.release_key(pin.release):
        return
    say(f"Installing Rust {release} for your account, beside Rust {pin.release}.")
    environment = rust_toolchain.rustup_environment()

    def run_command(step, command):
        completed = subprocess.run(command, cwd="/", env=environment, stdin=subprocess.DEVNULL,
                                   stdout=sys.stderr, check=False)
        if completed.returncode != 0:
            raise rust_toolchain.ToolchainError(f"rustup failed while {step}")

    rust_toolchain.prepare_toolchain(pin, release, environment, run_command)
    for alias in enabled_servers(servers):
        prepare_server(alias, pin, release)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True)
    arguments = parser.parse_args(argv)
    try:
        prepare(arguments.root.resolve(), servers_file())
    except (rust_toolchain.PinError, rust_toolchain.ToolchainError, OSError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
