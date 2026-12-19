#!/usr/bin/env python3
"""The exact Rust release the privileged `root/` workspace builds with.

`root/rust-toolchain.toml` names one stable release, the profile it is
installed with, and its extra components. `scripts/cargo.sh` reads that same
`channel` line when invoked with `--manifest-path .../root/Cargo.toml` and
asks this module's `selector` subcommand for the verified system rustup.

This module is the privileged tree's sole reader and writer of
`root/rust-toolchain.toml` and owns the verified rustup selector:

- `selector` prints the first verified root-owned rustup candidate from
  `root/config/rustup-selector.json` in preference order (`/usr/bin/rustup` on
  Ubuntu/Mint/Arch; `/usr/bin/rustup-init` invoked as `rustup` on Fedora).
- `install` installs the checkout's pinned release with its profile and
  components beside existing toolchains.
- `set-release` updates `root/rust-toolchain.toml` to a new exact release
  without touching any other line, invoked across the process boundary during
  a Rust toolchain upgrade.
"""

from __future__ import annotations

# fixture-dependency: root/rust-toolchain.toml
# fixture-dependency: root/config/rustup-selector.json

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import pwd
import re
import stat
import subprocess
import sys
import tomllib


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import atomic_file  # noqa: E402


PIN_FILE = "root/rust-toolchain.toml"
LEGACY_TOOLCHAIN = "stable"
SELECTOR_FILE = _SCRIPTS_DIRECTORY.parent / "config" / "rustup-selector.json"
SELECTOR_SCHEMA = 1
SELECTOR_NAME = "rustup"
ARGV0_LAUNCHERS = ("/usr/bin/bash",)
ARGV0_SCRIPT = 'exec -a "$0" "$@"'
PATH = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
MAX_PIN_BYTES = 16 * 1024
CHANNEL_LINE = re.compile(r'^channel = "([0-9]+\.[0-9]+\.[0-9]+)"$', re.MULTILINE)
RELEASE = re.compile(r"\A([0-9]+)\.([0-9]+)\.([0-9]+)\Z")
PROFILES = frozenset({"minimal", "default", "complete"})
COMPONENT = re.compile(r"\A[a-z0-9][a-z0-9-]{0,63}\Z")
RUSTUP_ANSWER_SECONDS = 60


class ExecutableAbsent(FileNotFoundError):
    """No candidate exists at the checked system path."""


class ExecutableBroken(RuntimeError):
    """An installed executable or its trusted discovery inputs are broken."""


class PinError(ValueError):
    """A checkout's `root/rust-toolchain.toml` names no exact release this can use."""


class ToolchainError(RuntimeError):
    """rustup did not answer as needed."""


class SelectorUnavailable(OSError):
    """No protected rustup is installed, or an installed one is not protected."""


class SelectorAbsent(SelectorUnavailable):
    """None of the known locations holds a rustup: the package is missing."""


def verified_path(
    candidates,
    *,
    owner=None,
    account_access=True,
    label="Rust toolchain selector",
    absent="no Rust toolchain selector is installed at",
):
    """Ordered trusted discovery; an unsafe preferred path stops the search.

    Only absence moves on to the next candidate. Root can be unmapped inside a
    sealed user namespace; there the kernel reports overflowuid for immutable
    system files, and writable modes are still rejected on every link, parent,
    and resolved target.
    """
    system_owner = owner is None
    if system_owner:
        try:
            overflow = int(Path("/proc/sys/kernel/overflowuid").read_text())
            mapped = any(
                int(line.split()[0]) <= overflow < int(line.split()[0]) + int(line.split()[2])
                for line in Path("/proc/self/uid_map").read_text().splitlines()
            )
        except (OSError, ValueError, IndexError) as error:
            raise ExecutableBroken(
                f"{label} ownership cannot be determined: {error}"
            ) from error
        owner = 0 if mapped else overflow
    for candidate in candidates:
        current = Path("/")
        pending = [(part, False) for part in Path(candidate).parts[1:]]
        links = 0
        try:
            while pending:
                component, alias_target = pending.pop(0)
                if component == ".":
                    continue
                if component == "..":
                    current = current.parent
                    continue
                current /= component
                entry = current.lstat()
                immutable = entry.st_uid == owner or system_owner and entry.st_uid == 0
                if not immutable or (not stat.S_ISLNK(entry.st_mode) and entry.st_mode & 0o022):
                    raise ValueError(f"unsafe {label} path: {current}")
                if stat.S_ISLNK(entry.st_mode):
                    links += 1
                    if links > 40:
                        raise ValueError(f"{label} has too many aliases")
                    target = Path(os.readlink(current))
                    current = Path("/") if target.is_absolute() else current.parent
                    pending = [
                        (part, True)
                        for part in (target.parts[1:] if target.is_absolute() else target.parts)
                    ] + pending
                elif pending and not stat.S_ISDIR(entry.st_mode):
                    raise ValueError(f"{label} parent is not a directory")
            if (
                not current.is_file()
                or not entry.st_mode & 0o111
                or account_access and not os.access(current, os.X_OK)
            ):
                raise ValueError(f"{label} is not executable: {current}")
            return str(current)
        except FileNotFoundError as error:
            if alias_target:
                raise ExecutableBroken(f"{label} has a dangling alias: {candidate}") from error
            continue
    raise ExecutableAbsent(f"{absent}: {', '.join(candidates)}")


@dataclass(frozen=True)
class Candidate:
    """One known location of the selector, and the name it must run under
    when that is not its own (`None`)."""

    path: str
    argv0: str | None = None


@dataclass(frozen=True)
class Selector:
    """The verified selector: `path` runs as `argv0`, through the verified
    `launcher` when that differs from its own name."""

    path: str
    argv0: str | None = None
    launcher: str | None = None

    def command(self, *arguments: str) -> list[str]:
        """The command line that runs rustup with `arguments`."""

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
    """The candidates `root/config/rustup-selector.json` names, in order."""

    try:
        document = json.loads(text)
    except ValueError as error:
        raise SelectorUnavailable(
            f"the Rust toolchain selector list is not JSON: {error}"
        ) from error
    if (
        not isinstance(document, dict)
        or set(document) != {"schema", "candidates"}
        or document["schema"] != SELECTOR_SCHEMA
        or not isinstance(document["candidates"], list)
        or not document["candidates"]
    ):
        raise SelectorUnavailable(
            "the Rust toolchain selector list must hold its schema and its candidates"
        )
    candidates = []
    for entry in document["candidates"]:
        if not isinstance(entry, dict) or not set(entry) <= {"path", "argv0"} or "path" not in entry:
            raise SelectorUnavailable(
                "each Rust toolchain selector candidate names its path, and may name its argv0"
            )
        path, argv0 = entry["path"], entry.get("argv0")
        if (
            not isinstance(path, str)
            or not path.startswith("/")
            or os.path.normpath(path) != path
            or "\n" in path
        ):
            raise SelectorUnavailable(
                f"Rust toolchain selector candidate {path!r} is not a clean absolute path"
            )
        if (argv0 if argv0 is not None else Path(path).name) != SELECTOR_NAME:
            raise SelectorUnavailable(
                f"Rust toolchain selector candidate {path} would not run as {SELECTOR_NAME}"
            )
        candidates.append(Candidate(path, argv0 if argv0 != Path(path).name else None))
    return tuple(candidates)


def _verified(path: str, label: str, verify) -> str | None:
    """`path` when the protected walk accepts it, `None` when it is absent."""

    try:
        verify([path], label=label, absent=f"no {label} is installed at")
    except ExecutableAbsent:
        return None
    except (ValueError, ExecutableBroken) as error:
        raise SelectorUnavailable(
            f"{error}; SeedDesk runs only a root-owned rustup from the system package"
        ) from error
    return path


def select(
    candidates: tuple[Candidate, ...] | None = None,
    *,
    verify=verified_path,
) -> Selector:
    """The first present candidate, once it and its launcher are verified."""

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
            f"{candidate.path} must run as {candidate.argv0}, and none of {', '.join(ARGV0_LAUNCHERS)} is installed"
        )
    raise SelectorAbsent(
        "no protected Rust toolchain selector is installed at "
        + ", ".join(c.path for c in candidates)
    )


def rustup_command(*arguments: str) -> list[str]:
    """The command line that runs the protected rustup with `arguments`."""

    return select().command(*arguments)


def run_path(toolchain_bin: Path | str, path: str = PATH, selector: Selector | None = None) -> str:
    """The PATH for a program `rustup run` starts on multi-call selectors."""

    selector = select() if selector is None else selector
    return path if selector.argv0 is None else f"{toolchain_bin}:{path}"


@dataclass(frozen=True)
class Pin:
    """What one checkout's `root/rust-toolchain.toml` says."""

    release: str
    profile: str
    components: tuple[str, ...]


def release_key(release: str) -> tuple[int, int, int]:
    """`1.97.1` as numbers, for comparing releases; refuses anything else."""

    match = RELEASE.match(release)
    if match is None:
        raise PinError(f"{release!r} is not an exact stable Rust release such as 1.97.1")
    major, minor, patch = (int(part) for part in match.groups())
    return major, minor, patch


def parse_pin(text: str) -> Pin:
    """Read one `root/rust-toolchain.toml`, refusing anything but an exact release."""

    try:
        document = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise PinError(f"{PIN_FILE} is not valid TOML: {error}") from error
    if set(document) != {"toolchain"} or not isinstance(document["toolchain"], dict):
        raise PinError(f"{PIN_FILE} must hold exactly one [toolchain] table")
    table = document["toolchain"]
    unknown = set(table) - {"channel", "profile", "components"}
    if unknown:
        raise PinError(
            f"{PIN_FILE} names settings SeedDesk does not use: {', '.join(sorted(unknown))}"
        )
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
    return Pin(release=channel, profile=profile, components=tuple(components))


def read_pin(root: Path) -> Pin:
    """The pin of the checkout at `root`, as its working tree holds it."""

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
    """The rustup toolchain name the checkout at `root` builds with."""

    if not (root / PIN_FILE).exists() and not (root / PIN_FILE).is_symlink():
        return LEGACY_TOOLCHAIN
    return read_pin(root).release


def with_release(text: str, release: str) -> str:
    """`text` with its channel line naming `release` instead."""

    parse_pin(text)
    release_key(release)
    replaced, count = CHANNEL_LINE.subn(f'channel = "{release}"', text)
    if count != 1:
        raise PinError(f"{PIN_FILE} must name its release on exactly one line")
    parse_pin(replaced)
    return replaced


def write_release(root: Path, release: str) -> None:
    """Move the checkout's privileged pin to `release`, leaving every other byte alone."""

    path = root / PIN_FILE
    atomic_file.write_text(
        path, with_release(path.read_text(encoding="utf-8"), release), encoding="utf-8"
    )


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
    """The minimal environment rustup runs in."""

    home = trusted_home() if home is None else home
    return {
        "HOME": str(home),
        "PATH": PATH,
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "RUSTUP_HOME": str(home / ".rustup"),
    }


def selected_rustup_home(environment=None) -> Path:
    """The host manager's protected store when declared, otherwise the account's."""

    environment = os.environ if environment is None else environment
    if root := environment.get("SEEDDESK_MERGE_TOOLCHAIN_ROOT"):
        if not os.path.isabs(root):
            raise ToolchainError("the protected Rust toolchain path must be absolute")
        return Path(root) / "rustup"
    return trusted_home() / ".rustup"


def installed_release(toolchain: str, environment: dict[str, str] | None = None) -> str | None:
    """The release `rustup run <toolchain> rustc` really is, or `None` when absent."""

    environment = dict(rustup_environment() if environment is None else environment)
    environment["RUSTUP_AUTO_INSTALL"] = "0"
    try:
        completed = subprocess.run(
            rustup_command("run", toolchain, "rustc", "--version"),
            cwd="/",
            env=environment,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=RUSTUP_ANSWER_SECONDS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ToolchainError(f"rustup could not report Rust {toolchain}: {error}") from error
    if completed.returncode != 0:
        return None
    match = re.match(r"\Arustc ([0-9]+\.[0-9]+\.[0-9]+)[ \n]", completed.stdout)
    if match is None:
        raise ToolchainError(f"rustc printed no stable release: {completed.stdout.strip()!r}")
    return match.group(1)


def install_command(pin: Pin, release: str) -> list[str]:
    """The rustup command that installs `release` as `pin` declares it."""

    release_key(release)
    command = rustup_command(
        "toolchain", "install", release, "--profile", pin.profile, "--no-self-update"
    )
    for component in pin.components:
        command += ["--component", component]
    return command


def prepare_toolchain(pin: Pin, release: str, environment: dict[str, str], run_command) -> None:
    """Make the exact release and all declared components available."""

    if installed_release(release, environment) == release:
        if pin.components:
            run_command(
                f"completing Rust {release}'s components",
                rustup_command("component", "add", "--toolchain", release, *pin.components),
            )
    else:
        run_command(f"installing Rust {release}", install_command(pin, release))
    if installed_release(release, environment) != release:
        raise ToolchainError(f"Rust {release} still does not run after preparing it")


def install(root: Path) -> None:
    """Prepare the pinned release, including components of an installed one."""

    pin = read_pin(root)
    environment = rustup_environment()

    def run_command(step, command):
        completed = subprocess.run(
            command, cwd="/", env=environment, stdin=subprocess.DEVNULL, check=False
        )
        if completed.returncode != 0:
            raise ToolchainError(f"rustup failed while {step}")

    prepare_toolchain(pin, pin.release, environment, run_command)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    install_parser = commands.add_parser("install", help="install the checkout's pinned release")
    install_parser.add_argument("--root", type=Path, required=True)
    set_parser = commands.add_parser("set-release", help="move root/rust-toolchain.toml to an exact release")
    set_parser.add_argument("--root", type=Path, required=True)
    set_parser.add_argument("--release", required=True)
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
            install(root)
        else:
            write_release(root, arguments.release)
    except (PinError, ToolchainError, OSError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
