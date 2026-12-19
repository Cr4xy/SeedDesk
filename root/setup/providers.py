"""Fixed crash-provider replacement and restoration provenance."""
import json
import os
from pathlib import Path
import shlex
import stat
import subprocess
import sys
import types

# APT starts this protected kit entry with -I; select only its own kit imports.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import package_transactions
import dependency_provenance
import publication

RECORD = Path("/var/lib/seeddesk/host-provider-replacements-v1.json")

def installed_packages(names, *, backend):
    if backend != "dpkg":
        raise ValueError("this replacement requires apt")
    result = subprocess.run(["/usr/bin/dpkg-query", "-W", "-f=${Package} ${Status}\\n", *names],
                            capture_output=True, text=True, check=False,
                            env={"PATH":"/usr/bin:/bin", "LC_ALL":"C"}, timeout=60)
    if result.returncode not in (0,1):
        raise ValueError("APT could not read the installed providers")
    return {line.split()[0] for line in result.stdout.splitlines()
            if len(line.split()) == 4 and line.endswith("install ok installed")}

requirements = types.SimpleNamespace(RequirementsError=package_transactions.RequirementsError,
    PACKAGE_NAME=package_transactions.PACKAGE_NAME, package_transaction=package_transactions.package_transaction,
    installed_packages=installed_packages)

def removal_targets(text):
    targets = []
    for line in text.splitlines():
        if line.startswith(("Remv ", "Purg ")):
            fields = line.split()
            if len(fields) < 2 or requirements.PACKAGE_NAME.fullmatch(fields[1]) is None:
                raise requirements.RequirementsError("APT could not describe a package removal; nothing was replaced")
            targets.append(fields[1])
    return targets

def validate_removals(text, allowed):
    targets = removal_targets(text)
    if set(targets) != set(allowed) or len(targets) != len(set(targets)):
        raise requirements.RequirementsError(
            "APT would remove packages outside the agreed replacement, or did not describe that replacement. "
            f"Only {', '.join(allowed)} may be removed; proposed removals: {', '.join(targets) or 'none'}. Nothing was replaced.")

def guard_removals(text, allowed):
    lines = text.splitlines()
    if not lines or lines[0] != "VERSION 2":
        raise requirements.RequirementsError("APT did not provide its package actions; no package removal is allowed")
    try:
        start = lines.index("", 1) + 1
    except ValueError as error:
        raise requirements.RequirementsError("APT's package actions are incomplete; no package removal is allowed") from error
    for line in lines[start:]:
        fields = line.split()
        if (len(fields) != 5 or requirements.PACKAGE_NAME.fullmatch(fields[0]) is None
                or fields[2] not in ("<", ">", "=")
                or not (fields[4] in ("**REMOVE**", "**CONFIGURE**") or fields[4].startswith("/"))):
            raise requirements.RequirementsError("APT's package actions are unreadable; no package removal is allowed")
        if fields[4] == "**REMOVE**" and fields[0] not in allowed:
            raise requirements.RequirementsError(f"APT would also remove {fields[0]}; the agreed replacement is the only allowed removal")

def guard_options(old):
    hook = shlex.join(["/usr/bin/python3", "-I", "-B", str(Path(__file__).resolve()), "--apt-removal-guard", old])
    return ["-o", "DPkg::Pre-Install-Pkgs::=" + hook,
            "-o", "DPkg::Tools::Options::/usr/bin/python3::Version=2",
            "-o", "DPkg::Tools::Options::/usr/bin/python3::InfoFD=0"]

def read_record(path):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except FileNotFoundError:
        return {"version": 1, "entries": []}
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o077:
            raise ValueError("the provider replacement record must be a private root-owned regular file")
        data = source.read(65537)
    if len(data) > 65536:
        raise ValueError("the provider replacement record is too large")
    import device_groups as host_device_groups
    record = json.loads(data, object_pairs_hook=host_device_groups.unique_object)
    if not isinstance(record, dict) or set(record) != {"version", "entries"} or type(record["version"]) is not int or record["version"] != 1 or not isinstance(record["entries"], list):
        raise ValueError("the provider replacement record is damaged or unsupported")
    seen = set()
    for entry in record["entries"]:
        if (not isinstance(entry, dict) or set(entry) != {"provider", "replaced", "automatic", "state"}
                or entry["provider"] != "systemd-coredump" or entry["replaced"] != "apport-core-dump-handler"
                or type(entry["automatic"]) is not bool or entry["state"] not in ("pending", "complete")
                or entry["replaced"] in seen):
            raise ValueError("the provider replacement record is damaged or unsupported")
        seen.add(entry["replaced"])
    return record

def save_if_possible(path, record):
    try:
        import device_groups as host_device_groups
        for parent in reversed(path.parent.parents):
            info = parent.lstat()
            if not stat.S_ISDIR(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022:
                raise ValueError(f"{parent} is not an immutable root-owned directory")
        host_device_groups.prepare_private_root(path.parent)
        # Never replace unsafe or unknown provenance with a fresh story.
        read_record(path)
        publication.write(path, (json.dumps(record, sort_keys=True) + "\n").encode(), 0o600)
        directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        return True
    except (OSError, ValueError) as error:
        print(f"SeedDesk warning: crash-handler restoration could not be recorded: {error}. Uninstall will not guess from missing or uncertain evidence; keep this record for review.", file=sys.stderr)
        return False

def replace(profile, targets, path=RECORD):
    if not targets:
        return
    environment = {"PATH": "/usr/bin:/bin", "LC_ALL": "C", "DEBIAN_FRONTEND": "noninteractive"}
    automatic = subprocess.run(["apt-mark", "showauto"], check=True, capture_output=True, text=True, env=environment).stdout.splitlines()
    try:
        record = read_record(path)
    except (OSError, ValueError) as error:
        print(f"SeedDesk warning: the replacement record cannot be used: {error}. Existing evidence will be kept; uninstall cannot restore an unrecorded replacement.", file=sys.stderr)
        record = None
    excluded = {name for pair in targets for name in pair}
    with dependency_provenance.transaction(package_transactions.BACKENDS[profile.backend],
                                          operation_locked=True, exclude=excluded), \
         requirements.package_transaction() as transaction:
        transaction.run(["apt-get", "-o", "DPkg::Lock::Timeout=600", "update"], check=True, env=environment)
        for provider, old in targets:
            command = ["apt-get", "-o", "DPkg::Lock::Timeout=600", "--yes", "--no-auto-remove", "install", "--mark-auto", "--", provider, old + "-"]
            simulated = transaction.run([*command[:3], "--simulate", *command[3:]], check=True, capture_output=True, text=True, env=environment)
            validate_removals(simulated.stdout, [old])
            entry = {"provider": provider, "replaced": old, "automatic": old in automatic, "state": "pending"}
            recorded = False
            if record is not None:
                record["entries"] = [e for e in record["entries"] if e["replaced"] != old] + [entry]
                recorded = save_if_possible(path, record)
            transaction.run([*command[:3], *guard_options(old), *command[3:]], check=True, env=environment)
            installed = requirements.installed_packages([provider, old], backend=profile.backend)
            if provider not in installed or old in installed:
                raise requirements.RequirementsError("The crash-handler replacement did not finish; inspect APT's output and the replacement record before retrying")
            if recorded:
                entry["state"] = "complete"
                save_if_possible(path, record)

def apply(targets, *, backend):
    if not targets:
        return
    if backend != "dpkg":
        raise ValueError("this replacement requires apt")
    if any(tuple(target) != ("systemd-coredump", "apport-core-dump-handler") for target in targets):
        raise ValueError("the agreed crash-provider replacement is unsupported")
    # Recheck while holding the same operation lock as cleanup/uninstall.
    present = installed_packages(["systemd-coredump", "apport-core-dump-handler"], backend=backend)
    if "apport-core-dump-handler" in present and targets:
        replace(types.SimpleNamespace(backend="dpkg"), targets)

if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] != "--apt-removal-guard" or sys.argv[2] != "apport-core-dump-handler":
        raise SystemExit("The crash-handler removal guard needs its fixed package.")
    data = sys.stdin.buffer.read(1024 * 1024 + 1)
    if len(data) > 1024 * 1024:
        raise SystemExit("APT's package actions exceed the inspection limit.")
    guard_removals(data.decode(), [sys.argv[2]])
