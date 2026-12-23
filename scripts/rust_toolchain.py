#!/usr/bin/env python3
"""The exact Rust release SeedDesk builds with, and what Rust has released since.

`rust-toolchain.toml` at the top of a checkout names one stable release, the
profile it is installed with, its extra components and any extra targets. `scripts/cargo.sh`
reads the same `channel` line and names that release in every rustup call, so
the compiler is part of the commit rather than of whichever machine builds it:
a gate keys its proofs on the compiler its own tree pins, and a newer release
reaches SeedDesk only through a commit that changes the pin.

`scripts/cargo.sh` refuses a checkout without the file, because it is what
builds. The reader here (`checkout_toolchain`) instead describes such a tree as
built with `stable`, which is what every tree from before the pin did, so a
base, a fixture or an old revision is keyed and observed truthfully while a
build of it still cannot start. A file that names no exact release is refused
by both.

This module is the one reader and writer of that file for Python, and owns the
rest of what a pinned toolchain needs:

- `install` installs the checkout's pinned release with its profile,
  components and targets, and the staged targets (`STAGED_TARGETS`), beside
  every other installed toolchain. `scripts/cargo.sh install-toolchain` runs it.
- `scan` is what the Mutator's background scan runs over the canonical
  checkout: it compares the pin with the newest stable release Rust has
  published and writes the notice the desktop shows as a warning, whose press
  prepares the Rust upgrade chat (`scripts/rust_toolchain_upgrade_turn.py`).

The published release is read from the manifest rustup itself reads for the
`stable` channel, fetched with curl over HTTPS only. The server is asked hours
apart, and its last answer is kept in a small record of its own, so an offline
machine keeps the last answer it had and an ask that failed is not repeated
for an hour. The notice says when the server last answered (`checked_unix`),
so the desktop never shows an answer days old as if it were current.

Nothing here runs rustup against a store that lacks its settings file, because
rustup writes one into a store that has none: a machine without a toolchain
store belongs to somebody using SeedDesk without developing it.

It also owns the toolchain selector every Python caller runs rustup through,
`rustup_command`. SeedDesk trusts only a root-owned rustup its distribution
package installed, never an executable from the account. The known locations
are data, in `config/rustup-selector.json`, in preference order: Ubuntu, Mint
and Arch install `/usr/bin/rustup`; Fedora's package installs only
`/usr/bin/rustup-init`, the same multi-call program, which acts as rustup when
its `argv[0]` is `rustup`. Under its own name it is the installer that puts an
account-writable rustup into `~/.cargo/bin`, so a candidate whose name is not
`rustup` is refused when the file is read. Each location is checked by the
protected-path walk of `private_pulse_server.verified_path`; only absence moves
on to the next. `scripts/cargo.sh` asks `selector` for the same choice, and
the Merge Manager compiles the same file in.
"""

from __future__ import annotations

# fixture-dependency: rust-toolchain.toml
# fixture-dependency: config/rustup-selector.json

import argparse
from dataclasses import dataclass, replace
import json
import os
from pathlib import Path
import pwd
import re
import subprocess
import sys
import time
import tomllib


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import atomic_file  # noqa: E402
import private_pulse_server  # noqa: E402


PIN_FILE = "rust-toolchain.toml"
#: What a tree from before the pin built with: `scripts/cargo.sh` then ran
#: `rustup run stable`. Keying such a tree under this name is what lets a
#: commit that pins the very release `stable` already is make nothing pending.
LEGACY_TOOLCHAIN = "stable"
# The installed-tool selector is machinery configuration; read_pin takes the checkout.
#: The ordered rustup candidates, as data the Merge Manager compiles in too.
SELECTOR_FILE = _SCRIPTS_DIRECTORY.parent / "config" / "rustup-selector.json"
SELECTOR_SCHEMA = 1
#: The only name a selector may run under: anything else is not rustup.
SELECTOR_NAME = "rustup"
#: bash -p keeps BASH_ENV and exported functions out while exec -a sets argv0; on Linux/Fedora
#: multi-call rustup-init lacks /usr/bin/rustc proxies so `run <toolchain>` prepends toolchain bin
#: to PATH.
#: Keep ARGV0_SCRIPT one line because Selector.lines() feeds scripts/cargo.sh's line-by-line read.
ARGV0_LAUNCHERS = ("/usr/bin/bash",)
ARGV0_SCRIPT = (
    'if [ "${2-}" = run ]; then case "${3-}" in ""|-*) ;; '
    '*) _r=$(RUSTUP_AUTO_INSTALL=0 exec -a "$0" "$1" which --toolchain "$3" rustc 2>/dev/null) '
    '&& [ -n "$_r" ] && [ "${_r%/*}" != "$_r" ] '
    '&& case ":${PATH-}:" in *:"${_r%/*}":*) ;; *) PATH="${_r%/*}${PATH:+:$PATH}"; export PATH ;; esac ;; '
    'esac; fi; exec -a "$0" "$@"'
)
CURL = "/usr/bin/curl"
PATH = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
MAX_PIN_BYTES = 16 * 1024
#: The one line `scripts/cargo.sh` reads the release from, with the same
#: pattern its `sed` applies, so the two readers cannot disagree.
CHANNEL_LINE = re.compile(r'^channel = "([0-9]+\.[0-9]+\.[0-9]+)"$', re.MULTILINE)
RELEASE = re.compile(r"\A([0-9]+)\.([0-9]+)\.([0-9]+)\Z")
PROFILES = frozenset({"minimal", "default", "complete"})
COMPONENT = re.compile(r"\A[a-z0-9][a-z0-9-]{0,63}\Z")
TARGET = re.compile(r"\A[a-z0-9][a-z0-9_-]{0,63}\Z")
#: Targets every installation adds although no pin names them yet. A gate reads
#: the account's store read-only, so a commit that pins a new target can pass
#: only where that target is already installed: a target is listed here first,
#: launches install it on every machine that builds, and the commit that pins it
#: empties this list again. Only installing reads it. No check, build or proof
#: key asks for a target the pin does not name.
STAGED_TARGETS: tuple[str, ...] = ()

#: Where rustup itself reads what the `stable` channel currently is.
#: rolling by design: it names whichever release is current.
RELEASE_MANIFEST_URL = "https://static.rust-lang.org/dist/channel-rust-stable.toml"
RELEASE_CONNECT_SECONDS = 20
RELEASE_TRANSFER_SECONDS = 60
#: The manifest lists every artefact of every target and is about a megabyte.
MAX_MANIFEST_BYTES = 4 * 1024 * 1024
#: How long after an answer the server is asked again. Stable releases come
#: out six weeks apart, so noticing one a few hours late costs nothing.
RELEASE_REFRESH_SECONDS = 6 * 60 * 60
RELEASE_RETRY_SECONDS = 60 * 60
RECORD_SCHEMA = 1
MAX_RECORD_BYTES = 4 * 1024
NOTICE_SCHEMA = 1
#: rustup answers a version question in milliseconds; this catches one that
#: hangs. Installing downloads a few hundred megabytes and has no such bound.
RUSTUP_ANSWER_SECONDS = 60


class PinError(ValueError):
    """A checkout's `rust-toolchain.toml` names no exact release this can use."""


class ToolchainError(RuntimeError):
    """rustup or the release server did not answer as needed."""


class SelectorUnavailable(OSError):
    """No protected rustup is installed, or an installed one is not protected.

    An `OSError`, as running a missing `/usr/bin/rustup` raised before, so
    callers that report a failed rustup start keep doing so."""


class SelectorAbsent(SelectorUnavailable):
    """None of the known locations holds a rustup: the package is missing."""


@dataclass(frozen=True)
class Candidate:

    path: str
    argv0: str | None = None


@dataclass(frozen=True)
class Selector:

    path: str
    argv0: str | None = None
    launcher: str | None = None

    def command(self, *arguments: str) -> list[str]:

        if self.argv0 is None:
            return [self.path, *arguments]
        return [self.launcher, "-p", "-c", ARGV0_SCRIPT, self.argv0, self.path, *arguments]

    def lines(self) -> str:
        """What `selector` prints for `scripts/cargo.sh`: the path, the name
        it runs under, the launcher and its script, one per line, the last
        three empty for a selector that runs under its own name."""

        if self.argv0 is None:
            return f"{self.path}\n\n\n\n"
        return f"{self.path}\n{self.argv0}\n{self.launcher}\n{ARGV0_SCRIPT}\n"


def parse_selector(text: str) -> tuple[Candidate, ...]:
    """Parses config/rustup-selector.json candidates in order; each must be a clean absolute path
    running as "rustup" (under its own name or argv0).
    """

    try:
        document = json.loads(text)
    except ValueError as error:
        raise SelectorUnavailable(f"the Rust toolchain selector list is not JSON: {error}") from error
    if (not isinstance(document, dict) or set(document) != {"schema", "candidates"}
            or document["schema"] != SELECTOR_SCHEMA
            or not isinstance(document["candidates"], list) or not document["candidates"]):
        raise SelectorUnavailable("the Rust toolchain selector list must hold its schema and its candidates")
    candidates = []
    for entry in document["candidates"]:
        if not isinstance(entry, dict) or not set(entry) <= {"path", "argv0"} or "path" not in entry:
            raise SelectorUnavailable("each Rust toolchain selector candidate names its path, and may name its argv0")
        path, argv0 = entry["path"], entry.get("argv0")
        if (not isinstance(path, str) or not path.startswith("/") or os.path.normpath(path) != path
                or "\n" in path):
            raise SelectorUnavailable(f"Rust toolchain selector candidate {path!r} is not a clean absolute path")
        if (argv0 if argv0 is not None else Path(path).name) != SELECTOR_NAME:
            raise SelectorUnavailable(
                f"Rust toolchain selector candidate {path} would not run as {SELECTOR_NAME}")
        candidates.append(Candidate(path, argv0 if argv0 != Path(path).name else None))
    return tuple(candidates)


def selector_document() -> object:
    """The candidate list exactly as `config/rustup-selector.json` holds it,
    for a program that cannot read this checkout, such as the gate-runner probe."""

    text = SELECTOR_FILE.read_text(encoding="utf-8")
    parse_selector(text)
    return json.loads(text)


def _verified(path: str, label: str, verify) -> str | None:

    try:
        verify([path], label=label, absent=f"no {label} is installed at")
    except private_pulse_server.ExecutableAbsent:
        return None
    except (ValueError, private_pulse_server.ExecutableBroken) as error:
        raise SelectorUnavailable(f"{error}; SeedDesk runs only a root-owned rustup from the system package") from error
    return path


def select(candidates: tuple[Candidate, ...] | None = None, *,
           verify=private_pulse_server.verified_path) -> Selector:
    """
    Returns the first verified candidate and launcher; refuses rather than falling back on an unsafe
    candidate so tampering isn't masked.
    Runs the candidate path itself, never its resolved symlink target, so multi-call links keep
    their chosen argv0.
    """

    if candidates is None:
        try:
            candidates = parse_selector(SELECTOR_FILE.read_text(encoding="utf-8"))
        except OSError as error:
            if isinstance(error, SelectorUnavailable):
                raise
            raise SelectorUnavailable(f"cannot read {SELECTOR_FILE}: {error}") from error
    for candidate in candidates:
        if _verified(candidate.path, "Rust toolchain selector", verify) is None:
            continue
        if candidate.argv0 is None:
            return Selector(candidate.path)
        for launcher in ARGV0_LAUNCHERS:
            if _verified(launcher, "shell that names the Rust toolchain selector", verify) is not None:
                return Selector(candidate.path, candidate.argv0, launcher)
        raise SelectorUnavailable(
            f"{candidate.path} must run as {candidate.argv0}, and none of {', '.join(ARGV0_LAUNCHERS)} is installed")
    raise SelectorAbsent(
        "no protected Rust toolchain selector is installed at " + ", ".join(c.path for c in candidates))


def rustup_command(*arguments: str) -> list[str]:

    return select().command(*arguments)


def run_path(toolchain_bin: Path | str, path: str = PATH, selector: Selector | None = None) -> str:
    """On Linux `rustup run` only prepends CARGO_HOME/bin; Fedora's multi-call `rustup-init` lacks
    rustc/cargo proxies, so `toolchain_bin` must precede PATH when `selector.argv0` is set.
    """

    selector = select() if selector is None else selector
    return path if selector.argv0 is None else f"{toolchain_bin}:{path}"


@dataclass(frozen=True)
class Pin:

    release: str
    profile: str
    components: tuple[str, ...]
    targets: tuple[str, ...] = ()


def desired_targets(pin: Pin) -> tuple[str, ...]:
    """What an installation adds: the pin's targets, then the staged ones it does not name."""

    return tuple(dict.fromkeys((*pin.targets, *STAGED_TARGETS)))


def staged_pin(pin: Pin) -> Pin:
    """`pin` with every target an installation adds, for asking whether one is still due."""

    return replace(pin, targets=desired_targets(pin))


def release_key(release: str) -> tuple[int, int, int]:

    match = RELEASE.match(release)
    if match is None:
        raise PinError(f"{release!r} is not an exact stable Rust release such as 1.97.1")
    major, minor, patch = (int(part) for part in match.groups())
    return major, minor, patch


def parse_pin(text: str) -> Pin:
    """Refuses anything except a single exact stable release in rust-toolchain.toml; channel names,
    dated/custom toolchains, or duplicate channel lines would let the compiler drift without
    changing the pin.
    """

    try:
        document = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise PinError(f"{PIN_FILE} is not valid TOML: {error}") from error
    if set(document) != {"toolchain"} or not isinstance(document["toolchain"], dict):
        raise PinError(f"{PIN_FILE} must hold exactly one [toolchain] table")
    table = document["toolchain"]
    unknown = set(table) - {"channel", "profile", "components", "targets"}
    if unknown:
        raise PinError(f"{PIN_FILE} names settings SeedDesk does not use: {', '.join(sorted(unknown))}")
    channel = table.get("channel")
    lines = CHANNEL_LINE.findall(text)
    if not isinstance(channel, str) or lines != [channel]:
        raise PinError(
            f'{PIN_FILE} must name its release on one line of its own, as channel = "1.97.1"'
        )
    release_key(channel)
    profile = table.get("profile", "minimal")
    if profile not in PROFILES:
        raise PinError(f"{PIN_FILE} names an unknown rustup profile: {profile!r}")
    components = table.get("components", [])
    if not isinstance(components, list) or not all(
        isinstance(component, str) and COMPONENT.match(component) for component in components
    ):
        raise PinError(f"{PIN_FILE} components must be a list of rustup component names")
    if len(set(components)) != len(components):
        raise PinError(f"{PIN_FILE} names a component twice")
    targets = table.get("targets", [])
    # rustup target add treats "all" as a wildcard installing every available target.
    if not isinstance(targets, list) or not all(
        isinstance(target, str) and TARGET.match(target) and target != "all" for target in targets
    ):
        raise PinError(f"{PIN_FILE} targets must be a list of rustup target names")
    if len(set(targets)) != len(targets):
        raise PinError(f"{PIN_FILE} names a target twice")
    return Pin(release=channel, profile=profile, components=tuple(components), targets=tuple(targets))


def read_pin(root: Path) -> Pin:

    path = root / PIN_FILE
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except FileNotFoundError as error:
        raise PinError(f"{path} does not exist, so this checkout names no Rust release") from error
    except OSError as error:
        raise PinError(f"cannot read {path}: {error}") from error
    with os.fdopen(descriptor, "rb") as stream:
        data = stream.read(MAX_PIN_BYTES + 1)
    if len(data) > MAX_PIN_BYTES:
        raise PinError(f"{path} is larger than a toolchain file can be")
    try:
        return parse_pin(data.decode("utf-8"))
    except UnicodeDecodeError as error:
        raise PinError(f"{path} is not UTF-8") from error


def checkout_toolchain(root: Path) -> str:
    """The rustup toolchain name the checkout at `root` builds with: no file
    is a tree from before the pin, and a file that names no exact release is
    refused."""

    if not (root / PIN_FILE).exists() and not (root / PIN_FILE).is_symlink():
        return LEGACY_TOOLCHAIN
    return read_pin(root).release


def with_release(text: str, release: str) -> str:

    parse_pin(text)
    release_key(release)
    replaced, count = CHANNEL_LINE.subn(f'channel = "{release}"', text)
    if count != 1:
        raise PinError(f"{PIN_FILE} must name its release on exactly one line")
    parse_pin(replaced)
    return replaced


def write_release(root: Path, release: str) -> None:

    path = root / PIN_FILE
    atomic_file.write_text(path, with_release(path.read_text(encoding="utf-8"), release), encoding="utf-8")


def trusted_home() -> Path:
    """The invoking account's passwd home, whatever `$HOME` a sandbox set."""

    try:
        home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    except KeyError as error:
        raise ToolchainError("the invoking account has no passwd entry") from error
    if not home.is_absolute() or home == Path("/"):
        raise ToolchainError("the invoking account has no usable home directory")
    return home


def rustup_environment(home: Path | None = None) -> dict[str, str]:
    """The environment `scripts/cargo.sh` runs rustup in, and nothing else."""

    home = trusted_home() if home is None else home
    return {
        "HOME": str(home),
        "PATH": PATH,
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "RUSTUP_HOME": str(home / ".rustup"),
    }


def selected_rustup_home(environment=None) -> Path:
    """The host manager's protected store when declared, otherwise the account's.

    Missing protected state is an error at its consumer, never a fallback.
    """
    environment = os.environ if environment is None else environment
    if root := environment.get("SEEDDESK_MERGE_TOOLCHAIN_ROOT"):
        if not os.path.isabs(root):
            raise ToolchainError("the protected Rust toolchain path must be absolute")
        return Path(root) / "rustup"
    return trusted_home() / ".rustup"


def has_toolchain_store(home: Path) -> bool:
    """Whether rustup can be asked anything without creating a store."""

    if not (home / ".rustup" / "settings.toml").is_file():
        return False
    try:
        select()
    except SelectorUnavailable:
        return False
    return True


def has_rustup_store(environment: dict[str, str] | None = None) -> bool:
    """Whether the selected rustup store already has its settings file."""

    if environment is None:
        return has_toolchain_store(trusted_home())
    if "RUSTUP_HOME" in environment:
        return (Path(environment["RUSTUP_HOME"]) / "settings.toml").is_file()
    if "HOME" in environment:
        return (Path(environment["HOME"]) / ".rustup" / "settings.toml").is_file()
    return True


def installed_release(toolchain: str, environment: dict[str, str] | None = None) -> str | None:
    """Returns the actual `rustc` release for `toolchain` or None; sets RUSTUP_AUTO_INSTALL=0 so
    probing never auto-installs or mutates the store.
    """

    environment = dict(rustup_environment() if environment is None else environment)
    environment["RUSTUP_AUTO_INSTALL"] = "0"
    try:
        completed = subprocess.run(
            rustup_command("run", toolchain, "rustc", "--version"),
            cwd="/", env=environment, stdin=subprocess.DEVNULL, capture_output=True,
            text=True, timeout=RUSTUP_ANSWER_SECONDS, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ToolchainError(f"rustup could not report Rust {toolchain}: {error}") from error
    if completed.returncode != 0:
        return None
    match = re.match(r"\Arustc ([0-9]+\.[0-9]+\.[0-9]+)[ \n]", completed.stdout)
    if match is None:
        raise ToolchainError(f"rustc printed no stable release: {completed.stdout.strip()!r}")
    return match.group(1)


def installed_targets(toolchain: str, environment: dict[str, str] | None = None) -> frozenset[str] | None:
    """Returns the targets installed for `toolchain`, or None when the store or toolchain is
    absent. Never creates or mutates a rustup store.
    """

    if not has_rustup_store(environment):
        return None
    environment = dict(rustup_environment() if environment is None else environment)
    environment["RUSTUP_AUTO_INSTALL"] = "0"
    try:
        completed = subprocess.run(
            rustup_command("target", "list", "--installed", "--toolchain", toolchain),
            cwd="/", env=environment, stdin=subprocess.DEVNULL, capture_output=True,
            text=True, timeout=RUSTUP_ANSWER_SECONDS, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ToolchainError(f"rustup could not list targets for Rust {toolchain}: {error}") from error
    if completed.returncode != 0:
        return None
    return frozenset(line.strip() for line in completed.stdout.splitlines() if line.strip())


def missing_targets(pin: Pin, environment: dict[str, str] | None = None, *,
                    release: str | None = None) -> tuple[str, ...]:
    """Pinned targets absent from `release` (defaulting to `pin.release`), in pin order."""

    if not pin.targets:
        return ()
    target_release = pin.release if release is None else release
    installed = installed_targets(target_release, environment)
    if installed is None:
        return pin.targets
    return tuple(target for target in pin.targets if target not in installed)


def pin_problem(pin: Pin, environment: dict[str, str] | None = None, *,
                release: str | None = None) -> str | None:
    """Plain reason why `release` (defaulting to `pin.release`) and `pin.targets` are incomplete
    in the selected rustup store, or None when ready. Never creates or mutates a store.
    """

    target_release = pin.release if release is None else release
    if not has_rustup_store(environment):
        return f"this account has not installed Rust {target_release}, the release SeedDesk pins"
    if installed_release(target_release, environment) != target_release:
        return f"this account has not installed Rust {target_release}, the release SeedDesk pins"
    missing = missing_targets(pin, environment, release=target_release)
    if missing:
        return f"Rust {target_release} is missing pinned target(s) {', '.join(missing)}"
    return None


def pin_complete(pin: Pin, environment: dict[str, str] | None = None, *,
                 release: str | None = None) -> bool:
    """Whether `release` (defaulting to `pin.release`) and every target in `pin.targets` are
    installed in the selected rustup store, without creating or mutating any store.
    """

    return pin_problem(pin, environment, release=release) is None


def install_command(pin: Pin, release: str) -> list[str]:

    release_key(release)
    command = rustup_command("toolchain", "install", release, "--profile", pin.profile, "--no-self-update")
    for component in pin.components:
        command += ["--component", component]
    for target in pin.targets:
        command += ["--target", target]
    return command


def prepare_toolchain(pin: Pin, release: str, environment: dict[str, str], run_command) -> None:
    """Ensures `release`, `pin.components` and every desired target are installed, delegating
    execution to `run_command` so scripted turns keep their log and cancel handling.
    """
    _prepare(staged_pin(pin), release, environment, run_command)


def _prepare(pin: Pin, release: str, environment: dict[str, str], run_command) -> None:
    if installed_release(release, environment) == release:
        if pin.components:
            run_command(f"completing Rust {release}'s components",
                        rustup_command("component", "add", "--toolchain", release, *pin.components))
        if pin.targets:
            run_command(f"completing Rust {release}'s targets",
                        rustup_command("target", "add", "--toolchain", release, *pin.targets))
    else:
        run_command(f"installing Rust {release}", install_command(pin, release))
    if installed_release(release, environment) != release:
        raise ToolchainError(f"Rust {release} still does not run after preparing it")
    if pin.targets:
        missing = missing_targets(pin, environment, release=release)
        if missing:
            raise ToolchainError(
                f"Rust {release} is still missing target(s) {', '.join(missing)} after preparing it"
            )


def prepare_for_launch(pin: Pin, environment: dict[str, str], run_command) -> None:
    """Prepares what the pin names, then any staged target still missing. No build uses a staged
    target yet, so one that cannot be installed is reported and stops no launch.
    """

    _prepare(pin, pin.release, environment, run_command)
    if staged_pin(pin) == pin:
        return
    staged = missing_targets(staged_pin(pin), environment)
    if not staged:
        return
    try:
        run_command(f"adding {', '.join(staged)} to Rust {pin.release}",
                    rustup_command("target", "add", "--toolchain", pin.release, *staged))
    except ToolchainError as error:
        print(f"{error}. Nothing SeedDesk builds needs it yet; the next launch tries again.",
              file=sys.stderr, flush=True)


def installed_releases(environment: dict[str, str] | None = None) -> list[str]:
    """Every exact stable release installed as a toolchain of its own, oldest
    first. Channel toolchains (`stable`, `nightly`) and custom ones are never
    listed: nothing here may remove one of those."""

    environment = rustup_environment() if environment is None else environment
    try:
        completed = subprocess.run(
            rustup_command("toolchain", "list"), cwd="/", env=environment, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=RUSTUP_ANSWER_SECONDS, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ToolchainError(f"rustup could not list its toolchains: {error}") from error
    if completed.returncode != 0:
        raise ToolchainError("rustup could not list its toolchains: " + completed.stderr.strip()[-1000:])
    releases = set()
    for line in completed.stdout.splitlines():
        match = re.match(r"\A([0-9]+\.[0-9]+\.[0-9]+)-[A-Za-z0-9_]+(?:-[A-Za-z0-9_]+)+(?: \(.*\))?\Z", line.strip())
        if match is not None:
            releases.add(match.group(1))
    return sorted(releases, key=release_key)


def releases_to_remove(installed: list[str], keep_from: str) -> list[str]:
    """The installed releases older than `keep_from`, which is the release the
    pin named before an upgrade: each upgrade keeps that one, for checkouts
    still pinned to it, and removes whatever is older."""

    floor = release_key(keep_from)
    return [release for release in installed if release_key(release) < floor]


def published_release(manifest: str) -> str | None:
    """Extracts the version from `[pkg.rust]` in the stable channel manifest (matching `rustup
    check`), ignoring other packages and target subtables.
    """

    in_rust = False
    for line in manifest.splitlines():
        line = line.strip()
        if line.startswith("["):
            in_rust = line == "[pkg.rust]"
            continue
        if not in_rust:
            continue
        match = re.match(r'\Aversion\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)[ "]', line)
        if match is not None:
            return match.group(1)
        if line.startswith("version"):
            return None
    return None


def fetch_published() -> str:

    command = [
        # First, or curl reads the user's own configuration before it.
        CURL, "--disable", "--silent", "--show-error", "--fail", "--location",
        "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "3",
        "--connect-timeout", str(RELEASE_CONNECT_SECONDS),
        "--max-time", str(RELEASE_TRANSFER_SECONDS),
        "--max-filesize", str(MAX_MANIFEST_BYTES),
        RELEASE_MANIFEST_URL,
    ]
    try:
        completed = subprocess.run(
            command, cwd="/", env={"PATH": PATH, "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"},
            stdin=subprocess.DEVNULL, capture_output=True,
            timeout=RELEASE_CONNECT_SECONDS + RELEASE_TRANSFER_SECONDS + 10, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ToolchainError(f"could not ask Rust's release server: {error}") from error
    if completed.returncode != 0:
        detail = completed.stderr.decode("utf-8", "replace").strip()[-500:]
        raise ToolchainError(f"Rust's release server did not answer: {detail}")
    if len(completed.stdout) > MAX_MANIFEST_BYTES:
        raise ToolchainError("Rust's release manifest is larger than it can be")
    release = published_release(completed.stdout.decode("utf-8", "replace"))
    if release is None:
        raise ToolchainError("Rust's release manifest names no stable release")
    return release


@dataclass(frozen=True)
class Record:

    asked: int | None = None
    answered: bool = False
    published: str | None = None
    checked: int | None = None

    def due(self, now: int) -> bool:
        if self.asked is None:
            return True
        wait = RELEASE_REFRESH_SECONDS if self.answered else RELEASE_RETRY_SECONDS
        # A clock set back since the last ask would otherwise not come due
        # again until it had caught up with itself.
        return now < self.asked or now >= self.asked + wait


def read_record(path: Path) -> Record:
    """The record, or an empty one when there is none or it cannot be used:
    the server is then simply due to be asked."""

    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except OSError:
        return Record()
    with os.fdopen(descriptor, "rb") as stream:
        data = stream.read(MAX_RECORD_BYTES + 1)
    try:
        document = json.loads(data)
    except ValueError:
        return Record()
    fields = {"schema", "asked", "answered", "published"}
    if (
        len(data) > MAX_RECORD_BYTES
        or not isinstance(document, dict)
        or set(document) not in (fields, fields | {"checked"})
        or document["schema"] != RECORD_SCHEMA
        or not isinstance(document["asked"], int)
        or not isinstance(document["answered"], bool)
    ):
        return Record()
    published = document["published"]
    if published is not None:
        try:
            release_key(published)
        except (PinError, TypeError):
            return Record()
    # A record from before it kept the time knows it only for an answered ask.
    checked = document.get("checked", document["asked"] if document["answered"] else None)
    if checked is not None and not isinstance(checked, int):
        return Record()
    return Record(asked=document["asked"], answered=document["answered"], published=published,
                  checked=checked)


def write_record(path: Path, record: Record) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, json.dumps({
        "schema": RECORD_SCHEMA,
        "asked": record.asked,
        "answered": record.answered,
        "published": record.published,
        "checked": record.checked,
    }, sort_keys=True) + "\n", encoding="utf-8")


def refreshed_record(path: Path, now: int, fetch=fetch_published) -> Record:
    """Refreshes the record when due; a failed fetch preserves the prior answer instead of wiping
    it.
    """

    record = read_record(path)
    if not record.due(now):
        return record
    try:
        record = Record(asked=now, answered=True, published=fetch(), checked=now)
    except ToolchainError as error:
        print(f"rust_release_unavailable error={error}", file=sys.stderr)
        record = Record(asked=now, answered=False, published=record.published,
                        checked=record.checked)
    try:
        write_record(path, record)
    except OSError as error:
        print(f"rust_release_record_unwritable error={error.strerror}", file=sys.stderr)
    return record


def upgrade_opening(pinned: str, published: str) -> str:
    """The first message of the chat a press on the warning prepares."""

    return (
        f"Move SeedDesk to Rust {published}. It builds with Rust {pinned}, the release "
        f"{PIN_FILE} pins.\n\n"
        "The Mutator first does this by itself, without a model: it installs "
        f"Rust {published} beside Rust {pinned}, for your account here and on every enabled "
        "gate runner server, removes installed releases older than "
        f"{pinned}, changes the pin, formats the code with the new rustfmt, commits, and "
        "runs the authoritative gate. If that gate passes, the upgrade is finished and "
        "no model runs.\n\n"
        "If the gate fails, the chat's model takes over with the failure: make SeedDesk "
        f"build, lint and pass with Rust {published}. Fix what the new compiler and Clippy "
        "reject in the code itself rather than allowing the lint, keep the pin at "
        f"{published}, and finish with the final clean-commit make check."
    )


def notice(root: Path, record: Record) -> dict[str, object] | None:
    """The warning the desktop shows for the checkout at `root`, or `None`
    when its pin is not behind what the release server last said."""

    if record.published is None:
        return None
    pinned = read_pin(root).release
    if release_key(record.published) <= release_key(pinned):
        return None
    return {
        # A new release is a new offer: a person who deleted the row for one
        # release is shown the next one again.
        "key": record.published,
        "release": record.published,
        "pinned": pinned,
        "title": f"Rust {record.published} is out; SeedDesk builds with {pinned}",
        "detail": "Press to prepare a Mutator chat that moves SeedDesk to it.",
        "opening": upgrade_opening(pinned, record.published),
    }


def scan(root: Path, notification: Path, record_path: Path, *, now: int | None = None,
         home: Path | None = None, fetch=fetch_published) -> dict[str, object] | None:
    """
    Only machines with a toolchain store query the release server; others get an empty notice
    (clearing any existing row) without network access.
    Notice records when the underlying answer arrived (null before any did).
    """

    home = trusted_home() if home is None else home
    now = int(time.time()) if now is None else now
    if has_toolchain_store(home):
        record = refreshed_record(record_path, now, fetch)
        found, checked = notice(root, record), record.checked
    else:
        found, checked = None, now
    notification.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(notification, json.dumps(
        {"schema": NOTICE_SCHEMA, "root": str(root), "notice": found, "checked_unix": checked},
        indent=2, sort_keys=True,
    ) + "\n", encoding="utf-8")
    return found


def revision_pin(root: Path, revision: str) -> Pin | None:
    """The pin the commit `revision` of the repository at `root` declares, or
    None when that commit or its file is absent. Reads Git objects only:
    nothing of that commit runs."""

    if not re.fullmatch(r"[0-9a-f]{40}", revision):
        raise PinError("a pinned revision must be an exact 40-character commit")
    def git(*arguments: str) -> subprocess.CompletedProcess[bytes]:
        return subprocess.run(["/usr/bin/git", "-C", str(root), *arguments],
                              stdin=subprocess.DEVNULL, capture_output=True, check=False)

    # A commit this repository no longer has is fetched later by the program
    # that needs it; a tree without the file is from before the pin.
    if git("cat-file", "-e", f"{revision}:{PIN_FILE}").returncode:
        return None
    completed = git("cat-file", "blob", f"{revision}:{PIN_FILE}")
    if completed.returncode or len(completed.stdout) > MAX_PIN_BYTES:
        raise PinError(f"commit {revision[:12]}'s {PIN_FILE} could not be read")
    try:
        return parse_pin(completed.stdout.decode("utf-8"))
    except UnicodeDecodeError as error:
        raise PinError(f"commit {revision[:12]}'s {PIN_FILE} is not UTF-8") from error


def install(root: Path, revision: str | None = None) -> None:
    """Prepares the pinned release (or `revision`'s pin), components and targets; with `revision`,
    prints one status sentence to stdout and sends rustup output to stderr because Mutator reads
    stdout as the chat's voice.
    """
    if revision is None:
        pin = read_pin(root)
        output = None
    else:
        pin = revision_pin(root, revision)
        if pin is None:
            return
        output = sys.stderr
        print(f"Making sure Rust {pin.release}, the release this update pins, is installed for your account.", flush=True)
    environment = rustup_environment()

    def run_command(step, command):
        completed = subprocess.run(command, cwd="/", env=environment, stdout=output,
                                   stdin=subprocess.DEVNULL, check=False)
        if completed.returncode != 0:
            raise ToolchainError(f"rustup failed while {step}")

    prepare_for_launch(pin, environment, run_command)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    install_parser = commands.add_parser("install", help="install the checkout's pinned release")
    install_parser.add_argument("--root", type=Path, required=True)
    install_parser.add_argument("--revision", help="install the release this exact commit pins instead")
    scan_parser = commands.add_parser("scan", help="write the desktop's Rust upgrade notice")
    scan_parser.add_argument("--root", type=Path, required=True)
    scan_parser.add_argument("--notification", type=Path, required=True)
    scan_parser.add_argument("--record", type=Path, required=True)
    targets_parser = commands.add_parser("targets", help="print the checkout's pinned rustup targets")
    targets_parser.add_argument("--root", type=Path, required=True)
    check_parser = commands.add_parser("check", help="verify the checkout's pinned release and targets are installed")
    check_parser.add_argument("--root", type=Path, required=True)
    commands.add_parser("selector", help="print the verified rustup selector for scripts/cargo.sh")
    arguments = parser.parse_args(argv)
    if arguments.command == "selector":
        try:
            sys.stdout.write(select().lines())
        except SelectorUnavailable as error:
            print(error, file=sys.stderr)
            return 1
        return 0
    root = arguments.root.resolve()
    try:
        if arguments.command == "install":
            install(root, arguments.revision)
        elif arguments.command == "targets":
            for target in read_pin(root).targets:
                print(target)
        elif arguments.command == "check":
            problem = pin_problem(read_pin(root))
            if problem is not None:
                print(problem, file=sys.stderr)
                return 1
        else:
            scan(root, arguments.notification, arguments.record)
    except (PinError, ToolchainError, OSError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
