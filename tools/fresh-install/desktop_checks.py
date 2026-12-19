#!/usr/bin/env python3
"""What the fresh-install run checks once SeedDesk has launched, and the guest's login setup.

The host reads SeedDesk's own evidence over SSH: its service's systemd ready
status, the events it writes to the journal, `seeddeskctl observe-desktop` and
the screen. Copied into the guest and run as root,

    desktop_checks.py prepare-greeter --display-manager lightdm --account NAME --session seeddesk

turns off the display manager's automatic login and selects SeedDesk as the
account's session, the state a person leaves who chose SeedDesk once at the
login screen. It needs only Python's standard library and atomic_file.py beside it.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import pwd
import re
import stat
import sys

import atomic_file
import private_directories

# The window Super+Q opens: the desktop's own terminal
# (SEEDTERM_APPLICATION_ID in crates/seeddesk-desktop/src/desktop/constants.rs).
TERMINAL_APPLICATION_ID = "seedterm"
# Every launch installs /usr/share/wayland-sessions/seeddesk.desktop ("SeedDesk"); LightDM passes
# the filename ("seeddesk") as XDG_SESSION_DESKTOP.
# Compare without ASCII case, matching root/spawner/display_manager.rs.
SESSION_NAME = "seeddesk"
SEEDDESK_DESKTOP = "SeedDesk"
# GDM opens the PAM session before it sends XDG_SESSION_DESKTOP, so logind
# reports no Desktop for any GDM login; the spawner admits an empty Desktop
# from these services alone (DESKTOP_UNREPORTED in root/spawner/display_manager.rs).
DESKTOP_UNREPORTED_SERVICES = frozenset({"gdm", "gdm-password", "gdm-autologin"})


def reports_seeddesk_desktop(login: dict[str, str]) -> bool:
    desktop = login.get("Desktop") or ""
    return desktop.isascii() and desktop.lower() == SEEDDESK_DESKTOP.lower()


def seeddesk_desktop_login(login: dict[str, str]) -> bool:
    desktop = login.get("Desktop")
    return reports_seeddesk_desktop(login) or (
        desktop == "" and login.get("Service") in DESKTOP_UNREPORTED_SERVICES and login.get("Type") == "wayland")
# What the run reads from the journal; nothing else of it crosses to the host.
JOURNAL_EVENTS = ("desktop_generation_activated", "session_authentication_prompt",
                  "session_authentication_answered", "application_mapped")
# A display showing a desktop, a lock screen or a login screen has more
# colours than a black screen with a message, which is what this tells apart;
# SeedDesk's desktop is mostly dark, so brightness would not.
DRAWN_COLOURS = 8
LIGHTDM_AUTOLOGIN = re.compile(r"^\s*(autologin-user|autologin-session|autologin-user-timeout)\s*=")


def journal_events(journal: str, event: str) -> list[dict]:
    found = []
    for line in journal.splitlines():
        if f'"event":"{event}"' not in line:
            continue
        start = line.find("{")
        try:
            payload = json.loads(line[start:]) if start >= 0 else None
        except json.JSONDecodeError:
            payload = None
        if isinstance(payload, dict):
            nested = payload.get("fields")
            record = nested if isinstance(nested, dict) else payload
            if record.get("event") == event:
                found.append(record)
                continue
        found.append(dict(re.findall(r'"([a-z_]+)":"?([^",}]+)"?', line)))
    return found


def properties(text: str) -> dict[str, str]:
    return dict(line.split("=", 1) for line in text.splitlines() if "=" in line)


def observation(text: str) -> dict | None:
    try:
        value = json.loads(text)
    except json.JSONDecodeError:
        return None
    return value if isinstance(value, dict) else None


def readiness_problem(service: str, observed: str, journal: str, *,
                      active_vt: str | None = None, expected_vt: str | None = None,
                      account_controller: bool = False) -> str | None:
    unit = properties(service)
    if not account_controller and unit.get("ActiveState") != "active":
        return f"seeddesk.service is {unit.get('ActiveState') or 'unknown'}"
    # The broker tells systemd READY=1 only once every output completed a page flip.
    if not account_controller and not unit.get("StatusText", "").startswith("ready"):
        return "seeddesk.service has not reported ready: no display has shown a first frame yet"
    if expected_vt is not None and active_vt != expected_vt:
        return f"the screen shows {active_vt or 'no console'}, not {expected_vt}"
    if not journal_events(journal, "desktop_generation_activated"):
        return "the journal names no desktop generation SeedDesk activated in this boot"
    desktop = observation(observed)
    if desktop is None:
        return f"seeddeskctl observe-desktop gave no observation: {observed.strip()[:300] or 'nothing'}"
    # Account mode has no seeddesk.service READY field. The mode-aware native
    # controller verifies its endpoint; completed frames below prove the same
    # first-page-flip condition the legacy service's READY notification uses.
    outputs = desktop.get("outputs") or []
    if not outputs:
        return "SeedDesk observes no display"
    waiting = [str(output.get("name")) for output in outputs
               if not (output.get("rendering") or {}).get("completed")]
    if waiting:
        return f"no frame has completed on {', '.join(waiting)}"
    return None


def mapped_windows(observed: str, application_id: str) -> set[int]:
    desktop = observation(observed) or {}
    return {window["id"] for window in desktop.get("windows") or []
            if window.get("application_id") == application_id and window.get("mapped")}


def distinct_colours(pixels: bytes, limit: int = DRAWN_COLOURS) -> int:
    seen = set()
    for index in range(0, len(pixels) - 2, 3):
        seen.add(pixels[index:index + 3])
        if len(seen) >= limit:
            break
    return len(seen)


def key_chords(text: str) -> list[list[str]]:
    chords = []
    for character in text:
        if character.isascii() and character.isalpha():
            chords.append(["shift", character.lower()] if character.isupper() else [character])
        elif character.isascii() and character.isdigit():
            chords.append([character])
        else:
            raise ValueError(f"{character!r} has no key this run knows how to press")
    return chords


def without_autologin(text: str) -> str:
    return "".join("#" + line if LIGHTDM_AUTOLOGIN.match(line) else line
                   for line in text.splitlines(keepends=True))


def with_session(text: str, session: str) -> str:
    return with_group_values(text, "User", {"Session": session, "XSession": session})


def with_group_values(text: str, group: str, values: dict[str, str]) -> str:
    keys = tuple(values)
    lines, written, in_group, seen_group = [], set(), False, False

    def finish_group() -> None:
        lines.extend(f"{key}={values[key]}\n" for key in keys if key not in written)
        written.update(keys)

    for line in text.splitlines(keepends=True):
        stripped = line.split("#", 1)[0].strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            if in_group:
                finish_group()
            in_group = stripped == f"[{group}]"
            seen_group = seen_group or in_group
            lines.append(line if line.endswith("\n") else line + "\n")
            continue
        key = stripped.split("=", 1)[0].strip()
        if in_group and key in keys:
            if key not in written:
                lines.append(f"{key}={values[key]}\n")
                written.add(key)
            continue
        lines.append(line if line.endswith("\n") else line + "\n")
    if in_group:
        finish_group()
    if not seen_group:
        lines.extend([f"[{group}]\n", *(f"{key}={values[key]}\n" for key in keys)])
    return "".join(lines)


def rewrite(path: Path, change) -> bool:
    original = path.read_text(encoding="utf-8")
    changed = change(original)
    if changed == original:
        return False
    atomic_file.write_text(path, changed, encoding="utf-8")
    return True


def _set_accounts_service_session(root: Path, account: str, session: str, changed: list[str]) -> None:
    users = root / "var/lib/AccountsService/users"
    # The distribution's modes: AccountsService's own directory is readable, its users list private.
    private_directories.private_directory(users.parent, 0o755, exist_ok=True)
    private_directories.private_directory(users, exist_ok=True)
    record = users / account
    if not record.exists():
        atomic_file.write_text(record, "", encoding="utf-8")
        os.chmod(record, stat.S_IRUSR | stat.S_IWUSR)
    if rewrite(record, lambda text: with_session(text, session)):
        changed.append(str(record.relative_to(root)))


def prepare_lightdm(root: Path, account: str, session: str) -> list[str]:
    changed = []
    configuration = root / "etc/lightdm"
    for path in [configuration / "lightdm.conf", *sorted((configuration / "lightdm.conf.d").glob("*.conf"))]:
        if path.is_file() and rewrite(path, without_autologin):
            changed.append(str(path.relative_to(root)))
    vendor = sorted((root / "usr/share/lightdm/lightdm.conf.d").glob("*.conf"))
    remaining = [str(path.relative_to(root)) for path in vendor
                 if any(LIGHTDM_AUTOLOGIN.match(line) for line in path.read_text(encoding="utf-8").splitlines())]
    if remaining:
        raise SystemExit(f"automatic login is also configured in {', '.join(remaining)}, which this run does not edit")
    _set_accounts_service_session(root, account, session, changed)
    return changed


def prepare_gdm(root: Path, account: str, session: str, configuration: str | None) -> list[str]:
    # GDM's file is recipe data: Debian packages it as /etc/gdm3/custom.conf,
    # Fedora as /etc/gdm/custom.conf.
    if configuration is None or not configuration.startswith("/") or ".." in Path(configuration).parts:
        raise SystemExit("GDM needs the recipe's absolute configuration file, passed with --configuration")
    configuration = root / configuration.lstrip("/")
    def disable(text):
        return "".join("#" + line if re.match(
            r"^\s*(AutomaticLoginEnable|AutomaticLogin|TimedLoginEnable|TimedLogin|TimedLoginDelay)\s*=", line)
            else line for line in text.splitlines(keepends=True))
    changed = []
    if rewrite(configuration, disable):
        changed.append(str(configuration.relative_to(root)))
    _set_accounts_service_session(root, account, session, changed)
    return changed


def _sddm_autologin_lines(text: str):
    autologin = False
    for line in text.splitlines(keepends=True):
        setting = line.split("#", 1)[0].strip()
        if setting.startswith("[") and setting.endswith("]"):
            autologin = setting == "[Autologin]"
            yield line, False, None, None
        elif autologin and "=" in setting:
            key, value = setting.split("=", 1)
            yield line, True, key.strip(), value.strip()
        else:
            yield line, False, None, None


def without_sddm_autologin(text: str) -> str:
    return "".join("#" + line if in_group and key in ("User", "Session", "Relogin") else line
                   for line, in_group, key, _ in _sddm_autologin_lines(text))


def sddm_autologin_values(text: str) -> dict[str, str]:
    return {key: value for _, in_group, key, value in _sddm_autologin_lines(text) if in_group}


def prepare_sddm(root: Path, account: str, session: str) -> list[str]:
    # SDDM 0.21 loads vendor drop-ins, local drop-ins, then /etc/sddm.conf.
    # Its Last group preselects the user and session; it is not autologin.
    # https://github.com/sddm/sddm/blob/v0.21.0/src/common/Configuration.h
    # https://github.com/sddm/sddm/blob/v0.21.0/src/common/ConfigReader.cpp
    vendor = sorted((root / "usr/lib/sddm/sddm.conf.d").glob("*"))
    vendor_values, user_source = {}, None
    for path in vendor:
        if path.is_file():
            values = sddm_autologin_values(path.read_text(encoding="utf-8"))
            vendor_values.update(values)
            if "User" in values:
                user_source = path.relative_to(root)
    # An empty User disables autologin. Merely declaring Session or Relogin
    # does not enable it; the packaged example explicitly declares defaults.
    if vendor_values.get("User"):
        raise SystemExit(f"automatic login is also configured in {user_source}, which this run does not edit")
    home = Path(pwd.getpwnam("sddm").pw_dir)
    if not home.is_absolute() or ".." in home.parts:
        raise SystemExit("the SDDM account has no absolute, safe home for its remembered login")
    record = root / home.relative_to("/") / "state.conf"
    if not record.is_file():
        raise SystemExit(f"SDDM's remembered login is absent at {record}; boot its stock desktop first")
    entry = root / "usr/share/wayland-sessions" / f"{session}.desktop"
    if not entry.is_file():
        raise SystemExit(f"the selected Wayland session is absent at {entry}")
    changed = []
    for path in [*sorted((root / "etc/sddm.conf.d").glob("*")), root / "etc/sddm.conf"]:
        if path.is_file() and rewrite(path, without_sddm_autologin):
            changed.append(str(path.relative_to(root)))
    # SessionModel compares Last.Session with Session.fileName(), whose value
    # is the full path, unlike the basename accepted for Autologin.Session.
    # https://github.com/sddm/sddm/blob/v0.21.0/src/greeter/SessionModel.cpp
    selected = "/" + str(entry.relative_to(root))
    if rewrite(record, lambda text: with_group_values(text, "Last", {"User": account, "Session": selected})):
        changed.append(str(record.relative_to(root)))
    print(f"SDDM remembered login at {record}: User={account}, Session={selected}; vendor Autologin.User is empty.")
    return changed


DISPLAY_MANAGERS = {"lightdm": prepare_lightdm, "gdm": prepare_gdm, "sddm": prepare_sddm}
# The display managers whose configuration file the recipe names; the others
# discover theirs from fixed vendor and local locations.
CONFIGURED_DISPLAY_MANAGERS = frozenset({"gdm"})


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    prepare = commands.add_parser("prepare-greeter", help="log in at the login screen from the next boot on")
    prepare.add_argument("--display-manager", choices=sorted(DISPLAY_MANAGERS), required=True)
    prepare.add_argument("--account", required=True)
    prepare.add_argument("--session", default=SESSION_NAME)
    prepare.add_argument("--root", type=Path, default=Path("/"))
    prepare.add_argument("--configuration", help="the display manager's configuration file, as the recipe names it")
    arguments = parser.parse_args(argv)
    options = {}
    if arguments.display_manager in CONFIGURED_DISPLAY_MANAGERS:
        options["configuration"] = arguments.configuration
    elif arguments.configuration is not None:
        parser.error(f"{arguments.display_manager} finds its own configuration; --configuration is not used")
    changed = DISPLAY_MANAGERS[arguments.display_manager](arguments.root, arguments.account, arguments.session,
                                                          **options)
    for path in changed:
        print(f"Changed /{path}")
    print(f"From the next boot, {arguments.account} logs in at the login screen, into the {arguments.session} session.")
    return 0


def launched_process(observed: str, windows: set[int]) -> dict | None:
    """Use the exact newly mapped native window's process, never a pgrep race."""
    value = observation(observed) or {}
    matches = [window for window in value.get("windows", []) if window.get("id") in windows
               and window.get("mapped") and window.get("application_id") == TERMINAL_APPLICATION_ID]
    if len(matches) != 1:
        return None
    process = matches[0].get("client_process") or {}
    if type(process.get("pid")) is int and process["pid"] > 0 and type(process.get("start_ticks")) is int and process["start_ticks"] > 0:
        return process
    return None


def stream_problem(state: dict) -> str | None:
    """A negotiated node alone is insufficient: require actual delivered buffers."""
    if state.get("phase") == "failed":
        return "portal consumer failed: " + str(state.get("error", "no detail"))
    if state.get("phase") != "streaming":
        return "portal consumer has not entered streaming"
    caps = state.get("negotiated") or {}
    if (state.get("response") != 0 or state.get("source_type") != 1
            or type(state.get("frames")) is not int or state["frames"] < 3
            or caps.get("format") != "RGBA"
            or any(type(caps.get(key)) is not int or caps[key] <= 0 for key in ("width", "height"))):
        return "no three delivered frames with valid RGBA size"
    return None


def picker_points(width: int, height: int) -> tuple[tuple[int, int], tuple[int, int]]:
    # The same established public-picker geometry the VM portal driver uses.
    # This manual tool has one QEMU output at scale 100%; refuse tiny displays.
    if width < 640 or height < 480:
        raise ValueError("screen-sharing picker needs a display of at least 640 by 480")
    panel_width, panel_height = min(width - 24, 620), min(height - 24, 600)
    x, y = (width - panel_width) // 2, (height - panel_height) // 2
    padding = min(14, max(panel_width // 10, 2))
    return ((x + panel_width // 2, y + 106 + 31),
            (x + panel_width - padding - (panel_width - 2 * padding - 7) // 4,
             y + panel_height - padding - 15))


if __name__ == "__main__":
    sys.exit(main())
