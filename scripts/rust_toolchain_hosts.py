#!/usr/bin/env python3
"""Install the Rust release an update moves to on every machine that builds it.

A Rust update's program runs in its chat's sandbox, whose rustup store is the
chat's own. The gate's jobs build elsewhere: SDScheduler binds the account's
`~/.rustup` read-only on this computer and the login account's on each gate
runner server, with rustup's automatic installation off. So before the program
starts, the Mutator runs this outside the sandbox, as the account
(`ScriptedTurnProgram::host_preparation`): it installs the newest stable
release, with the profile, components and any targets the canonical checkout
pins, beside whatever is installed here and on every enabled server. When no
newer release is published, it still ensures any pinned or staged targets
(`rust_toolchain.STAGED_TARGETS`) are present here and on every enabled server.
Nothing builds with a newer release until a commit pins it.

Every launch runs it as well, with `--pinned --cached --best-effort-servers`
(`scripts/run.sh`, `scripts/maintenance_controller.py`), for the release the
checkout pins already. `--cached` reaches only the servers not yet known to
hold exactly that release, profile, components and targets; this computer's own
store is always asked. `--best-effort-servers` reports a server that cannot
install it, because the launch itself needs none.

Servers are reached as SDScheduler reaches them: the person's own OpenSSH
configuration in batch mode, as the login account and without root. A server
that cannot be reached is named and skipped, since SDScheduler places no job
there either. Otherwise a server that answers and cannot install the release
fails the preparation, because its jobs would fail the gate after all the other
work.

Standard output is the chat's voice, one plain sentence a line; what rustup
and SSH print goes to standard error, which the chat shows only on failure.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import hashlib
import json
import os
from pathlib import Path
import secrets
import shlex
import stat
import subprocess
import sys


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import atomic_file  # noqa: E402
import rust_toolchain  # noqa: E402
from scripted_turn_support import say  # noqa: E402


SERVERS_SCHEMA = 1
MAX_SERVERS_BYTES = 256 * 1024
SYNCED_SCHEMA = 1
MAX_SYNCED_BYTES = 256 * 1024
#: SDScheduler's own options (`SshConnections::sshBase`): no prompt, no agent
#: forwarding, and a lost connection noticed within about 15 seconds.
SSH = ("ssh", "-T", "-o", "BatchMode=yes", "-o", "ForwardAgent=no", "-o", "LogLevel=ERROR",
       "-o", "ConnectTimeout=5", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3")
#: What ssh itself ends with when it has no connection.
SSH_FAILED = 255
#: Tailscale SSH's browser check connects and then waits without ending. The
#: installation has no such bound: it downloads a few hundred megabytes.
SSH_ANSWER_SECONDS = 30


def xdg_directory(variable: str, fallback: str, environment=None) -> Path:
    """The directory `variable` names. A relative one is ignored, as SDScheduler and the XDG
    specification do: it would lie wherever this happened to run."""

    configured = (os.environ if environment is None else environment).get(variable)
    if configured and Path(configured).is_absolute():
        return Path(configured)
    return rust_toolchain.trusted_home() / fallback


def servers_file(environment=None) -> Path:
    """The person's server list, where SDScheduler reads it."""

    return xdg_directory("XDG_CONFIG_HOME", ".config", environment) / "seeddesk" / "gate-runner-servers.json"


def synced_file(environment=None) -> Path:
    """Which servers were last seen holding the pin, for `--cached`."""

    return xdg_directory("XDG_CACHE_HOME", ".cache", environment) / "seeddesk" / "rust-toolchain-hosts-synced.json"


def enabled_servers(path: Path) -> list[str]:

    return read_servers(path)[0]


def read_servers(path: Path) -> tuple[list[str], str]:
    """The enabled servers' aliases, and the digest of the list they were read from."""

    try:
        with path.open("rb") as stream:
            data = stream.read(MAX_SERVERS_BYTES + 1)
    except FileNotFoundError:
        return [], ""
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
    return aliases, hashlib.sha256(data).hexdigest()


@dataclasses.dataclass
class Synced:
    """The servers verified to hold one exact pin. A server list that changed in any way, or a
    record that cannot be used, starts empty: the cost is asking each server once more."""

    path: Path
    servers_file: str
    servers_digest: str
    servers: dict[str, object] = dataclasses.field(default_factory=dict)

    @classmethod
    def read(cls, path: Path, servers_file: Path, servers_digest: str) -> Synced:
        synced = cls(path, str(servers_file), servers_digest)
        try:
            # Neither a link nor a pipe at this name is ever followed or waited on.
            descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
            with os.fdopen(descriptor, "rb") as stream:
                if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                    return synced
                data = stream.read(MAX_SYNCED_BYTES + 1)
            document = json.loads(data) if len(data) <= MAX_SYNCED_BYTES else None
        except (OSError, ValueError):
            return synced
        if (isinstance(document, dict) and document.get("schema") == SYNCED_SCHEMA
                and document.get("servers_file") == synced.servers_file
                and document.get("servers_digest") == servers_digest
                and isinstance(document.get("servers"), dict)):
            synced.servers = document["servers"]
        return synced

    @staticmethod
    def entry(pin: rust_toolchain.Pin) -> dict[str, object]:
        return {"release": pin.release, "profile": pin.profile,
                "components": list(pin.components), "targets": list(pin.targets)}

    def holds(self, alias: str, pin: rust_toolchain.Pin) -> bool:
        return self.servers.get(alias) == self.entry(pin)

    def note(self, alias: str, pin: rust_toolchain.Pin, verified: bool) -> None:
        # Another launch may have verified other servers since this one read the record.
        self.servers = self.read(self.path, Path(self.servers_file), self.servers_digest).servers
        before = dict(self.servers)
        if verified:
            self.servers[alias] = self.entry(pin)
        else:
            self.servers.pop(alias, None)
        if self.servers == before:
            return
        try:
            self.write()
        except OSError as error:
            print(f"{self.path} could not be written, so the next launch asks {alias} again: {error}",
                  file=sys.stderr, flush=True)

    def write(self) -> None:
        """Replaces the record at exactly its own name: `atomic_file` alone would replace the file
        a symbolic link there names."""

        self.path.parent.mkdir(parents=True, exist_ok=True)
        if not stat.S_ISDIR(self.path.parent.lstat().st_mode):
            raise OSError(f"{self.path.parent} is a symbolic link")
        if os.path.lexists(self.path) and not stat.S_ISREG(self.path.lstat().st_mode):
            raise OSError("something other than a regular file has its name")
        staged = self.path.with_name(f".{self.path.name}.{secrets.token_hex(6)}.staged")
        try:
            atomic_file.write_text(staged, json.dumps({
                "schema": SYNCED_SCHEMA,
                "servers_file": self.servers_file,
                "servers_digest": self.servers_digest,
                "servers": self.servers,
            }, indent=2, sort_keys=True) + "\n", encoding="utf-8")
            os.replace(staged, self.path)
        except BaseException:
            with contextlib.suppress(FileNotFoundError):
                os.unlink(staged)
            raise


def server_command(*arguments: str) -> str:
    """The shell line that runs the server's rustup on its login account's
    store, the one SDScheduler binds into that server's jobs."""

    return ('cd / && RUSTUP_AUTO_INSTALL=0 RUSTUP_HOME="$HOME/.rustup" '
            + shlex.join(arguments))


def server_pin_check_command(pin: rust_toolchain.Pin, release: str) -> str:
    """The shell check proving `release` and every target in `pin.targets` are installed in the
    server's login account store."""

    checks = [server_command(*rust_toolchain.rustup_command("run", release, "rustc", "--version"))]
    if pin.targets:
        listing = server_command(
            *rust_toolchain.rustup_command("target", "list", "--installed", "--toolchain", release)
        )
        target_checks = " && ".join(
            f'printf "%s\\n" "$_targets" | grep -Fx -- {shlex.quote(target)} >/dev/null'
            for target in pin.targets
        )
        checks.append(f'_targets=$({listing}) && {target_checks}')
    return " && ".join(checks)


def server_components_command(pin: rust_toolchain.Pin, release: str) -> str:
    """The shell check that every pinned component is installed. rustup lists most of them with
    the host triple appended, so it only ever decides whether to run the installation."""

    listing = server_command(
        *rust_toolchain.rustup_command("component", "list", "--installed", "--toolchain", release))
    return " && ".join([f"_components=$({listing})", *(
        f'printf "%s\\n" "$_components" | grep -E {shlex.quote(f"^{component}(-|$)")} >/dev/null'
        for component in pin.components)])


def prepare_server(alias: str, pin: rust_toolchain.Pin, release: str, *,
                   only_if_incomplete: bool = False) -> bool:
    """Installs the release on one server; False when the server could not be reached."""

    if only_if_incomplete:
        say(f"Ensuring Rust {release} and its pinned targets are installed on the gate runner server {alias}.")
    else:
        say(f"Installing Rust {release} on the gate runner server {alias}.")

    def skip(reason: str) -> bool:
        print(f"{alias}: {reason}", file=sys.stderr, flush=True)
        say(f"{alias} could not be reached, so Rust {release} was not installed there. Its jobs cannot "
            "build with that release until it is.")
        return False

    try:
        reached = subprocess.run([*SSH, "--", alias, "true"], stdin=subprocess.DEVNULL, stdout=sys.stderr,
                                 timeout=SSH_ANSWER_SECONDS, check=False)
    except subprocess.TimeoutExpired:
        return skip("the SSH login did not finish; it may be waiting for a sign-in")
    except OSError as error:
        return skip(str(error))
    if reached.returncode != 0:
        return skip(f"ssh ended with {reached.returncode}")
    install = server_command(*rust_toolchain.install_command(pin, release))
    # A compiler that does not run (or lacks a pinned target) is as missing as one that is not there.
    check = server_pin_check_command(pin, release)
    if only_if_incomplete:
        read_only_check = f'test -f "$HOME/.rustup/settings.toml" && {check}'
        if pin.components:
            read_only_check += f" && {server_components_command(pin, release)}"
        line = f"({read_only_check}) || ({install} && {check})"
    else:
        line = install + " && " + check
    completed = subprocess.run([*SSH, "--", alias, line], stdin=subprocess.DEVNULL, stdout=sys.stderr, check=False)
    if completed.returncode == SSH_FAILED:
        return skip("the SSH connection was lost")
    if completed.returncode != 0:
        raise rust_toolchain.ToolchainError(
            f"Rust {release} could not be installed on the gate runner server {alias}. Install it there, or turn "
            "the server off under Servers in Mutator Settings, then try again")
    return True


def prepare_pinned_servers(pin: rust_toolchain.Pin, servers: Path, *, synced_path: Path | None,
                           cached: bool, best_effort: bool) -> None:
    """Ensures every enabled server holds `pin`; `cached` skips those recorded as holding it."""

    try:
        aliases, digest = read_servers(servers)
    except rust_toolchain.ToolchainError as error:
        if not best_effort:
            raise
        print(f"{error}, so no gate runner server was prepared.", file=sys.stderr, flush=True)
        return
    synced = Synced.read(synced_path or synced_file(), servers, digest)
    for alias in aliases:
        if cached and synced.holds(alias, pin):
            continue
        try:
            verified = prepare_server(alias, pin, pin.release, only_if_incomplete=True)
        except rust_toolchain.ToolchainError as error:
            synced.note(alias, pin, False)
            if not best_effort:
                raise
            print(f"{error}. SeedDesk starts without it.", file=sys.stderr, flush=True)
            continue
        synced.note(alias, pin, verified)


def prepare(root: Path, servers: Path, *, pinned_only: bool = False, cached: bool = False,
            best_effort_servers: bool = False, synced_path: Path | None = None) -> None:

    named = rust_toolchain.read_pin(root)
    pin = rust_toolchain.staged_pin(named)
    environment = rust_toolchain.rustup_environment()

    def run_command(step, command):
        completed = subprocess.run(command, cwd="/", env=environment, stdin=subprocess.DEVNULL,
                                   stdout=sys.stderr, check=False)
        if completed.returncode != 0:
            raise rust_toolchain.ToolchainError(f"rustup failed while {step}")

    if pinned_only:
        if not rust_toolchain.pin_complete(pin, environment):
            say(f"Preparing Rust {pin.release} and its targets for your account.")
            rust_toolchain.prepare_for_launch(named, environment, run_command)
        prepare_pinned_servers(pin, servers, synced_path=synced_path, cached=cached,
                               best_effort=best_effort_servers)
        return

    release = rust_toolchain.fetch_published()
    if rust_toolchain.release_key(release) <= rust_toolchain.release_key(pin.release):
        if not pin.targets:
            return
        if not rust_toolchain.pin_complete(pin, environment):
            say(f"Completing Rust {pin.release}'s pinned targets for your account.")
            rust_toolchain.prepare_toolchain(pin, pin.release, environment, run_command)
        for alias in enabled_servers(servers):
            prepare_server(alias, pin, pin.release, only_if_incomplete=True)
        return

    say(f"Installing Rust {release} for your account, beside Rust {pin.release}.")
    rust_toolchain.prepare_toolchain(pin, release, environment, run_command)
    for alias in enabled_servers(servers):
        prepare_server(alias, pin, release)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument(
        "--pinned",
        action="store_true",
        help="ensure the checkout's currently pinned release and targets are installed without checking for a newer release",
    )
    parser.add_argument(
        "--cached",
        action="store_true",
        help="with --pinned, skip the servers already verified to hold exactly this pin",
    )
    parser.add_argument(
        "--best-effort-servers",
        action="store_true",
        help="with --pinned, report a server that cannot install the release instead of failing",
    )
    arguments = parser.parse_args(argv)
    if not arguments.pinned and (arguments.cached or arguments.best_effort_servers):
        parser.error("--cached and --best-effort-servers need --pinned")
    if os.geteuid() == 0:
        print("The Rust toolchain belongs to the account that builds SeedDesk; run this without sudo.", file=sys.stderr)
        return 1
    # A Merge Manager validation has a protected store of its own, and a Test Worker Pool job reads
    # every store read-only.
    if arguments.pinned and (os.environ.get("SEEDDESK_MERGE_TOOLCHAIN_ROOT") or os.environ.get("SEEDDESK_JOB_ID")):
        return 0
    try:
        prepare(arguments.root.resolve(), servers_file(), pinned_only=arguments.pinned,
                cached=arguments.cached, best_effort_servers=arguments.best_effort_servers)
    except (rust_toolchain.PinError, rust_toolchain.ToolchainError, OSError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
