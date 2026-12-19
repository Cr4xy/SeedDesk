#!/usr/bin/env python3
"""Read-only root work preflight shared by the terminal and Restart control."""
from __future__ import annotations

# Fast UI reads avoid importing and hashing the package assemblers on a hit.
# A cache is account-owned observation only; every installer still verifies facts.
_probe = None
if __name__ == "__main__":
    import sys
    from pathlib import Path
    import json
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import root_work_cache
    _probe = root_work_cache.from_arguments(sys.argv[1:], Path(__file__).resolve().parents[1])
    if _probe is not None:
        _answer = _probe.load()
        if _answer is not None:
            print(json.dumps(_answer))
            raise SystemExit(3 if _answer["due"] else 0)

import argparse
from dataclasses import asdict, dataclass
import json
import os
from pathlib import Path
import pwd
import stat
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import host_dependency_packages as packages
import seeddesk_locations

SPAWNER = "/usr/lib/seeddesk/spawner/seeddesk-spawner"
# sudo make run-fast and sudo make run both install every claim, development
# included, so either tier's repair names the shorter command.
REPAIR = "sudo make run-fast"
# What root setup's pending record says when only a known security advisory
# stopped it (KNOWN_ADVISORY_ERROR in root/setup/channel.py). The same command
# would stop at it again, so the repair names the person's override instead.
KNOWN_ADVISORY_PENDING = "a dependency has a known security advisory"
ADVISORY_REPAIR = REPAIR + " ACCEPT_KNOWN_ADVISORIES=1"
# The same for a refusal only crates an unreadable audit set might vouch for
# caused (UNREADABLE_AUDIT_ERROR in root/setup/channel.py).
UNREADABLE_AUDIT_PENDING = "only an audit set that could not be read might vouch for a dependency"
UNREADABLE_AUDIT_REPAIR = REPAIR + " ACCEPT_UNREADABLE_AUDITS=1"
MODE_REPAIR = ("Have an administrator inspect and repair /var/lib/seeddesk/broker-launch-mode-v1 manually. "
               "The record must be a root-owned, singly-linked regular file with mode 0644 and protected root-owned parents, "
               "containing exactly 'account-v1' followed by one newline, or be missing on a new installation. "
               "The administrator determines the host's state; setup never guesses.")
MISSING_RECORD_GUIDANCE = 'On a new installation, run sudo make run-fast to finish fixed host setup and account launch.'


@dataclass(frozen=True)
class Status:
    package_due: bool
    reason: str
    pending: bool = False
    selected: bool = False
    policy_due: bool = False

    @property
    def due(self):
        return self.package_due or self.policy_due


def protected_record(path: Path, *, owner=0, limit=32) -> bytes | None:
    """No-follow traversal and descriptor checks; never consume account paths."""
    flags = os.O_PATH | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    directory = os.open("/", flags)
    try:
        for name in path.parent.parts[1:]:
            child = os.open(name, flags, dir_fd=directory)
            os.close(directory)
            directory = child
            metadata = os.fstat(directory)
            if metadata.st_uid != owner or metadata.st_mode & 0o022:
                raise ValueError("unprotected host record ancestry")
        descriptor = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK, dir_fd=directory)
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != owner or metadata.st_nlink != 1 or stat.S_IMODE(metadata.st_mode) != 0o644 or metadata.st_size > limit:
                raise ValueError("unsafe host record")
            return os.read(descriptor, limit + 1)
        finally:
            os.close(descriptor)
    except FileNotFoundError:
        return None
    finally:
        os.close(directory)


def installed_query(argument: str):
    metadata = os.stat(SPAWNER, follow_symlinks=False)
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
        raise ValueError("SeedDesk's installed spawner is unsafe; run " + REPAIR)
    return subprocess.run([SPAWNER, argument], env={"PATH": "/usr/bin:/bin"}, cwd="/",
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, timeout=5, check=False)


def account_selected() -> bool:
    # This is the runtime's exact root-owned authority reader, compiled into
    # the package helper. The terminal never has a second launch-mode parser.
    result = installed_query("--broker-launch-mode")
    if result.returncode or result.stdout not in (b"account-v1\n", b"missing\n"):
        detail = result.stderr.decode("utf-8", errors="replace").strip()
        raise ValueError("The installed component could not verify SeedDesk's host launch record. "
                         + detail + ("" if MODE_REPAIR in detail else (" " if detail else "") + MODE_REPAIR))
    return result.stdout == b"account-v1\n"


def checkout_recorded(uid=None) -> bool:
    """The fixed logins hand the account its checkout from this root record."""
    path = Path("/var/lib/seeddesk/accounts") / str(os.getuid() if uid is None else uid)
    try:
        return protected_record(path, limit=4096) is not None
    except PermissionError:
        # A private record directory from an earlier installation hides its
        # record from the account; that installation wrote both together.
        return True


def maintenance_ready():
    """Presence and trust only: ordinary controller revisions never make sudo due."""
    path = Path(seeddesk_locations.resolve('MAINTENANCE_CONTROLLER_PATH'))
    try:
        for parent in path.parents:
            item = parent.lstat()
            if not stat.S_ISDIR(item.st_mode) or item.st_uid != 0 or item.st_mode & 0o022:
                return False
        item = path.lstat()
        return stat.S_ISREG(item.st_mode) and item.st_uid == 0 and item.st_nlink == 1 and stat.S_IMODE(item.st_mode) == 0o555
    except OSError:
        return False


def classify(package_status: int) -> Status:
    if package_status in (3, 4):
        return Status(True, "SeedDesk's root-owned host package is missing or changed. Run " + REPAIR + ".")
    if package_status:
        raise ValueError("Could not verify the installed root package; no build or launch was started.")
    return Status(False, "", selected=True)


def root_state_issue() -> str | None:
    path = Path(seeddesk_locations.resolve("CURRENT_ROOT_STATE_ID_PATH"))
    try:
        raw = protected_record(path, limit=128)
    except (OSError, ValueError):
        return "SeedDesk's root state record is damaged or unreadable. Run " + REPAIR + "."
    if raw is None:
        return None
    if raw == b"pending\n":
        return "SeedDesk's root state change did not finish. Run " + REPAIR + "."
    if len(raw) == 65 and raw.endswith(b"\n") and all(byte in b"0123456789abcdef" for byte in raw[:64]):
        return None
    return "SeedDesk's root state record is damaged. Run " + REPAIR + "."


def status(root: Path, tier: str, *, policy_only: bool = False) -> Status:
    unfinished = protected_record(Path("/var/lib/seeddesk/root-setup-pending-v1"), limit=4096)
    detail = unfinished.decode("utf-8", errors="replace").strip() if unfinished is not None else ""
    advisory = KNOWN_ADVISORY_PENDING in detail or UNREADABLE_AUDIT_PENDING in detail
    if KNOWN_ADVISORY_PENDING in detail:
        repair = ("The last root setup did not finish. " + detail.rstrip(".") + ". Update to the newest SeedDesk "
                  "commit, or finish it at your own risk with " + ADVISORY_REPAIR + ". Logins continue.")
    elif UNREADABLE_AUDIT_PENDING in detail:
        repair = ("The last root setup did not finish. " + detail.rstrip(".") + ". Try again later or update to the "
                  "newest SeedDesk commit, or finish it at your own risk with " + UNREADABLE_AUDIT_REPAIR
                  + ". Logins continue.")
    else:
        repair = "The last root setup did not finish. " + detail + " Run " + REPAIR + " to finish it. Logins continue."
    if not policy_only:
        result = packages.main(["--root", str(root), "check", "--tier", tier, "--quiet", "--installed-only"])
        if result:
            answer = classify(result)
            if unfinished is not None:
                from dataclasses import replace
                answer = replace(answer, reason=repair if advisory else repair + " " + answer.reason)
            return answer
    try:
        selected = account_selected()
    except FileNotFoundError:
        if advisory:
            return Status(True, repair)
        return Status(True, "SeedDesk's fixed root component is missing. Run " + REPAIR + ". Logins continue with the installed version.")
    root_state = root_state_issue()
    if root_state is not None:
        reason = (repair if advisory else repair + " " + root_state) if unfinished is not None else root_state
        return Status(True, reason, selected=selected)
    if unfinished is not None:
        return Status(False, repair, selected=selected, policy_due=True)
    if selected and not maintenance_ready():
        return Status(False, "SeedDesk's root maintenance controller needs installation. Run " + REPAIR + ".", selected=True, policy_due=True)
    if selected and not checkout_recorded():
        return Status(False, "SeedDesk has not recorded this account's checkout for its login. Run " + REPAIR + ".", selected=True, policy_due=True)
    policy = installed_query("--unlock-policy-status")
    if policy.returncode:
        detail = (policy.stdout + policy.stderr).decode(errors="replace").strip()[:2048]
        return Status(False, detail or "SeedDesk's private unlock policy needs refreshing. Run " + REPAIR + ". Logins continue.", selected=selected, policy_due=True)
    if selected and hardware_fixes_due():
        return Status(False, "Your hardware fixes changed since root setup last applied them. Run " + REPAIR + " in a terminal, confirm them, then restart.",
                      selected=True, policy_due=True)
    if selected:
        result = classify(0)
        installed, running = spawner_versions()
        if running and installed != running:
            return Status(False, result.reason + " The updated program launch service takes over the next time you log out of SeedDesk; until then the running one keeps working.",
                          pending=True, selected=True)
        return result
    return Status(False, MISSING_RECORD_GUIDANCE, selected=False, policy_due=True)


HARDWARE_FIXES_RECORD = Path("/var/lib/seeddesk/hardware-fixes-v1.json")
HARDWARE_FIXES = ".config/seeddesk/hardware-fixes"


def account_hardware_fixes():
    """This account's hardware fix files, as setup hands them to root: at most
    8 validly named files, each read to one byte past root's 4 KiB limit, so
    their escaped text fits the setup channel's 64 KiB line."""
    directory = Path(pwd.getpwuid(os.geteuid()).pw_dir) / HARDWARE_FIXES
    try:
        entries = sorted(directory.iterdir(), key=lambda entry: entry.name)
    except FileNotFoundError:
        return []
    fixes = []
    for entry in entries:
        if not entry.name.endswith(".json"):
            continue
        name = entry.name[:-5]
        if not (0 < len(name) <= 48 and all(c in "abcdefghijklmnopqrstuvwxyz0123456789-" for c in name)):
            continue
        if not stat.S_ISREG(entry.stat().st_mode):
            continue
        with entry.open("rb") as source:
            fixes.append((name, source.read(4097)))
        if len(fixes) == 8:
            break
    return fixes


def hardware_fixes_due() -> bool:
    import hashlib
    wanted = {name: hashlib.sha256(data).hexdigest() for name, data in account_hardware_fixes()}
    try:
        record = protected_record(HARDWARE_FIXES_RECORD, limit=256 * 1024)
        recorded = json.loads(record).get("sources", {}) if record is not None else {}
    except (OSError, ValueError, AttributeError):
        # Setup reports a damaged record itself and changes nothing then.
        return False
    return wanted != recorded


def spawner_versions(records=protected_record, process_stat=None):
    installed = records(Path(seeddesk_locations.resolve("SPAWNER_MARKER_PATH")), limit=1024)
    def version(value):
        if len(value) != 64 or any(byte not in b"0123456789abcdef" for byte in value):
            raise ValueError("SeedDesk's spawner version record is damaged")
        return value.decode("ascii")
    if installed is None:
        return None, None
    fields = installed.splitlines()
    if len(fields) != 2 or fields[0] != b"1":
        raise ValueError("SeedDesk's installed spawner version is damaged")
    installed_version = version(fields[1])
    try:
        running = records(Path(seeddesk_locations.resolve("SPAWNER_RUNNING_PATH")), limit=1024)
    except (OSError, ValueError):
        return installed_version, "unverified"
    if running is None:
        return installed_version, None
    fields = running.splitlines()
    if len(fields) != 5 or fields[0] != b"1":
        return installed_version, "unverified"
    try:
        running_version = version(fields[1])
        pid, expected_ticks = int(fields[2]), int(fields[3])
        if pid < 2 or expected_ticks < 1:
            return installed_version, "unverified"
    except ValueError:
        return installed_version, "unverified"
    try:
        body = process_stat(pid) if process_stat else Path(f"/proc/{pid}/stat").read_text()
        ticks = int(body.rsplit(") ", 1)[1].split()[19])
        return installed_version, running_version if ticks == expected_ticks else None
    except (OSError, ValueError, IndexError):
        return installed_version, None


def error_reason(error: Exception) -> str:
    if isinstance(error, subprocess.TimeoutExpired):
        detail = "The check took too long."
    elif isinstance(error, OSError):
        detail = "The check could not read or run an installed SeedDesk component."
    else:
        detail = str(error)
    detail = detail.rstrip().rstrip(".") + "."
    repair = "" if REPAIR in detail or "Have an administrator inspect" in detail else " Run " + REPAIR + " in the canonical checkout to inspect and repair it."
    return "Could not check SeedDesk's host setup. " + detail + repair


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--tier", choices=("install", "development"), default="install")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--fresh", action="store_true", help="Read installed facts without cached UI observations.")
    parser.add_argument("--policy-only", action="store_true", help="Check host integrity and policy without comparing native packages against this checkout.")
    arguments = parser.parse_args()
    try:
        result = status(arguments.root, arguments.tier, policy_only=True) if arguments.policy_only else status(arguments.root, arguments.tier)
        if arguments.json:
            document = {**asdict(result), "due": result.due}
            if _probe is not None:
                _probe.save(document)
            print(json.dumps(document))
        elif result.reason:
            print(result.reason)
        return 3 if result.due else 0
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        reason = error_reason(error)
        if arguments.json:
            print(json.dumps({"due": True, "package_due": False, "reason": reason, "pending": False, "error": True}))
        else:
            print(reason, file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
