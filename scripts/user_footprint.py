#!/usr/bin/env python3
"""Report this account's SeedDesk footprint; purge only explicitly selected paths."""
from __future__ import annotations

import seeddesk_locations as locations

import argparse
import errno
import fcntl
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass
import json
from itertools import islice
import os
import pwd
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys

import chat_transcript
import rust_toolchain

ROOT = Path(__file__).resolve().parents[1]
SYSTEM_STATE = Path(locations.resolve("STATE_DIRECTORY"))
PROC = Path("/proc")
FDINFO = Path("/proc/self/fdinfo")
USER_RUNTIME_ROOT = Path("/run/user")
LOGIN_RECORD = Path(locations.resolve("LOGIN_SESSION_PATH"))


@dataclass(frozen=True)
class Entry:
    root: str
    pattern: str
    description: str
    writer: str
    kind: str
    purge: bool = False
    kept: str = "the person's settings or content"
    provider: bool = False
    theme: bool = False
    # The file inside a generated directory whose marker line proves SeedDesk
    # wrote it.
    marker: str = "index.theme"
    file: bool = False
    settings: bool = False
    empty_only: bool = False
    installation: bool = False
    socket: bool = False
    app: str | None = None


# Provider directory keys, override env vars, and HOME defaults (Mutator keeps added accounts in
# <directory>/seeddesk-accounts). Kept in sync with AccountProvider in
# scripts/desktop_neighbour_check.py by make tree-check.
PROVIDER_HOMES = (
    ("claude", "CLAUDE_CONFIG_DIR", ".claude"),
    ("codex", "CODEX_HOME", ".codex"),
    ("gemini", "ANTIGRAVITY_GEMINI_DIR", ".gemini"),
)


# The only removal inventory. Literal home paths match writers that ignore XDG;
# app paths match Home::{State,Data,Cache}. No broad seeddesk-* app glob.
FOOTPRINT = (
    Entry("account", "", "Account runtime and retained data", "account runtime installation", "state", True, empty_only=True),
    Entry("account-parent", "", "Account runtime parent", "account runtime installation", "state", True, empty_only=True),
    *(Entry("account", name, description, writer, "cache", True)
      for name, description, writer in (
          ("artifact", "Installed account runtime, session helpers and application builds", "account runtime installation"),
          ("artifact-previous", "Previous account runtime", "account runtime installation"),
          ("installations", "Saved SeedDesk builds (up to 10 verified builds)", "saved builds"),
          (".install-*", "Account runtime installation staging", "account runtime installation"),
          ("staged", "Generation build staging", "generation publisher"),
          ("root-helpers/spawner", "Private root-helper builds and their dedicated Rust toolchain", "root/scripts/root_helper_build.py"))),
    Entry("account", "root-helpers", "Account root-helper build parent", "root/scripts/root_helper_build.py", "cache", True, empty_only=True),
    *(Entry("account", name, "Account runtime coordination lock", "account installation and migration", "runtime", True, file=True)
      for name in ("install.lock", "data-import.lock")),
    Entry("account", "login-build-notice-v1", "Login build notice", "root_work::publish_login_notice", "cache", True, file=True),
    Entry("account", "loaded-build.json", "Pinned loaded saved-build marker", "saved builds", "state", True, file=True),
    Entry("account", "suppress-ready-record.json", "Split-brain suppression marker for saved-build recovery", "saved builds", "state", True, file=True),
    Entry("account", locations.resolve("RUNTIME_LAYOUT_RECEIPT_NAME"), "Account runtime activation receipt", "RuntimeLocations::publish_activation", "runtime", True, file=True),
    Entry("account", "socket-directory-v1.json", "Account socket directory receipt", "runtime_installation::prepare_socket_directory_for", "runtime", True, file=True),
    Entry("account", "socket-directory.lock", "Account socket preparation lock", "runtime_installation::prepare_socket_directory_for", "runtime", True, file=True),
    Entry("account", "runtime-export-launcher-*", "A session's private copy of the runtime launcher for activation exports", "activation_exports", "runtime", True),
    Entry("account", "session-provenance", "Account session provenance parent", "session_provenance::publish_for_layout", "state", True, empty_only=True),
    Entry("account", "session-provenance/ledger-v1.json", "Account session provenance ledger", "session_provenance::publish_for_layout", "state", True, file=True),
    Entry("account", "data", "Account state, reports and recovery content", "account runtime and migration", "state", True, empty_only=True),
    Entry("account", "data/state", "Desktop state, clipboard history and installed repository apps", "desktop and account migration", "state", True, empty_only=True),
    Entry("account", "data/state/desktop.json", "Remembered desktop layout", "desktop", "configuration", file=True, settings=True),
    # Every path the broker makes beside the desktop store has a row here;
    # `make tree-check` holds this table to it (scripts/desktop_neighbour_check.py).
    Entry("account", "data/state/clipboard-history", "Clipboard history: earlier copies, with their text and data", "broker clipboard history", "state", True),
    Entry("account", "data/state/clipboard-spool", "Clipboard transfer scratch directory", "broker clipboard transfers", "runtime", True),
    Entry("account", "data/state/login-checkout", "Checkout whose kept build the next display-manager login starts", "seeddeskctl session launch", "state", True, file=True),
    Entry("account", "data/state/user-applications", "Installed repository apps", "asset repository manager", "state", True, installation=True),
    *(Entry("account", "data/" + name, description, "account runtime and migration", "state", True)
      for name, description in (("reports", "Crash reports"), ("crash-reports", "Legacy crash reports"),
                                ("performance", "Performance diagnostic history"), ("application-crashes", "Application crash diagnostics"))),
    Entry("home", ".local/share/seeddesk", "Account runtime and asset repository parent", "account runtime and asset repository manager", "state", True, empty_only=True),
    Entry("cache", "seeddesk/package-updates", "Private package update scans", "package update notices", "cache", True),
    Entry("home", ".cache/seeddesk/shared-build-cache", "Shared crate archives, notice evidence and X server sources", "Mutator sandboxes", "cache", True),
    Entry("home", ".cache/seeddesk/dependency-records", "Public dependency records and the crates.io crate standing table", "dependency precheck, in every sandbox", "cache", True),
    Entry("home", ".cache/seeddesk/crate-standing", "The crates.io crate standing table every dependency check reads; rebuilt only outside sandboxes", "Merge Manager and checks outside sandboxes", "cache", True),
    Entry("cache", "seeddesk/rust-toolchain-hosts-synced.json", "Which gate runner servers hold the pinned Rust toolchain", "launches and Mutator", "cache", True, file=True),
    Entry("cache", "seeddesk", "Package update cache parent", "package update notices", "cache", True, empty_only=True),
    Entry("home", ".config/seeddesk", "Desktop preferences and asset repository configuration", "desktop, Settings, Mutator", "configuration", settings=True),
    Entry("home", ".local/state/seeddesk/mutator-events", "Mutator attention subscriptions", "Mutator", "runtime", True),
    Entry("home", ".local/state/seeddesk/diagnostic-captures", "Retained diagnostic source and outputs", "scheduler capture publishers", "state", kept="active or recovering diagnostics retain their source and output custody"),
    Entry("home", ".local/state/seeddesk", "Shared notices and recording drafts", "desktop, Mutator, built-in apps", "state", kept="may contain recoverable recordings and saved work", settings=True, empty_only=True),
    Entry("home", ".local/state/seeddesk/warnings", "Application warnings and dismissals", "desktop and app warning stores", "state", kept="warning dismissals are the person's choices", settings=True),
    Entry("home", ".local/state/seeddesk/session-program", "Current console session program selection", "package console entry, as the account", "state", True, file=True, installation=True),
    Entry("home", ".local/state/seeddesk/.session-program-*", "Interrupted console session selection", "package console entry, as the account", "state", True, file=True, installation=True),
    Entry("home", ".local/state/seeddesk/warnings/*.json", "Current application warning notices", "app warning stores", "state", True, file=True),
    Entry("home", ".local/state/seeddesk/dependency-updates.json", "Dependency scan notice", "Mutator", "cache", True, file=True),
    Entry("home", ".local/state/seeddesk/rust-toolchain-upgrade.json", "Rust upgrade notice", "Mutator", "cache", True, file=True),
    Entry("home", ".local/state/seeddesk/rust-stable-release.json", "Rust release scan cache", "Mutator", "cache", True, file=True),
    Entry("home", ".local/state/seeddesk-lock-cards", "Cards shown on the lock screen", "desktop and lock-card crate", "state", kept="may contain cards the person pinned", settings=True),
    Entry("home", ".local/state/seeddesk-window-checkpoints", "Window-control diagnostic checkpoints", "Mutator", "state", True),
    # Calculator keeps its unfinished sessions beside its keypad layout, so
    # only the layout is a setting; the parent goes only once it is empty.
    Entry("state", "seeddesk-calculator", "Calculator sessions and keypad layout", "Calculator", "state", True, app="calculator", kept="the person's unfinished sessions", empty_only=True),
    Entry("state", "seeddesk-calculator/unsaved", "Unfinished sessions, brought back when Calculator next starts", "Calculator", "state", app="calculator", kept="the person's unfinished sessions"),
    Entry("state", "seeddesk-calculator/panes.json", "Remembered keypad layout", "Calculator", "configuration", settings=True, file=True, app="calculator"),
    Entry("state", "seeddesk-calculator/panes.json.write-lock", "Keypad layout write lock", "Calculator", "runtime", True, file=True, app="calculator"),
    Entry("state", "seeddesk-file-explorer", "Remembered pane layout and how files are shown", "Files", "configuration", settings=True, app="file-explorer"),
    Entry("state", "seeddesk-hardware-inspector", "Remembered pane layout", "Hardware Inspector", "configuration", settings=True, app="hardware-inspector"),
    Entry("state", "seeddesk-settings", "Startup row order, pane layout and background lock", "Settings", "configuration", settings=True, app="settings"),
    Entry("state", "seeddesk-stopwatch", "Stopwatch laps, timers and pane layout", "Stopwatch", "state", True, app="stopwatch", kept="the person's laps and timers", empty_only=True),
    *(Entry("state", f"seeddesk-stopwatch/{name}.lock", f"Stopwatch {purpose} coordination lock", "Stopwatch", "runtime", True, file=True, app="stopwatch")
      for name, purpose in (("window", "open-window"), ("window-instance", "editing-window"),
                            ("tray", "tray-item"), ("half", "background-half"))),
    Entry("state", "seeddesk-stopwatch/owner.socket", "Stopwatch background owner socket", "Stopwatch", "runtime", True, socket=True, app="stopwatch"),
    Entry("state", "seeddesk-stopwatch/panes.json", "Remembered pane layout", "Stopwatch", "configuration", settings=True, file=True, app="stopwatch"),
    Entry("state", "seeddesk-stopwatch/panes.json.write-lock", "Pane layout write lock", "Stopwatch", "runtime", True, file=True, app="stopwatch"),
    # Task Manager keeps its measurements beside how its window was left, so
    # only the latter is a setting; the parent goes only once it is empty.
    Entry("state", "seeddesk-task-manager", "Task Manager measurements and view preferences", "Task Manager", "state", True, app="task-manager", kept="unknown files", empty_only=True),
    *(Entry("state", f"seeddesk-task-manager/{pattern}", description, "Task Manager", "state", True, file=True, app="task-manager")
      for pattern, description in (("history-v*.log", "Performance history of the last hours"),
                                   ("measurement-v*.json*", "Newest performance measurement, where the account has no runtime directory"),
                                   ("recorder-v*.lock", "Background measurement lock, where the account has no runtime directory"),
                                   ("frame-stalls*.json*", "Frame-stall history and its write lock"),
                                   (".seeddesk-atomic.*.partial", "Interrupted writes"))),
    Entry("state", "seeddesk-task-manager/install", "Installer of the history service for other machines", "Task Manager", "cache", True, app="task-manager"),
    Entry("state", "seeddesk-task-manager/preferences.json", "Remembered columns, sorting and graph choices", "Task Manager", "configuration", settings=True, file=True, app="task-manager"),
    Entry("state", "seeddesk-task-manager/preferences.json.unreadable*", "Damaged view preferences set aside", "Task Manager", "configuration", settings=True, file=True, app="task-manager"),
    Entry("state", "seeddesk-task-manager/preferences.json.write-lock", "View preferences write lock", "Task Manager", "runtime", True, file=True, app="task-manager"),
    Entry("state", "seeddesk-notepad", "Remembered comparison layout", "Notepad", "configuration", settings=True, app="notepad"),
    Entry("data", "seeddesk-notepad", "Tabs and unsaved drafts", "Notepad", "state", app="notepad", kept="the person's tabs and unsaved drafts"),
    Entry("state", "seeddesk-paint", "Recent pictures and document recovery copies", "Paint", "state", app="paint", kept="recovery copies are the person's work"),
    Entry("home", ".local/share/themes/SeedDesk-*", "Generated GTK themes", "desktop GTK-theme writer", "cache", True, theme=True),
    Entry("home", ".local/share/themes/.seeddesk-gtk-theme-*", "GTK-theme scratch directories", "desktop GTK-theme writer", "cache", kept="an incomplete scratch directory has no ownership marker"),
    Entry("home", ".local/share/icons/SeedDesk-*", "Generated cursor themes", "desktop cursor-theme writer", "cache", True, theme=True),
    Entry("home", ".local/share/icons/.seeddesk-cursor-theme-*", "Cursor-theme scratch directories", "desktop cursor-theme writer", "cache", kept="an incomplete scratch directory has no ownership marker"),
    Entry("home", ".local/share/fonts/SeedDesk-*", "Faces a theme names, installed for other programs", "desktop theme-font writer", "cache", True, theme=True, marker="SeedDesk.txt"),
    Entry("home", ".local/share/fonts/.seeddesk-fonts-*", "Theme-face scratch directories", "desktop theme-font writer", "cache", kept="an incomplete scratch directory has no ownership marker"),
    Entry("home", ".local/share/seeddesk/app-repositories", "Managed clones and installed app builds", "asset repository manager", "state", kept="clones may contain the person's commits or local work"),
    Entry("home", ".local/share/seeddesk/app-repositories/.installed", "Installation records, clone holds and last good app builds", "asset repository manager", "state", True, installation=True),
    Entry("runtime", "seeddesk", "Private session bus and launch helpers", "desktop and application isolation", "runtime", True),
    Entry("runtime", "seeddesk-task-manager", "Newest performance measurement and the background measurement lock", "Task Manager", "runtime", True, app="task-manager"),
    Entry("runtime", "seeddesk-task-manager-frame-stalls-v3", "Task Manager frame-stall receiver socket", "Task Manager", "runtime", True, socket=True, app="task-manager"),
    Entry("config", "sdscheduler", "Test scheduler configuration", "SDScheduler", "configuration", settings=True),
    Entry("state", "sdscheduler", "Test scheduler state, proofs, run history, logs and sandbox worktrees", "SDScheduler", "cache", True),
    Entry("runtime", "sdscheduler", "Test scheduler control socket and runtime lock", "SDScheduler", "runtime", True),
    Entry("claude", "seeddesk-accounts", "Managed Claude account profiles: credentials, instructions, memory, history, skills and plugins", "Mutator account store", "credential", kept="whole profiles (credentials, instructions, memory, history, skills and plugins); requires --provider-accounts", provider=True),
    Entry("codex", "seeddesk-accounts", "Managed Codex account profiles: credentials, instructions, memory, history, skills and plugins", "Mutator account store", "credential", kept="whole profiles (credentials, instructions, memory, history, skills and plugins); requires --provider-accounts", provider=True),
    Entry("gemini", "seeddesk-accounts", "Managed Gemini account profiles: the Antigravity CLI's sign-in, settings, skills and history", "Mutator account store", "credential", kept="whole profiles (sign-in, settings, skills and history); requires --provider-accounts", provider=True),
    Entry("home", "Videos", "Saved recordings", "desktop recorder and other programs", "state", kept="the person's recordings"),
    Entry("config", "wireplumber", "Empty WirePlumber configuration placeholder created for camera access", "first setup and camera host check", "configuration", True, kept="contains the person's WirePlumber overrides", empty_only=True),
    Entry("data", "wireplumber", "Empty WirePlumber data placeholder created for camera access", "first setup and camera host check", "state", True, kept="contains the person's WirePlumber overrides", empty_only=True),
    Entry("config", "pipewire", "Empty PipeWire configuration placeholder created for camera access", "first setup and camera host check", "configuration", True, kept="contains the person's PipeWire overrides", empty_only=True),
    Entry("data", "flatpak/db", "Shared Flatpak PermissionStore database directory prepared for camera access", "first setup and PermissionStore", "state", kept="shared Flatpak PermissionStore data", empty_only=True),
    Entry("config", "mimeapps.list", "Default application choices", "Settings and other desktops", "configuration"),
    Entry("config", "seeddesk-mimeapps.list", "SeedDesk default application choices", "Settings", "configuration"),
    Entry("config", "seeddesk-xdg-terminals.list", "Preferred terminal choices", "Settings", "configuration"),
    Entry("home", ".cups/lpoptions", "Printing defaults", "Settings and CUPS", "configuration"),
    Entry("data", "keyrings", "Shared keyring files", "keyring service", "credential", kept="the person's credentials; keyring entries are never removed"),
    Entry("home", ".rustup", "Rust toolchains", "rustup", "state", kept="other Rust projects may use them"),
)


class Refusal(Exception):
    pass


def absolute(value: str | Path, label: str) -> Path:
    path = Path(value)
    if not path.is_absolute() or ".." in path.parts:
        raise Refusal(f"{label} must name an absolute path without '..'.")
    return path


def roots(environ: dict[str, str]) -> dict[str, tuple[Path, ...]]:
    home = absolute(environ.get("HOME", ""), "HOME")
    result = {"home": (home,)}
    # The account runtime writer uses the NSS home, independently of HOME/XDG.
    account_home = absolute(pwd.getpwuid(os.getuid()).pw_dir, "account home")
    result["account"] = (account_home / locations.resolve("ACCOUNT_RUNTIME_ROOT_RELATIVE"),)
    result["account-parent"] = (result["account"][0].parent,)
    providers = {key for key, _, _ in PROVIDER_HOMES}
    for key, variable, fallback in (
        ("config", "XDG_CONFIG_HOME", ".config"),
        ("state", "XDG_STATE_HOME", ".local/state"),
        ("data", "XDG_DATA_HOME", ".local/share"),
        ("cache", "XDG_CACHE_HOME", ".cache"),
        ("runtime", "XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"),
        *PROVIDER_HOMES,
    ):
        default = home / fallback
        declared = environ.get(variable)
        # Invalid relative XDG homes are ignored by the app Home helper too.
        if key in providers and declared:
            selected = absolute(declared, variable)
        else:
            selected = Path(declared) if declared and Path(declared).is_absolute() else default
            selected = absolute(selected, variable)
        if key in providers and "seeddesk-accounts" in selected.parts:
            selected = Path(*selected.parts[:selected.parts.index("seeddesk-accounts")])
        # Report the legacy default as well as today's declared location.
        result[key] = (selected,) if key == "runtime" else tuple(dict.fromkeys((selected, default)))
    return result


def existing(path: Path) -> bool:
    return os.path.lexists(path)


def inventory(locations: dict[str, tuple[Path, ...]]) -> list[tuple[Entry, Path]]:
    rows = []
    seen = set()
    for entry in FOOTPRINT:
        for base in locations[entry.root]:
            paths = [base] if entry.pattern == "" else sorted(base.glob(entry.pattern))
            for path in paths:
                key = (entry, path)
                if key not in seen and existing(path):
                    rows.append(key)
                    seen.add(key)
    return rows


def group_rows(rows: list[tuple[Entry, Path]]) -> list[tuple[tuple[Entry, ...], Path]]:
    grouped: dict[Path, list[Entry]] = {}
    by_real: dict[Path, list[Entry]] = {}
    for entry, path in rows:
        entries = grouped.setdefault(path, [])
        if entry not in entries:
            entries.append(entry)
        if not os.path.islink(path):
            real = Path(os.path.realpath(path))
            real_entries = by_real.setdefault(real, [])
            if entry not in real_entries:
                real_entries.append(entry)
    result = []
    for path, entries in grouped.items():
        combined = list(entries)
        if not os.path.islink(path):
            for entry in by_real.get(Path(os.path.realpath(path)), ()):
                if entry not in combined:
                    combined.append(entry)
        result.append((tuple(combined), path))
    return result


def size(path: Path) -> tuple[int, bool]:
    """Apparent bytes, without following links or crossing filesystems."""
    total = 0
    complete = True
    seen = set()
    try:
        device = path.lstat().st_dev
    except OSError:
        return 0, False

    def visit(current: Path) -> None:
        nonlocal total, complete
        try:
            metadata = current.lstat()
            identity = (metadata.st_dev, metadata.st_ino)
            if identity in seen:
                return
            seen.add(identity)
            if metadata.st_dev != device:
                complete = False
                return
            total += metadata.st_size
            if stat.S_ISDIR(metadata.st_mode):
                with os.scandir(current) as children:
                    for child in children:
                        visit(Path(child.path))
        except OSError:
            complete = False

    visit(path)
    return total, complete


def show_path(path: Path, description: str) -> None:
    count, complete = size(path)
    value = float(count)
    unit = "B"
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if value < 1024 or unit == "TiB":
            break
        value /= 1024
    print(f"  {path}: {value:.1f} {unit}{'' if complete else ' (partial size)'} — {description}")


@contextmanager
def parent_directory(path: Path):
    """Pin ancestors: neither a link nor a renamed parent can redirect deletion."""
    descriptor = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        for component in path.parent.parts[1:]:
            try:
                child = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                                dir_fd=descriptor)
            except OSError as error:
                if stat.S_ISLNK(os.stat(component, dir_fd=descriptor, follow_symlinks=False).st_mode):
                    raise Refusal(f"Parent {component!r} is a symbolic link; purge does not follow symlinked parents. "
                                  "No files below this parent will be removed.") from error
                raise
            os.close(descriptor)
            descriptor = child
        yield descriptor
    finally:
        os.close(descriptor)


def mount_id(descriptor: int) -> int:
    """Descriptor-local mount identity from kernel fdinfo; never fall back to st_dev."""
    try:
        info = (FDINFO / str(descriptor)).read_text(encoding="ascii")
    except (OSError, UnicodeDecodeError) as error:
        raise Refusal(f"cannot read mount identity for descriptor {descriptor}: {error}") from error
    for line in info.splitlines():
        if line.startswith("mnt_id:"):
            raw = line[len("mnt_id:"):]
            if raw.startswith("\t"):
                value = raw[1:]
                if value and value.isascii() and value.isdecimal():
                    return int(value)
            raise Refusal(f"malformed mount identity for descriptor {descriptor}.")
    raise Refusal(f"mount identity is missing for descriptor {descriptor}.")


def _open_checked_mount(parent: int, name: str, metadata: os.stat_result,
                        expected_mount: int, *, directory: bool) -> int:
    flags = (os.O_RDONLY | os.O_DIRECTORY if directory else os.O_PATH) | os.O_NOFOLLOW | os.O_CLOEXEC
    descriptor = os.open(name, flags, dir_fd=parent)
    try:
        opened = os.fstat(descriptor)
        if opened.st_dev != metadata.st_dev or opened.st_ino != metadata.st_ino:
            raise Refusal(f"{name} changed while checking its mount boundary.")
        if mount_id(descriptor) != expected_mount:
            raise Refusal(f"{name} crosses into another mount.")
    except BaseException:
        os.close(descriptor)
        raise
    return descriptor


def inspect_tree(parent: int, name: str, device: int | None = None,
                 expected_mount: int | None = None) -> None:
    if device is None:
        device = os.fstat(parent).st_dev
    if expected_mount is None:
        expected_mount = mount_id(parent)
    metadata = os.stat(name, dir_fd=parent, follow_symlinks=False)
    if metadata.st_uid != os.getuid():
        raise Refusal(f"{name} is not owned by this account.")
    if metadata.st_dev != device:
        raise Refusal(f"{name} crosses into another filesystem.")
    if stat.S_ISDIR(metadata.st_mode):
        descriptor = _open_checked_mount(parent, name, metadata, expected_mount, directory=True)
        try:
            for child in os.listdir(descriptor):
                inspect_tree(descriptor, child, device, expected_mount)
        finally:
            os.close(descriptor)
    elif not stat.S_ISLNK(metadata.st_mode):
        descriptor = _open_checked_mount(parent, name, metadata, expected_mount, directory=False)
        os.close(descriptor)


def eligible(entry: Entry, path: Path, provider_accounts: bool, include_settings: bool = False) -> tuple[bool, str]:
    if not entry.purge and not (entry.provider and provider_accounts) and not (entry.settings and include_settings):
        return False, entry.kept
    if entry.installation:
        try:
            account_state = Path(locations.RuntimeLocations.for_uid(os.getuid()).resolve("STATE_DIRECTORY"))
        except (OSError, ValueError) as error:
            return False, f"cannot resolve this account's state directory: {error}"
        for state in (account_state, SYSTEM_STATE):
            try:
                state.lstat()
            except FileNotFoundError:
                pass
            except OSError as error:
                return False, f"cannot establish that state at {state} is absent: {error}"
            else:
                return False, f"installation records and last good builds are needed while {state} exists; its retained content needs manual review"
    try:
        with parent_directory(path) as parent:
            metadata = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
            if stat.S_ISLNK(metadata.st_mode):
                return False, "a symbolic link does not prove SeedDesk ownership"
            if entry.file and entry.socket:
                return False, "invalid footprint entry declaration"
            expected_type = stat.S_ISSOCK if entry.socket else stat.S_ISREG if entry.file else stat.S_ISDIR
            if not expected_type(metadata.st_mode):
                return False, "unexpected file type"
            parent_stat = os.fstat(parent)
            if metadata.st_dev != parent_stat.st_dev:
                return False, "a mounted filesystem is kept"
            parent_mount = mount_id(parent)
            descriptor = _open_checked_mount(parent, path.name, metadata, parent_mount,
                                             directory=not (entry.file or entry.socket))
            try:
                if entry.theme:
                    if not re.fullmatch(r"SeedDesk-[0-9a-f]{16}", path.name):
                        return False, "not a generated theme name"
                    marker = os.open(entry.marker, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=descriptor)
                    with os.fdopen(marker, "rb") as stream:
                        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                            return False, "theme ownership marker is not a regular file"
                        if b"X-SeedDesk-Generated=true" not in stream.read(8193).splitlines():
                            return False, "theme ownership marker is missing"
            finally:
                os.close(descriptor)
            if not entry.empty_only:
                inspect_tree(parent, path.name, parent_stat.st_dev, parent_mount)
    except (OSError, Refusal) as error:
        return False, f"cannot prove safe removal: {error}"
    if entry.empty_only:
        return True, "remove only if empty after the other planned removals; unknown content is kept"
    return True, "whole provider profile" if entry.provider else "declared SeedDesk settings" if entry.settings else "declared expendable SeedDesk files"


def retained_content(entry: Entry) -> bool:
    return not entry.purge and not entry.provider and not entry.settings


def eligible_entries(entries: tuple[Entry, ...], path: Path, provider_accounts: bool,
                     include_settings: bool = False) -> tuple[bool, str, bool]:
    """A path matching multiple declarations is removable only when every declaration allows it."""
    refusals: list[tuple[Entry, str]] = []
    for entry in entries:
        allowed, reason = eligible(entry, path, provider_accounts, include_settings)
        if not allowed:
            refusals.append((entry, reason))
    if refusals:
        for entry, reason in refusals:
            if retained_content(entry):
                return False, reason, False
        return False, refusals[0][1], False
    if any(entry.empty_only for entry in entries):
        return True, "remove only if empty after the other planned removals; unknown content is kept", True
    reason = ("whole provider profile" if any(entry.provider for entry in entries)
              else "declared SeedDesk settings" if any(entry.settings for entry in entries)
              else "declared expendable SeedDesk files")
    return True, reason, False


def remove_at(parent: int, name: str, device: int, expected_mount: int | None = None) -> None:
    if expected_mount is None:
        expected_mount = mount_id(parent)
    metadata = os.stat(name, dir_fd=parent, follow_symlinks=False)
    if metadata.st_uid != os.getuid() or metadata.st_dev != device:
        raise Refusal(f"{name} changed ownership or filesystem during purge.")
    if stat.S_ISDIR(metadata.st_mode):
        descriptor = _open_checked_mount(parent, name, metadata, expected_mount, directory=True)
        try:
            for child in sorted(os.listdir(descriptor), key=lambda entry: (entry.endswith(".lock"), entry)):
                remove_at(descriptor, child, device, expected_mount)
        finally:
            os.close(descriptor)
        os.rmdir(name, dir_fd=parent)
    else:
        if not stat.S_ISLNK(metadata.st_mode):
            descriptor = _open_checked_mount(parent, name, metadata, expected_mount, directory=False)
            os.close(descriptor)
        os.unlink(name, dir_fd=parent)


def query(arguments: list[str]) -> str:
    try:
        result = subprocess.run(arguments, capture_output=True, text=True, timeout=15, check=False)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise Refusal(f"Cannot establish whether SeedDesk is stopped: {error}") from error
    if result.returncode:
        raise Refusal(f"Cannot establish whether SeedDesk is stopped: {' '.join(arguments[:2])} failed.")
    return result.stdout


def _path_exists_strict(path: Path, label: str) -> bool:
    try:
        os.lstat(path)
    except FileNotFoundError:
        return False
    except OSError as error:
        raise Refusal(f"Cannot inspect {label} at {path}: {error}") from error
    return True


def require_stopped(environ: dict[str, str]) -> None:
    if environ.get("SEEDDESK_MUTATOR_CHAT_ID"):
        raise Refusal("Purge cannot run inside a SeedDesk Mutator chat. Stop SeedDesk first and use a host terminal.")
    for unit in ("seeddesk.service", "seeddesk-login.service", "seeddesk-restart.service", "seeddesk-background-work.service"):
        arguments = ["/usr/bin/systemctl", "show", unit, "--no-pager",
                     "--property=ActiveState", "--property=MainPID", "--property=LoadState"]
        try:
            result = subprocess.run(arguments, capture_output=True, text=True, timeout=15, check=False)
        except (OSError, subprocess.TimeoutExpired) as error:
            raise Refusal(f"Cannot check whether {unit} is stopped: {error}") from error
        fields = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
        absent = result.returncode == 4 and fields.get("LoadState") == "not-found"
        if (result.returncode and not absent) or fields.get("ActiveState") not in ("inactive", "failed") or fields.get("MainPID") != "0":
            raise Refusal(f"{unit} is running, or its stopped state cannot be established. Stop SeedDesk first; purge never stops it.")
    user_unit = "seeddesk-load-saved-build.service"
    fixed_runtime_dir = USER_RUNTIME_ROOT / str(os.getuid())
    fixed_bus = fixed_runtime_dir / "bus"
    fixed_bus_exists = _path_exists_strict(fixed_bus, "user bus")
    declared_runtime = environ.get("XDG_RUNTIME_DIR", "")
    declared_bus_exists = (
        not fixed_bus_exists
        and bool(declared_runtime)
        and Path(declared_runtime).is_absolute()
        and ".." not in Path(declared_runtime).parts
        and _path_exists_strict(Path(declared_runtime) / "bus", "configured user bus")
    )
    user_env = dict(environ)
    user_env["LC_ALL"] = "C"
    if fixed_bus_exists or not declared_bus_exists:
        user_env["XDG_RUNTIME_DIR"] = str(fixed_runtime_dir)
        user_env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={fixed_bus}"
    else:
        user_env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={Path(declared_runtime) / 'bus'}"
    user_arguments = ["/usr/bin/systemctl", "--user", "show", user_unit, "--no-pager",
                      "--property=ActiveState", "--property=MainPID", "--property=LoadState"]
    try:
        user_result = subprocess.run(
            user_arguments,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
            env=user_env,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise Refusal(f"Cannot check whether {user_unit} is stopped: {error}") from error
    user_fields = dict(line.split("=", 1) for line in user_result.stdout.splitlines() if "=" in line)
    user_absent = user_result.returncode == 4 and user_fields.get("LoadState") == "not-found"
    no_user_bus = (
        user_result.returncode != 0
        and not user_fields
        and not fixed_bus_exists
        and not declared_bus_exists
        and any(phrase in (user_result.stderr or "").lower() for phrase in (
            "failed to connect to bus",
            "failed to connect to user scope bus",
            "no medium found",
            "cannot determine user",
        ))
    )
    if not no_user_bus and (
        (user_result.returncode and not user_absent)
        or user_fields.get("ActiveState") not in ("inactive", "failed")
        or user_fields.get("MainPID") != "0"
    ):
        raise Refusal(f"{user_unit} is running, or its stopped state cannot be established. Finish or cancel the saved-build load first; purge never stops it.")
    launchers = query(["/usr/bin/systemctl", "list-units", "--all", "--plain", "--no-legend", "--no-pager",
                      "seeddesk-launcher@*.service", "seeddesk-login@*.service"])
    for line in launchers.splitlines():
        fields = line.split()
        if len(fields) < 4 or not re.fullmatch(r"seeddesk-(?:launcher|login)@.+\.service", fields[0]) or fields[2] not in ("inactive", "failed"):
            raise Refusal("A SeedDesk login or launcher is running, or its state cannot be established. Stop SeedDesk first.")
    try:
        recorded = LOGIN_RECORD.read_text().strip()
    except FileNotFoundError:
        recorded = ""
    except OSError as error:
        raise Refusal(f"Cannot check SeedDesk's recorded login: {error}") from error
    recorded_id = None
    if recorded.startswith("/sys/fs/cgroup/") and ".." not in Path(recorded).parts:
        match = re.fullmatch(r"session-([A-Za-z0-9]+)\.scope", Path(recorded).name)
        if match:
            recorded_id = match[1]
    logins = query(["/usr/bin/loginctl", "list-sessions", "--no-legend", "--no-pager"])
    for line in logins.splitlines():
        fields = line.split()
        if not fields or not re.fullmatch(r"[A-Za-z0-9]+", fields[0]):
            raise Refusal("Cannot establish a login's identity.")
        identity = fields[0]
        detail = query(["/usr/bin/loginctl", "show-session", identity, "--property=Desktop", "--property=Service", "--no-pager"])
        values = dict(line.split("=", 1) for line in detail.splitlines() if "=" in line)
        if "Desktop" not in values or "Service" not in values:
            raise Refusal("Cannot establish a login's desktop and service.")
        if identity == recorded_id or "seeddesk" in values["Desktop"].lower().split(":") or values["Service"] == "seeddesk-login":
            raise Refusal("A SeedDesk login is still open. Stop SeedDesk first; purge never stops it.")


MAX_INSTALLATIONS_ENTRIES = 256


def _acquire_existing_lock(dir_fd: int, dir_mount: int, name: str, contended_message: str) -> int | None:
    uid = os.getuid()
    parent_dev = os.fstat(dir_fd).st_dev
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
    try:
        fd = os.open(name, flags, dir_fd=dir_fd)
    except FileNotFoundError:
        return None
    except OSError as error:
        raise Refusal(f"Cannot safely open account lock {name}: {error}") from error
    locked = False
    try:
        st = os.fstat(fd)
        if (
            not stat.S_ISREG(st.st_mode)
            or st.st_uid != uid
            or st.st_nlink != 1
            or (st.st_mode & 0o077) != 0
            or st.st_dev != parent_dev
            or mount_id(fd) != dir_mount
        ):
            raise Refusal(f"Unsafe account coordination lock {name}.")
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise Refusal(contended_message) from error
        locked = True
        try:
            after_name = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
        except OSError as error:
            raise Refusal(f"Account coordination lock {name} changed while acquiring purge lock.") from error
        after_fd = os.fstat(fd)
        if (
            not stat.S_ISREG(after_fd.st_mode)
            or after_fd.st_dev != after_name.st_dev
            or after_fd.st_ino != after_name.st_ino
            or after_fd.st_uid != uid
            or after_fd.st_nlink != 1
            or (after_fd.st_mode & 0o077) != 0
            or mount_id(fd) != dir_mount
        ):
            raise Refusal(f"Account coordination lock {name} changed while acquiring purge lock.")
        return fd
    except BaseException:
        try:
            if locked:
                try:
                    fcntl.flock(fd, fcntl.LOCK_UN)
                except OSError:
                    pass
        finally:
            os.close(fd)
        raise


def _open_pinned_directory(parent: int, name: str, metadata: os.stat_result, uid: int) -> int:
    fd = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
    try:
        opened = os.fstat(fd)
        if opened.st_dev != metadata.st_dev or opened.st_ino != metadata.st_ino or opened.st_uid != uid:
            raise Refusal(f"{name} changed while acquiring purge lock.")
    except BaseException:
        os.close(fd)
        raise
    return fd


@contextmanager
def hold_account_purge_locks(
    runtime_root: Path,
    *,
    require_same_mount_runtime: bool,
    require_same_mount_installations: bool,
):
    """Hold non-blocking exclusive locks on existing account coordination and
    saved-build locks across purge recheck and removal, without creating files
    or following symlinks/mounts."""
    held_fds: list[int] = []
    uid = os.getuid()
    try:
        with parent_directory(runtime_root) as runtime_parent:
            try:
                runtime_meta = os.stat(runtime_root.name, dir_fd=runtime_parent, follow_symlinks=False)
            except FileNotFoundError:
                runtime_meta = None
            if runtime_meta is not None:
                if stat.S_ISLNK(runtime_meta.st_mode) or not stat.S_ISDIR(runtime_meta.st_mode):
                    raise Refusal(f"{runtime_root} is no longer a directory.")
                if runtime_meta.st_uid != uid:
                    raise Refusal(f"{runtime_root} is owned by another user.")
                if require_same_mount_runtime:
                    parent_stat = os.fstat(runtime_parent)
                    if runtime_meta.st_dev != parent_stat.st_dev:
                        raise Refusal(f"{runtime_root} crosses into another filesystem.")
                    parent_mount = mount_id(runtime_parent)
                    runtime_fd = _open_checked_mount(runtime_parent, runtime_root.name, runtime_meta, parent_mount, directory=True)
                else:
                    runtime_fd = _open_pinned_directory(runtime_parent, runtime_root.name, runtime_meta, uid)
                try:
                    runtime_mount = mount_id(runtime_fd)
                    runtime_dev = os.fstat(runtime_fd).st_dev
                    for lock_name in ("install.lock", "data-import.lock"):
                        fd = _acquire_existing_lock(
                            runtime_fd,
                            runtime_mount,
                            lock_name,
                            "An account installation or data import is active; wait and retry.",
                        )
                        if fd is not None:
                            held_fds.append(fd)
                    try:
                        inst_meta = os.stat("installations", dir_fd=runtime_fd, follow_symlinks=False)
                    except FileNotFoundError:
                        inst_meta = None
                    if inst_meta is not None:
                        if stat.S_ISLNK(inst_meta.st_mode) or not stat.S_ISDIR(inst_meta.st_mode):
                            if require_same_mount_installations:
                                raise Refusal(f"{runtime_root / 'installations'} is no longer a directory.")
                            inst_meta = None
                        elif inst_meta.st_uid != uid:
                            if require_same_mount_installations:
                                raise Refusal(f"{runtime_root / 'installations'} is owned by another user.")
                            inst_meta = None
                    if inst_meta is not None:
                        if require_same_mount_installations:
                            if inst_meta.st_dev != runtime_dev:
                                raise Refusal(f"{runtime_root / 'installations'} crosses into another filesystem.")
                            inst_fd = _open_checked_mount(runtime_fd, "installations", inst_meta, runtime_mount, directory=True)
                        else:
                            inst_fd = _open_pinned_directory(runtime_fd, "installations", inst_meta, uid)
                        try:
                            inst_mount = mount_id(inst_fd)
                            inst_dev = os.fstat(inst_fd).st_dev
                            store_fd = _acquire_existing_lock(
                                inst_fd,
                                inst_mount,
                                "installations.lock",
                                "A saved-build operation is active; wait and retry.",
                            )
                            if store_fd is not None:
                                held_fds.append(store_fd)
                            entries: list[str] = []
                            with os.scandir(inst_fd) as children:
                                for child in children:
                                    if len(entries) >= MAX_INSTALLATIONS_ENTRIES:
                                        raise Refusal(f"{runtime_root / 'installations'} exceeds its entry inspection limit.")
                                    entries.append(child.name)
                            for name in sorted(entries):
                                child_st = os.stat(name, dir_fd=inst_fd, follow_symlinks=False)
                                if stat.S_ISLNK(child_st.st_mode) or not stat.S_ISDIR(child_st.st_mode):
                                    continue
                                if child_st.st_uid != uid:
                                    if require_same_mount_installations:
                                        raise Refusal(f"{runtime_root / 'installations' / name} is owned by another user.")
                                    continue
                                if require_same_mount_installations:
                                    if child_st.st_dev != inst_dev:
                                        raise Refusal(f"{runtime_root / 'installations' / name} crosses into another filesystem.")
                                    child_fd = _open_checked_mount(inst_fd, name, child_st, inst_mount, directory=True)
                                else:
                                    child_fd = _open_pinned_directory(inst_fd, name, child_st, uid)
                                try:
                                    child_mount = mount_id(child_fd)
                                    load_fd = _acquire_existing_lock(
                                        child_fd,
                                        child_mount,
                                        ".load.lock",
                                        f"A saved-build load is active for {name}; finish or cancel it and retry.",
                                    )
                                    if load_fd is not None:
                                        held_fds.append(load_fd)
                                finally:
                                    os.close(child_fd)
                        finally:
                            os.close(inst_fd)
                finally:
                    os.close(runtime_fd)
        yield
    finally:
        for fd in reversed(held_fds):
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            except OSError:
                pass
            try:
                os.close(fd)
            except OSError:
                pass


def _targets_subtree(plan: list[tuple[tuple[Entry, ...], Path]], root: Path) -> bool:
    return any(path == root or root in path.parents for _entries, path in plan)


def _removal_sort_key(row: tuple[tuple[Entry, ...], Path], account_root: Path) -> tuple[int, int, str]:
    entries, path = row
    if any(entry.empty_only for entry in entries):
        phase = 3
    elif path in (account_root / "install.lock", account_root / "data-import.lock"):
        phase = 2
    elif path == account_root / "artifact":
        phase = 1
    else:
        phase = 0
    return (phase, -len(path.parts), str(path))


# The variables a managed provider command points into its profile: each
# provider's directory, and for Gemini also HOME and the CLI's app data, which
# the Mutator and Settings' Open in CLI set to the profile and a folder in it.
PROFILE_VARIABLES = frozenset(os.fsencode(variable) for _, variable, _ in PROVIDER_HOMES) | {
    b"HOME", b"ANTIGRAVITY_APP_DATA_DIR"}


def require_unused_profiles(paths: list[Path]) -> None:
    """Own processes only; an unreadable environment cannot prove a profile idle."""
    targets = [path.resolve() for path in paths]
    for process in PROC.iterdir():
        if not process.name.isdecimal():
            continue
        try:
            if process.stat().st_uid != os.getuid():
                continue
            environment = process.joinpath("environ").read_bytes()
        except (FileNotFoundError, ProcessLookupError):
            continue
        except OSError as error:
            raise Refusal(f"Cannot check whether process {process.name} uses a provider profile: {error}") from error
        for field in environment.split(b"\0"):
            key, separator, value = field.partition(b"=")
            if separator and key in PROFILE_VARIABLES and value:
                selected = Path(os.fsdecode(value))
                if not selected.is_absolute():
                    try:
                        selected = process.joinpath("cwd").resolve(strict=True) / selected
                    except OSError as error:
                        raise Refusal(f"Cannot resolve process {process.name}'s provider profile: {error}") from error
                selected = selected.resolve()
                if any(selected == target or target in selected.parents for target in targets):
                    raise Refusal(f"Process {process.name} uses a managed provider profile. Close that chat or terminal session first.")


def profile_confirmation(paths: list[Path]) -> None:
    if not paths:
        return
    print("\nProvider deletion removes whole profiles: credentials, CLAUDE.md or other instructions, "
          "projects/ memory and history, skills/ and plugins/.")
    for path in paths:
        for profile in sorted(path.iterdir()):
            if profile.is_dir() and not profile.is_symlink():
                contents = ", ".join(child.name + ("/" if child.is_dir() else "") for child in sorted(profile.iterdir()))
                print(f"  Profile {profile}: contains {contents or '(empty)'}")


def git(root: Path, *arguments: str) -> str:
    result = subprocess.run(["git", "-C", str(root), *arguments], capture_output=True,
                            text=True, timeout=15, check=False)
    if result.returncode:
        raise Refusal(result.stderr.strip() or "Cannot inspect the SeedDesk repository.")
    return result.stdout.strip()


def read_json(path: Path) -> dict:
    try:
        value = json.loads(path.read_text())
    except FileNotFoundError:
        return {}
    if not isinstance(value, dict):
        raise Refusal(f"{path} is not a JSON object.")
    return value


def transcript_header(path: Path) -> dict:
    # Use the transcript reader's record parser, stopping at the header rather
    # than replaying the conversation. A broken file cannot hide later chats.
    try:
        with path.open(encoding="utf-8", errors="replace") as lines:
            for record in chat_transcript.records_of(islice(lines, 32)):
                if record.get("kind") == "created":
                    return record
        raise Refusal("no chat header")
    except (OSError, ValueError, Refusal) as error:
        print(f"  Repository coverage incomplete for {path}: {error}")
        return {}


# Beside the real checkout, as crates/seeddesk-mutator-backend/src/store/quarantine.rs
# (QUARANTINE_STORAGE_ROOT_NAME, quarantine_storage_directory) places it.
QUARANTINE_STORAGE_ROOT_NAME = ".seeddesk-mutator-quarantine"


def quarantine_report(canonical: Path) -> None:
    """Report Quarantine storage and how to remove it by hand; never remove it."""
    real = Path(os.path.realpath(canonical))
    root = real.parent / QUARANTINE_STORAGE_ROOT_NAME
    storage = root / real.name
    if not existing(storage):
        return
    show_path(storage, "Quarantine chats' cells and the pull-request copies their reviews read; KEEP while a Quarantine chat runs")
    print(f"  Each Quarantine chat's cell in {storage / 'cells'} holds a copy of a provider sign-in: these are credentials.")
    print("  Archiving a Quarantine chat removes its cell. Once no Quarantine chat runs and you need none of their reviews, remove the folder:")
    print(f"    rm -rf -- {shlex.quote(str(storage))}")
    print(f"    rmdir -- {shlex.quote(str(root))}  # only succeeds once no other checkout keeps Quarantine storage there")


def repository_report(root: Path, home: Path) -> None:
    print("\nRepository storage (report only; purge never touches it):")
    try:
        common = Path(git(root, "rev-parse", "--path-format=absolute", "--git-common-dir"))
        canonical = common.parent if common.name == ".git" else root
        shared = common / "seeddesk"
        show_path(canonical, "canonical checkout, including Git and any local work")
        if existing(shared):
            show_path(shared, "SeedDesk repository state; includes conversations")
        logs = shared / "mutator-chats"
        print(f"  KEEP conversations and attachments under {logs}: they are the person's conversations.")
        print("  KEEP source and Git history. No recursive delete command for the checkout or .git/seeddesk is safe for conversations and local work.")
        bases = {canonical.parent}
        settings = read_json(shared / "mutator-settings.json")
        for value in settings.get("worktree_storage_bases", []):
            bases.add(absolute(value, "Mutator worktree storage base"))
        storages = {base / ".seeddesk-mutator-worktrees" / canonical.name for base in bases}
        # Durable placement records also cover bases since removed from Settings.
        for record in sorted((shared / "mutator-storage").glob("*.json")):
            value = read_json(record).get("worktree")
            if isinstance(value, str):
                path = absolute(value, "recorded chat workspace")
                storages.update(p for p in path.parents if p.parent.name == ".seeddesk-mutator-worktrees")
        for log in sorted(logs.glob("*.jsonl")):
            if re.fullmatch(r"[0-9a-f]{32}\.jsonl", log.name):
                try:
                    value = transcript_header(log).get("worktree")
                    if isinstance(value, str):
                        path = absolute(value, "recorded chat workspace")
                        storages.update(p for p in path.parents if p.parent.name == ".seeddesk-mutator-worktrees")
                except Refusal as error:
                    print(f"  Repository coverage incomplete for {log}: {error}")
        worktrees = []
        for line in git(canonical, "worktree", "list", "--porcelain", "-z").split("\0"):
            if line.startswith("worktree "):
                path = absolute(line[9:], "Git worktree")
                worktrees.append(path)
                storages.update(p for p in path.parents if p.parent.name == ".seeddesk-mutator-worktrees")
        for storage in sorted(storages):
            if existing(storage):
                show_path(storage, "Mutator workspaces, private payloads and local changes; KEEP")
        quarantine_report(canonical)
        print("  After closing chats and exporting any work, Git can remove a clean registered worktree (no --force):")
        for path in sorted(worktrees):
            if path != canonical and any(storage in path.parents for storage in storages):
                print(f"    git -C {shlex.quote(str(canonical))} worktree remove -- {shlex.quote(str(path))}")
        print("  Generated build/cache directories can be removed manually after stopping SeedDesk and all jobs; inspect each path first:")
        # SDScheduler's job and flake proofs are two line files beside its state; `proofs/` keeps the first
        # SeedDesk build of each asset repository commit. Every one of them is regained by gating again.
        for path in (canonical / "target", shared / "compiler-cache", shared / "component-outputs",
                     shared / "canonical-builds", shared / "proofs", shared / "sdscheduler" / "proofs.txt",
                     shared / "sdscheduler" / "proofs_flake.txt"):
            if existing(path):
                show_path(path, "rebuildable outputs (included in totals above)")
                print(f"    rm -rf -- {shlex.quote(str(path))}")
    except (OSError, ValueError, TypeError, subprocess.TimeoutExpired, Refusal) as error:
        print(f"  Repository coverage incomplete: {error}")
    fresh = home / ".cache/seeddesk-fresh-install"
    if existing(fresh):
        show_path(fresh, "throwaway fresh-install VM cache; report only")
        print(f"  After stopping fresh-install runs: rm -rf -- {shlex.quote(str(fresh))}")


def report(rows: list[tuple[Entry, Path]], provider_accounts: bool, include_settings: bool = False) -> list[tuple[tuple[Entry, ...], Path]]:
    print("This account's declared SeedDesk footprint (apparent sizes; parent totals overlap children):")
    grouped = group_rows(rows)
    verdicts = [(entries, path, *eligible_entries(entries, path, provider_accounts, include_settings))
                for entries, path in grouped]
    kept_roots: set[Path] = set()
    for entries, path, remove, _reason, _empty_only in verdicts:
        if not remove and any(
            (not entry.purge and not (entry.provider and provider_accounts) and not (entry.settings and include_settings))
            or entry.installation
            for entry in entries
        ):
            kept_roots.add(path)
            if not os.path.islink(path):
                kept_roots.add(Path(os.path.realpath(path)))
    plan = []
    for entries, path, remove, reason, empty_only in verdicts:
        if remove and not empty_only:
            candidates = {path}
            if not os.path.islink(path):
                candidates.add(Path(os.path.realpath(path)))
            protected = next((kept for kept in kept_roots
                              if any(candidate != kept and candidate in kept.parents for candidate in candidates)),
                             None)
            if protected is not None:
                remove = False
                reason = f"contains retained path {protected}"
        descriptions = "; ".join(dict.fromkeys(entry.description for entry in entries))
        kinds = ", ".join(dict.fromkeys(entry.kind for entry in entries))
        writers = ", ".join(dict.fromkeys(entry.writer for entry in entries))
        show_path(path, f"{descriptions}; {kinds}; writer: {writers}")
        print(f"    {'REMOVE on purge' if remove else 'KEEP'} — {reason}")
        if remove:
            plan.append((entries, path))
    plan = [(entries, path) for entries, path in plan if not any(
        other != path and other in path.parents and not any(entry.empty_only for entry in parent)
        for parent, other in plan)]
    print("\nAlways kept: recordings in ~/Videos and recoverable recording drafts; default-app and printing choices; keyring entries; user documents, Notepad drafts, Paint recovery copies, unfinished Calculator sessions, Stopwatch laps and timers, and asset-repository clones.")
    print("Repository app state outside the managed clone/build store is not covered: no generic app state declaration exists. Consult each app's documentation; unknown directories are kept.")
    print("SeedDesk settings, built-in app layouts, lock-screen cards and warning dismissals are kept unless --include-settings is given.")
    print("Provider account profiles (credentials, instructions, memory, history, skills and plugins) are kept unless --provider-accounts is given; the providers' default profiles are always kept.")
    toolchain = rust_toolchain.checkout_toolchain(ROOT)
    print(f"Rust toolchains in ~/.rustup are kept because other projects may use them. Optional manual removal of SeedDesk's pin: rustup toolchain uninstall {shlex.quote(toolchain)}")
    return plan


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("report", "purge"))
    parser.add_argument("--yes", action="store_true", help="confirm the displayed purge plan without a terminal")
    parser.add_argument("--provider-accounts", action="store_true", help="also delete whole managed provider profiles: credentials, instructions, memory, history, skills and plugins")
    parser.add_argument("--include-settings", action="store_true", help="also remove SeedDesk preferences, built-in app layouts, lock-screen cards and warning dismissals; keep drafts, recovery copies, Calculator sessions, laps and timers")
    args = parser.parse_args(argv)
    try:
        if os.getuid() == 0 or os.geteuid() != os.getuid():
            raise Refusal("Run this unprivileged as the account whose files you want to report or purge.")
        locations = roots(dict(os.environ))
        rows = inventory(locations)
        if args.command == "purge":
            require_stopped(dict(os.environ))
        plan = report(rows, args.provider_accounts, args.include_settings)
        profiles = [path for entries, path in plan if any(entry.provider for entry in entries)]
        profile_confirmation(profiles)
        if args.command == "report":
            repository_report(ROOT, locations["home"][0])
            return 0
        if profiles:
            require_unused_profiles(profiles)
        if not args.yes and not sys.stdin.isatty():
            raise Refusal("Purge needs a terminal for confirmation, or an explicit --yes.")
        if not plan:
            print("\nNothing eligible for purge.")
            return 0
        if not args.yes:
            if input(f"\nRemove these {len(plan)} declared paths? [y/N] ").strip().lower() not in ("y", "yes"):
                print("Nothing removed.")
                return 0
        # Recheck after the person may have spent time reading the plan, holding
        # existing account and saved-build coordination locks across removal
        # whenever the plan touches the account runtime.
        account_root = locations["account"][0]
        targets_account = _targets_subtree(plan, account_root)
        targets_runtime_dir = any(path == account_root for _entries, path in plan)
        targets_installations = _targets_subtree(plan, account_root / "installations")
        lock_guard = (
            hold_account_purge_locks(
                account_root,
                require_same_mount_runtime=targets_runtime_dir,
                require_same_mount_installations=targets_installations,
            )
            if targets_account
            else nullcontext()
        )
        with lock_guard:
            require_stopped(dict(os.environ))
            if profiles:
                require_unused_profiles(profiles)
            for entries, path in plan:
                allowed, reason, _ = eligible_entries(entries, path, args.provider_accounts, args.include_settings)
                if not allowed:
                    raise Refusal(f"{path} changed since the plan: {reason}")
            for entries, path in sorted(plan, key=lambda row: _removal_sort_key(row, account_root)):
                empty_only = any(entry.empty_only for entry in entries)
                with parent_directory(path) as parent:
                    metadata = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
                    if stat.S_ISLNK(metadata.st_mode):
                        raise Refusal(f"{path} became a symbolic link.")
                    parent_stat = os.fstat(parent)
                    parent_mount = mount_id(parent)
                    if empty_only:
                        if metadata.st_uid != os.getuid() or metadata.st_dev != parent_stat.st_dev:
                            raise Refusal(f"{path} changed ownership or filesystem.")
                        pinned = _open_checked_mount(parent, path.name, metadata, parent_mount, directory=True)
                        os.close(pinned)
                        try:
                            os.rmdir(path.name, dir_fd=parent)
                        except OSError as error:
                            if error.errno not in (errno.ENOTEMPTY, errno.EEXIST):
                                raise
                            print(f"Kept {path}: still contains retained or unknown files")
                            continue
                    else:
                        inspect_tree(parent, path.name, parent_stat.st_dev, parent_mount)
                        remove_at(parent, path.name, parent_stat.st_dev, parent_mount)
                print(f"Removed {path}")
        return 0
    except (OSError, ValueError, EOFError, Refusal) as error:
        print(f"Refused: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
