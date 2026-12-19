"""Owned fixtures and native evidence for manual rolling-mirror diagnostics.

The relay forwards real upstream bytes. It fabricates no repository or version,
and leaves pacman's signature policy intact. All mutations are guest-local.
"""

import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pwd
import re
import resource
import select
import shlex
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

WORK = Path("/var/tmp/seeddesk-update-scenarios")
CONFIG = Path("/etc/pacman.conf")
MIRRORS = Path("/etc/pacman.d/mirrorlist")
UNIT = Path("/etc/systemd/system/seeddesk-diagnostic-update-mirror.service")
PORT = 18082
ACCOUNT = "seedtest"
MARKER = "Update diagnostic marker"


def native(arguments, *, accepted=(0,), timeout=600):
    result = subprocess.run(arguments, capture_output=True, text=True, timeout=timeout,
                            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, check=False)
    record = {"arguments": arguments, "status": result.returncode,
              "stdout": result.stdout, "stderr": result.stderr}
    if result.returncode not in accepted:
        raise RuntimeError("Native command failed: " + json.dumps(record))
    return record


def write_json(path, value):
    import atomic_file
    atomic_file.write_text(path, json.dumps(value, indent=2) + "\n")


def metadata(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise RuntimeError("Expected a regular diagnostic input: " + str(path))
    return {"mode": stat.S_IMODE(info.st_mode), "uid": info.st_uid, "gid": info.st_gid,
            "size": info.st_size, "mtime_ns": info.st_mtime_ns,
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}


def tree(path):
    if not path.exists():
        return {}
    result = {}
    for entry in sorted(path.rglob("*")):
        info = entry.lstat()
        if stat.S_ISDIR(info.st_mode):
            continue
        if not stat.S_ISREG(info.st_mode):
            raise RuntimeError("Unexpected sync database entry: " + str(entry))
        result[str(entry.relative_to(path))] = metadata(entry)
    return result


def identity():
    return pwd.getpwnam(ACCOUNT)


def cache():
    return Path(identity().pw_dir) / ".cache/seeddesk/package-updates/pacman"


def marker_path():
    return Path(identity().pw_dir) / ".local/state/seeddesk/warnings/calculator.json"


def save_file(path, name):
    import atomic_file
    if not path.exists():
        return {"path": str(path), "absent": True}
    info = metadata(path)
    atomic_file.write_bytes(WORK / name, path.read_bytes())
    return {"path": str(path), "saved": name, **info}


def restore_file(record):
    import atomic_file
    path = Path(record["path"])
    if record.get("absent"):
        path.unlink(missing_ok=True)
        return
    atomic_file.write_bytes(path, (WORK / record["saved"]).read_bytes())
    os.chmod(path, record["mode"])
    os.chown(path, record["uid"], record["gid"])
    os.utime(path, ns=(record["mtime_ns"], record["mtime_ns"]))
    if metadata(path) != {key: record[key] for key in metadata(path)}:
        raise RuntimeError("Diagnostic input restoration differed: " + str(path))


def read_state():
    return json.loads((WORK / "state.json").read_text())


def update_state(**changes):
    state = read_state()
    state.update(changes)
    write_json(WORK / "state.json", state)
    return state


def updates(database=None):
    command = ["/usr/bin/pacman", "--color", "never", "-Qu"]
    if database is not None:
        command += ["--dbpath", str(database)]
    record = native(command, accepted=(0, 1))
    return parse_updates(record)


def parse_updates(record):
    parsed = {}
    if record["status"] not in (0, 1) or record["stderr"].strip() or (record["status"] == 1 and record["stdout"].strip()):
        raise RuntimeError("Native update query was not complete: " + json.dumps(record))
    for line in record["stdout"].splitlines():
        fields = line.split()
        if (len(fields) not in (4, 5) or fields[2] != "->"
                or (len(fields) == 5 and fields[4] != "[ignored]")):
            raise RuntimeError("Unrecognised native update row: " + line)
        if fields[0] in parsed:
            raise RuntimeError("Duplicate native update row: " + line)
        parsed[fields[0]] = {"installed": fields[1], "available": fields[3],
                             "held": len(fields) == 5}
    return {"raw": record, "updates": parsed}


def archives(names):
    """Keep exact installed native archives before any optional removal."""
    result = {}
    for name in names:
        installed = native(["/usr/bin/pacman", "-Q", name])["stdout"].strip()
        for archive in sorted(Path("/var/cache/pacman/pkg").glob(name + "-*.pkg.tar.*")):
            if archive.name.endswith(".sig") or archive.stat().st_size > 64 * 1024 * 1024:
                continue
            record = native(["/usr/bin/pacman", "-Qp", str(archive)], accepted=(0, 1))
            if record["status"] == 0 and record["stdout"].strip() == installed:
                import atomic_file
                saved = WORK / archive.name
                atomic_file.write_bytes(saved, archive.read_bytes())
                signature = archive.with_name(archive.name + ".sig")
                if signature.is_file():
                    atomic_file.write_bytes(saved.with_name(saved.name + ".sig"), signature.read_bytes())
                result[name] = {"path": str(saved), "installed": installed,
                                "metadata": metadata(saved)}
                break
        if name not in result:
            raise RuntimeError("No cached exact installed archive for " + installed)
    return result


def prepare(root, mirror):
    import atomic_file
    if not re.fullmatch(r"https://[a-z0-9.-]+(?::[0-9]+)?", mirror):
        raise ValueError("The recipe must declare an HTTPS mirror origin")
    if WORK.exists() or UNIT.exists():
        raise RuntimeError("The update diagnostic already has fixture state")
    WORK.mkdir(mode=0o700)
    state = {"mirror": mirror, "root": str(root), "routes": [], "removed": [],
             "created_marker_parents": [], "archives": {}, "unit": None,
             "inputs": [save_file(CONFIG, "pacman.conf.original"),
                        save_file(MIRRORS, "mirrorlist.original"),
                        save_file(marker_path(), "marker.original")]}
    write_json(WORK / "state.json", state)
    update_state(archives=archives(("pacman-contrib", "fakeroot")))
    write_json(WORK / "installed-tools.json", {
        "metadata": native(["/usr/bin/pacman", "-Qi", "pacman-contrib", "fakeroot"]),
        "scripts": {name: Path("/usr/bin", name).read_text() for name in ("checkupdates", "fakeroot")}})
    atomic_file.write_bytes(WORK / "update_guest.py", Path(__file__).read_bytes())
    atomic_file.write_text(WORK / "mode", "normal")
    write_json(WORK / "requests.json", [])
    unit_argv = ("/usr/bin/python3", "-B", str(WORK / "update_guest.py"), "--root", str(root), "relay")
    unit = ("[Unit]\nDescription=SeedDesk manual live-mirror diagnostic\n"
            "[Service]\nType=notify\nNotifyAccess=main\nExecStart="
            + " ".join(json.dumps(arg).replace("%", "%%") for arg in unit_argv)
            + "\nKillMode=control-group\n")
    atomic_file.write_text(UNIT, unit)
    update_state(unit=metadata(UNIT))
    native(["systemctl", "daemon-reload"])
    native(["systemctl", "start", UNIT.name])
    atomic_file.write_text(MIRRORS, f"Server = http://127.0.0.1:{PORT}/$repo/os/$arch\n")
    write_json(WORK / "live-configuration.json", {
        "pacman.conf": CONFIG.read_text(), "mirrorlist": MIRRORS.read_text(),
        "repositories": native(["/usr/bin/pacman-conf", "--repo-list"])})
    # This explicit fixture download supplies real host indexes for the fallback
    # cases. Product scans must leave them unchanged until the final full -Syu.
    downloaded = native(["/usr/bin/pacman", "--color", "never", "-Sy", "--noconfirm"])
    write_json(WORK / "host-index-preparation.json", downloaded)
    requests = json.loads((WORK / "requests.json").read_text())
    if not any(entry["event"] == "finished" and entry.get("status") == 200 and entry["bytes"]
               and entry["complete"] for entry in requests):
        raise RuntimeError("Native host index preparation did not use the declared live mirror")
    update_state(host_sync=tree(Path("/var/lib/pacman/sync")), helpers=helpers())
    mutate_cache(clear=True)


@contextmanager
def cache_lease():
    from lock_context import held_flock, LockMode, LockPurpose
    path = cache()
    owner = identity()
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != owner.pw_uid or info.st_mode & 0o022:
        raise RuntimeError("The installed private update cache is unsafe")
    descriptor = os.open(path / ".seeddesk.lock", os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        lock = os.fstat(descriptor)
        if not stat.S_ISREG(lock.st_mode) or lock.st_uid != owner.pw_uid or lock.st_mode & 0o077:
            raise RuntimeError("The private cache lease file is unsafe")
        with held_flock(descriptor, LockMode.EXCLUSIVE, purpose=LockPurpose.PACKAGE_UPDATE_CACHE):
            yield path
    finally:
        os.close(descriptor)


def mutate_cache(*, clear=False, stale=False):
    import atomic_file
    with cache_lease() as path:
        if clear:
            sync = path / "sync"
            if sync.is_symlink():
                raise RuntimeError("Refusing a foreign private sync symlink")
            for entry in sync.iterdir():
                if not entry.is_file() or entry.is_symlink():
                    raise RuntimeError("Refusing an unexpected private sync entry")
                entry.unlink()
            schedule = {"next_refresh": 0, "failures": 0, "usable": False, "failure_notice": "Download"}
        else:
            schedule = json.loads((path / ".refresh.json").read_text())
            schedule["next_refresh"] = 0
        write_json(path / ".refresh.json", schedule)
        owner = identity()
        os.chown(path / ".refresh.json", owner.pw_uid, owner.pw_gid)
        os.chmod(path / ".refresh.json", 0o600)
        if stale:
            lock = path / "db.lck"
            if lock.exists():
                raise RuntimeError("The private cache already has a db.lck")
            atomic_file.write_bytes(lock, b"")
            os.chown(lock, owner.pw_uid, owner.pw_gid)
            os.chmod(lock, 0o600)
            write_json(WORK / "stale-lock.json", metadata(lock))
    # A real configuration change wakes the normal local-database watcher.
    # This fixture expiry is recorded separately from the real hourly case.
    os.utime(CONFIG, None)


def set_hold(name):
    import atomic_file
    from package_guest import option_config
    original = (WORK / "pacman.conf.original").read_text()
    if name and not re.fullmatch(r"[a-zA-Z0-9@._+-]+", name):
        raise ValueError("Invalid held package name")
    atomic_file.write_text(CONFIG, option_config(original, {"IgnorePkg": name}) if name else original)


def optional(name, remove):
    if name not in ("pacman-contrib", "fakeroot"):
        raise ValueError("Unknown optional update tool")
    state = read_state()
    if name == "fakeroot":
        # The native claim requires base-devel, which requires fakeroot. Exercise
        # the missing executable without bypassing native dependency checks.
        packages = native(["/usr/bin/pacman", "-Q", "fakeroot", "base-devel", "seeddesk-host-install"])
        if remove:
            record = withhold_program(Path("/usr/bin/fakeroot"))
        else:
            record = restore_program()
        after = native(packages["arguments"])
        if after != packages:
            raise RuntimeError("Withholding the helper changed installed packages")
        record = {**record, "packages_before": packages, "packages_after": after}
    elif remove:
        # Record intent first, so even an interrupted native removal has cleanup.
        update_state(removed=sorted(set(state["removed"]) | {name}))
        record = native(["/usr/bin/pacman", "--color", "never", "-R", "--noconfirm", name])
        if Path("/usr/bin", "checkupdates" if name == "pacman-contrib" else name).exists():
            raise RuntimeError("Native removal left the optional program")
    else:
        archive = state["archives"][name]
        if metadata(Path(archive["path"])) != archive["metadata"]:
            raise RuntimeError("The kept optional archive changed")
        record = native(["/usr/bin/pacman", "--color", "never", "-U", "--noconfirm", archive["path"]])
        update_state(removed=[entry for entry in state["removed"] if entry != name])
    write_json(WORK / (name + ("-removed" if remove else "-restored") + ".json"), record)


def withhold_program(path):
    if read_state().get("withheld_program") is not None:
        raise RuntimeError("An update helper is already withheld")
    record = save_file(path, "helper.executable.original")
    if record.get("absent"):
        raise RuntimeError("The update helper was already absent")
    # Record the original before unlinking; cleanup also handles an interrupted
    # removal that left the unchanged original in place.
    update_state(withheld_program=record)
    path.unlink()
    return {"action": "withhold executable", "original": record,
            "program_absent": not os.path.lexists(path)}


def restore_program():
    record = read_state().get("withheld_program")
    if record is None:
        return {"action": "restore executable", "withheld": False}
    path = Path(record["path"])
    expected = {key: record[key] for key in ("mode", "uid", "gid", "size", "mtime_ns", "sha256")}
    saved = (WORK / record["saved"]).read_bytes()
    if hashlib.sha256(saved).hexdigest() != record["sha256"]:
        raise RuntimeError("The saved update helper changed")
    if os.path.lexists(path):
        if metadata(path) != expected:
            raise RuntimeError("Refusing to replace a changed update helper")
    else:
        restore_file(record)
    update_state(withheld_program=None)
    return {"action": "restore executable", "restored": metadata(path)}


def network(offline):
    state = read_state()
    if offline:
        if state["routes"]:
            raise RuntimeError("The default routes were already removed")
        routes = []
        for family in ("-4", "-6"):
            for line in native(["ip", family, "route", "show", "default"])["stdout"].splitlines():
                routes.append([family, *shlex.split(line)])
        if not routes:
            raise RuntimeError("No working default route was found")
        update_state(routes=routes)
        for family, *route in routes:
            native(["ip", family, "route", "del", *route])
    else:
        for family, *route in state["routes"]:
            # replace is idempotent when a prior cleanup restored part of this list.
            native(["ip", family, "route", "replace", *route])
        update_state(routes=[])


def marker(value):
    import private_directories
    path = marker_path()
    if value == "absent":
        path.unlink(missing_ok=True)
        return
    parents = []
    current = path.parent
    while not current.exists():
        parents.append(str(current))
        current = current.parent
    state = read_state()
    update_state(created_marker_parents=sorted(set(state["created_marker_parents"]) | set(parents)))
    private_directories.private_directory(path.parent, exist_ok=True)
    owner = identity()
    for directory in parents:
        os.chown(directory, owner.pw_uid, owner.pw_gid)
        os.chmod(directory, 0o700)
    write_json(path, {"schema": 1, "warnings": [{"key": "manual-update-diagnostic",
               "title": MARKER + " " + value, "detail": "Independent warning source during a stalled real download"}]})
    os.chown(path, owner.pw_uid, owner.pw_gid)
    os.chmod(path, 0o600)


def helpers():
    found = []
    uid = identity().pw_uid
    for process in Path("/proc").iterdir():
        if not process.name.isdigit():
            continue
        try:
            if process.stat().st_uid != uid:
                continue
            name = (process / "comm").read_text().strip()
            if name not in ("checkupdates", "faked", "faked-sysv", "faked-tcp"):
                continue
            info = (process / "stat").read_text().rsplit(")", 1)[1].split()
            found.append({"pid": int(process.name), "birth": info[19], "name": name, "state": info[0]})
        except (FileNotFoundError, ProcessLookupError):
            continue
    return sorted(found, key=lambda entry: entry["pid"])


def status(*, full=False):
    path = cache()
    def read():
        schedule = path / ".refresh.json"
        return {"now": time.time(), "schedule": json.loads(schedule.read_text()) if schedule.exists() else None,
                "schedule_mtime_ns": schedule.stat().st_mtime_ns if schedule.exists() else None,
                "requests": json.loads((WORK / "requests.json").read_text()),
                "private_lock": (path / "db.lck").exists()}
    if not full:
        return read()

    def revision():
        # Publication exchanges sync directories and atomically replaces the
        # schedule. Read neither under the product's exclusive lease: doing so
        # makes its config-triggered scan publish a downloading fallback.
        result = []
        for item in (path / "sync", path / ".refresh.json"):
            try:
                info = item.lstat()
            except FileNotFoundError:
                result.append(None)
            else:
                result.append((info.st_dev, info.st_ino, info.st_mtime_ns, info.st_size))
        return result

    host_sync = Path("/var/lib/pacman/sync")
    for _ in range(8):
        before = revision()
        try:
            value = read()
            host_before, private_before = tree(host_sync), tree(path / "sync")
            host = updates()
            private = updates(path) if value["schedule"] and value["schedule"]["usable"] else None
            if (revision() != before or tree(host_sync) != host_before
                    or tree(path / "sync") != private_before or revision() != before):
                continue
            value.update(host_sync=host_before, private_sync=private_before, host=host, private=private,
                         helpers=helpers(), cache_metadata={"uid": path.stat().st_uid,
                         "mode": stat.S_IMODE(path.stat().st_mode)})
            return value
        except (FileNotFoundError, RuntimeError):
            if revision() != before:
                continue
            raise
    raise RuntimeError("Package indexes changed throughout the bounded snapshot; no complete evidence collected")


def installed_change(remove):
    state = read_state()
    if remove:
        pending = updates(cache())["updates"]
        candidates = native(["/usr/bin/pacman", "-Qttq"], accepted=(0, 1))["stdout"].splitlines()
        explicit = native(["/usr/bin/pacman", "-Qeq"])["stdout"].splitlines()
        for name in sorted(set(candidates) & set(pending)):
            if name.startswith("seeddesk-") or name in ("pacman-contrib", "fakeroot"):
                continue
            proposal = native(["/usr/bin/pacman", "-R", "--print", "--print-format", "%n", name], accepted=(0, 1))
            if proposal["status"] != 0 or proposal["stdout"].splitlines() != [name]:
                continue
            try:
                saved = archives((name,))
            except RuntimeError:
                continue
            update_state(archives={**state["archives"], **saved}, changed_package=name,
                         changed_reason="--asexplicit" if name in explicit else "--asdeps",
                         removed=sorted(set(state["removed"]) | {name}))
            native(["/usr/bin/pacman", "--color", "never", "-R", "--noconfirm", name])
            return {"package": name, "previous": pending[name]}
        raise RuntimeError("No pending removable leaf with an exact cached archive; installed-change evidence is unavailable")
    name = state["changed_package"]
    native(["/usr/bin/pacman", "--color", "never", "-U", "--noconfirm", state["archives"][name]["path"]])
    native(["/usr/bin/pacman", "-D", state["changed_reason"], name])
    update_state(removed=[entry for entry in state["removed"] if entry != name])
    return {"package": name}


SECURITY_FIELDS = ("Seccomp", "Seccomp_filters", "NoNewPrivs", "CapEff", "CapBnd")
SECURITY_PROPERTIES = (
    "SystemCallFilter", "SystemCallArchitectures", "SystemCallErrorNumber", "PrivateIPC",
    "RestrictNamespaces", "RestrictAddressFamilies", "NoNewPrivileges", "ProtectSystem",
    "ReadWritePaths", "PrivateTmp", "MemoryDenyWriteExecute", "LockPersonality",
    "RestrictRealtime", "RestrictSUIDSGID",
)
CONTEXT_ENVIRONMENT = ("PATH", "TMPDIR", "HOME", "http_proxy", "https_proxy", "no_proxy")
LIMIT_RESOURCES = (
    ("Max cpu time", resource.RLIMIT_CPU), ("Max file size", resource.RLIMIT_FSIZE),
    ("Max data size", resource.RLIMIT_DATA), ("Max stack size", resource.RLIMIT_STACK),
    ("Max core file size", resource.RLIMIT_CORE), ("Max resident set", resource.RLIMIT_RSS),
    ("Max processes", resource.RLIMIT_NPROC), ("Max open files", resource.RLIMIT_NOFILE),
    ("Max locked memory", resource.RLIMIT_MEMLOCK), ("Max address space", resource.RLIMIT_AS),
    ("Max file locks", 10), ("Max pending signals", resource.RLIMIT_SIGPENDING),
    ("Max msgqueue size", resource.RLIMIT_MSGQUEUE), ("Max nice priority", resource.RLIMIT_NICE),
    ("Max realtime priority", resource.RLIMIT_RTPRIO), ("Max realtime timeout", resource.RLIMIT_RTTIME),
)


def resource_limits(raw):
    result = []
    for name, number in LIMIT_RESOURCES:
        matched = re.search(r"^" + re.escape(name) + r"\s+(unlimited|[0-9]+)\s+(unlimited|[0-9]+)(?:\s.*)?$", raw, re.M)
        if matched is None:
            raise RuntimeError("The measured process limits are incomplete: " + name)
        result.append((number, tuple(resource.RLIM_INFINITY if value == "unlimited" else int(value)
                                     for value in matched.groups())))
    return result


def process_ancestry(pid, proc_root):
    """Retain where an inherited restriction appears, including the real units."""
    records = []
    seen = set()
    while pid:
        if pid in seen or len(seen) >= 64:
            raise RuntimeError("The measured generation has an invalid parent chain")
        seen.add(pid)
        proc = proc_root / str(pid)
        fields = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines() if ":" in line)
        cgroup = (proc / "cgroup").read_text()
        units = sorted({part for line in cgroup.splitlines() for part in line.split(":", 2)[2].split("/")
                        if part.endswith((".scope", ".service"))})
        shown = {unit: native(["systemctl", "show", unit,
                              *[arg for key in SECURITY_PROPERTIES for arg in ("-p", key)]]) for unit in units}
        records.append({"pid": pid, "ppid": int(fields["PPid"]),
                        "comm": (proc / "comm").read_text().strip(),
                        "start_ticks": (proc / "stat").read_text().rsplit(")", 1)[1].split()[19],
                        "status": {key: fields[key].strip() for key in SECURITY_FIELDS if key in fields},
                        "cgroup": cgroup, "unit_properties": shown})
        pid = records[-1]["ppid"]
    return records


def generation_context(proc_root=Path("/proc")):
    """Measure the live caller; a slice name alone is no sandbox evidence."""
    owner = identity()
    found = []
    for proc in proc_root.iterdir():
        if not proc.name.isdecimal():
            continue
        try:
            if (proc / "comm").read_text().strip() != "seeddesk-desktop"[:15]:
                continue
            fields = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines() if ":" in line)
            if [int(uid) for uid in fields["Uid"].split()] != [owner.pw_uid] * 4:
                continue
            found.append((proc, fields))
        except FileNotFoundError:
            continue
    if len(found) != 1:
        raise RuntimeError("No unique live account desktop generation for the refresh probe")
    leader, leader_fields = found[0]
    workers = []
    for task in (leader / "task").iterdir():
        try:
            # Linux exposes only the first 15 bytes of this thread's name.
            if (task / "comm").read_text().strip() == "seeddesk-package-updates"[:15]:
                workers.append(task)
        except FileNotFoundError:
            continue
    if len(workers) != 1:
        raise RuntimeError("No unique live package-update thread for the refresh probe")
    # Namespace and seccomp state can differ between threads. Measure the
    # package worker that actually forks the command, rather than its leader.
    proc = workers[0]
    fields = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines() if ":" in line)
    status = {key: fields[key].strip() for key in SECURITY_FIELDS if key in fields}
    groups = [int(value) for value in fields["Groups"].split()]
    namespaces = {name: os.readlink(proc / "ns" / name) for name in ("mnt", "ipc", "net")}
    cgroup = (proc / "cgroup").read_text()
    units = [part for line in cgroup.splitlines() for part in line.split(":", 2)[2].split("/")
             if part.endswith((".scope", ".service"))]
    if not units:
        raise RuntimeError("The generation has no observed systemd unit")
    unit = units[-1]
    shown = native(["systemctl", "show", unit, *[arg for key in SECURITY_PROPERTIES for arg in ("-p", key)]])
    environment = dict(entry.split("=", 1) for entry in (proc / "environ").read_bytes().decode(errors="replace").split("\0")
                       if "=" in entry)
    return {"pid": int(leader.name), "tid": int(proc.name),
            "start_ticks": (leader / "stat").read_text().rsplit(")", 1)[1].split()[19],
            "status": status, "groups": groups, "namespaces": namespaces,
            "leader_status": {key: leader_fields[key].strip() for key in status},
            "init_ipc": os.readlink(proc_root / "1/ns/ipc"), "cgroup": cgroup,
            "unit": unit, "unit_properties": shown,
            "limits": (proc / "limits").read_text(),
            "environment": {key: environment.get(key) for key in CONTEXT_ENVIRONMENT},
            "ancestry": process_ancestry(int(leader.name), proc_root)}


def probe_reproduction(context):
    if context is None:
        return "outside generation namespaces and restrictions"
    status = context["status"]
    if status.get("CapEff") != "0000000000000000":
        raise RuntimeError("The measured generation's effective capabilities cannot be copied safely")
    if status.get("Seccomp") == "0":
        return "measured namespaces, credentials and limits; no seccomp filter"
    if status.get("Seccomp") == "2" and status.get("Seccomp_filters") == "1":
        # This inspection's account launch installs the spawner's connect-only
        # guard. Do not claim that nsenter copies it: the product run is the
        # faithful confirmation, including the real filter and helper code.
        return "reproduced without the connect-only guard filter"
    raise RuntimeError("The measured generation's seccomp profile cannot be copied safely")


def probe_command(arguments, database, context=None):
    command = ["/usr/bin/runuser", "-u", ACCOUNT, "--", "/usr/bin/env", "-i", "-C", "/",
               "PATH=/usr/bin:/bin", "LC_ALL=C", "LANG=C", "CHECKUPDATES_DB=" + str(database), *arguments]
    if context is None:
        return command
    probe_reproduction(context)
    status = context["status"]
    # nsenter reproduces the mount/IPC/network views, but cannot copy seccomp.
    # Record the omitted filter explicitly. Match resource limits, bounding
    # capabilities and no_new_privs before the same account credential drop.
    bounding = int(status["CapBnd"], 16)
    no_new_privs = int(status["NoNewPrivs"])
    if no_new_privs not in (0, 1):
        raise RuntimeError("Unrecognised generation no_new_privs state")
    owner = identity()
    groups = [int(value) for value in context["groups"]]
    limits = resource_limits(context["limits"])
    script = ("import ctypes,os,resource,sys; libc=ctypes.CDLL(None,use_errno=True); "
              f"[resource.setrlimit(number,pair) for number,pair in {limits!r}]; "
              f"missing=[bit for bit in range(64) if not ({bounding} & (1<<bit))]; "
              "results=[(libc.prctl(24,bit,0,0,0),ctypes.get_errno()) for bit in missing]; "
              "assert all(result==0 or error==22 for result,error in results),results; "
              f"assert not {no_new_privs} or libc.prctl(38,1,0,0,0)==0; "
              f"os.setgroups({groups!r}); os.setresgid({owner.pw_gid},{owner.pw_gid},{owner.pw_gid}); "
              f"os.setresuid({owner.pw_uid},{owner.pw_uid},{owner.pw_uid}); "
              "os.execv(sys.argv[1],sys.argv[1:])")
    return ["/usr/bin/nsenter", "--target", str(context.get("tid", context["pid"])), "--mount", "--ipc", "--net", "--",
            "/usr/bin/python3", "-B", "-c", script, *command[4:]]


def filesystem_context(context, *, environment):
    paths = ["/etc/pacman.conf", "/etc/pacman.d/mirrorlist", "/usr/share/makepkg", "/usr/share/libalpm",
             "/tmp", str(cache()), "/etc/resolv.conf", "/run/systemd/resolve"]
    if environment.get("TMPDIR"):
        paths.append(environment["TMPDIR"])
    script = '''
import json,os,stat,sys
from pathlib import Path
records={}
for path in json.loads(sys.argv[1]):
    try:
        info=os.lstat(path)
        kind="symlink" if stat.S_ISLNK(info.st_mode) else "directory" if stat.S_ISDIR(info.st_mode) else "regular" if stat.S_ISREG(info.st_mode) else "other"
        records[path]={"exists":os.path.exists(path),"type":kind,"mode":stat.S_IMODE(info.st_mode),"uid":info.st_uid,"gid":info.st_gid,
                       "readable":os.access(path,os.R_OK),"writable":os.access(path,os.W_OK),
                       "target":os.readlink(path) if kind=="symlink" else None}
    except OSError as error:
        records[path]={"exists":False,"errno":error.errno}
fields=dict(line.split(":",1) for line in Path("/proc/self/status").read_text().splitlines() if ":" in line)
print(json.dumps({"paths":records,"limits":Path("/proc/self/limits").read_text(),
                  "status":{key:fields[key].strip() for key in ("Seccomp","Seccomp_filters","NoNewPrivs","CapEff","CapBnd") if key in fields}}))
'''
    record = native(probe_command(["/usr/bin/python3", "-B", "-c", script, json.dumps(paths)], cache(), context))
    return {**record, "observed": json.loads(record["stdout"])}


def refresh_diagnostics():
    """Reproduce native helpers only in an inspection overlay's private DBs."""
    state = read_state()
    if metadata(UNIT) != state["unit"]:
        raise RuntimeError("The update diagnostic relay unit changed")
    active = native(["systemctl", "is-active", UNIT.name], accepted=(0, 3))["status"] == 0
    host = Path("/var/lib/pacman/sync")
    result = {"host_before": tree(host), "commands": [], "failures": [], "filesystem": {}}
    owner = identity()
    try:
        if not active:
            native(["systemctl", "start", UNIT.name])
        context = generation_context()
        result["generation"] = context
        for location, restrictions in (("generation", context), ("outside", None)):
            try:
                result["filesystem"][location] = {"reproduction": probe_reproduction(restrictions),
                                                  **filesystem_context(restrictions, environment=context["environment"])}
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                result["failures"].append({"probe": location + "/filesystem", "error": str(error)})
            for name, arguments in (
                ("fakeroot", ["/usr/bin/fakeroot", "--", "/usr/bin/true"]),
                ("checkupdates", ["/usr/bin/checkupdates", "--nocolor"]),
                ("pacman", ["/usr/bin/fakeroot", "--", "/usr/bin/pacman", "-Sy",
                            "--disable-sandbox-filesystem", "--logfile", "/dev/null"]),
            ):
                label = location + "/" + name
                try:
                    with tempfile.TemporaryDirectory(prefix="seeddesk-update-probe-", dir=Path(owner.pw_dir) / ".cache") as temporary:
                        database = Path(temporary)
                        os.chown(database, owner.pw_uid, owner.pw_gid)
                        sync = database / "sync"
                        sync.mkdir(mode=0o700)
                        os.chown(sync, owner.pw_uid, owner.pw_gid)
                        (database / "local").symlink_to("/var/lib/pacman/local")
                        if name == "pacman":
                            arguments = [*arguments, "--dbpath", str(database)]
                        reproduction = probe_reproduction(restrictions)
                        record = native(probe_command(arguments, database, restrictions), accepted=range(-128, 256))
                        result["commands"].append({"probe": label, "reproduction": reproduction,
                                                   **record, "private_sync": tree(sync)})
                except subprocess.TimeoutExpired as error:
                    def decoded(value):
                        return value.decode(errors="replace") if isinstance(value, bytes) else value
                    result["failures"].append({"probe": label, "arguments": error.cmd, "timeout": error.timeout,
                                               "stdout": decoded(error.stdout), "stderr": decoded(error.stderr)})
                except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                    result["failures"].append({"probe": label, "error": str(error)})
        after = generation_context()
        if any(after.get(key) != context.get(key) for key in
               ("pid", "tid", "start_ticks", "status", "namespaces", "groups", "limits", "environment")):
            raise RuntimeError("The measured generation changed during the refresh diagnostic")
    finally:
        try:
            if not active:
                native(["systemctl", "stop", UNIT.name])
        finally:
            result["host_after"] = tree(host)
            write_json(WORK / "refresh-diagnostics.json", result)
    if result["host_before"] != result["host_after"]:
        raise RuntimeError("The private native diagnostic changed the host sync database")
    return result


def cleanup():
    if not (WORK / "state.json").exists():
        return {"prepared": False}
    state = read_state()
    failures = []
    def attempt(label, action):
        try:
            action()
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            failures.append({"operation": label, "error": str(error)})
    def stop_relay():
        if UNIT.exists():
            if state["unit"] is None or metadata(UNIT) != state["unit"]:
                raise RuntimeError("The owned mirror unit changed")
            native(["systemctl", "stop", UNIT.name])
            UNIT.unlink()
            native(["systemctl", "daemon-reload"])
    attempt("relay journal", lambda: write_json(WORK / "relay-journal.json", native([
        "journalctl", "--no-pager", "-u", UNIT.name, "-n", "400"])))
    attempt("mirror relay", stop_relay)
    attempt("network routes", lambda: network(False))
    attempt("withheld update helper", restore_program)
    for name in state["removed"]:
        def restore_package(name=name):
            native(["/usr/bin/pacman", "--color", "never", "-U", "--noconfirm", state["archives"][name]["path"]])
            if name == state.get("changed_package"):
                native(["/usr/bin/pacman", "-D", state["changed_reason"], name])
        attempt("package " + name, restore_package)
    for record in state["inputs"]:
        attempt(record["path"], lambda record=record: restore_file(record))
    for directory in sorted(state["created_marker_parents"], key=len, reverse=True):
        attempt(directory, lambda directory=directory: Path(directory).rmdir())
    result = {"prepared": True, "complete": not failures, "failures": failures,
              "mirror_unit_removed": not UNIT.exists()}
    write_json(WORK / "cleanup.json", result)
    if failures:
        raise RuntimeError("Update fixture cleanup was incomplete: " + json.dumps(result))
    return result


def relay():
    mirror = read_state()["mirror"]
    records = json.loads((WORK / "requests.json").read_text())
    mutex = threading.Lock()

    def record(value):
        with mutex:
            if len(records) >= 4096:
                raise RuntimeError("The diagnostic request evidence exceeded its bound")
            records.append(value)
            write_json(WORK / "requests.json", records)

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_arguments):
            pass

        def do_GET(self):
            if not re.fullmatch(r"/[a-z0-9-]+/os/[a-z0-9_]+/[A-Za-z0-9._+:%-]+", self.path):
                self.send_error(404)
                return
            mode = (WORK / "mode").read_text().strip()
            entry = {"path": self.path, "started": time.time(), "mode": mode,
                     "if_modified_since": self.headers.get("If-Modified-Since"),
                     "bytes": 0, "complete": False, "event": "started"}
            record(dict(entry))
            digest = hashlib.sha256()
            try:
                if mode == "fail":
                    self.send_error(503, "Manual diagnostic download refusal")
                    entry["status"] = 503
                    return
                headers = {"User-Agent": "SeedDesk-manual-update-diagnostic"}
                # The stall fixture opens an unconditional real stream even
                # when the saved DB is current; a 304 has no body to stall.
                if entry["if_modified_since"] and mode != "stall":
                    headers["If-Modified-Since"] = entry["if_modified_since"]
                request = urllib.request.Request(mirror + self.path, headers=headers)
                try:
                    response = urllib.request.urlopen(request, timeout=30)
                except urllib.error.HTTPError as error:
                    response = error
                with response:
                    entry.update(status=response.code, upstream=response.geturl(),
                                 last_modified=response.headers.get("Last-Modified"))
                    stall_body = mode == "stall" and response.code == 200 and self.path.endswith(".db")
                    self.send_response(response.code)
                    for name in ("Content-Length", "Content-Type", "Last-Modified", "ETag"):
                        # libcurl may accept an unchanged 200 without reading
                        # its body when Last-Modified satisfies its time condition.
                        # Only the deliberately stalled stream suppresses validators.
                        if stall_body and name in ("Last-Modified", "ETag"):
                            continue
                        if response.headers.get(name) is not None:
                            self.send_header(name, response.headers[name])
                    self.send_header("Connection", "close")
                    self.end_headers()
                    self.close_connection = True
                    while True:
                        chunk = response.read(65536)
                        if not chunk:
                            break
                        self.wfile.write(chunk)
                        self.wfile.flush()
                        digest.update(chunk)
                        entry["bytes"] += len(chunk)
                        if stall_body:
                            record({**entry, "event": "stalled", "at": time.time()})
                            while (WORK / "mode").read_text().strip() == "stall":
                                readable, _, _ = select.select([self.connection], [], [], 1)
                                if readable and not self.connection.recv(1, socket.MSG_PEEK):
                                    raise ConnectionAbortedError("The download client closed the stalled stream")
                            stall_body = False
                    entry["complete"] = True
            except (OSError, urllib.error.URLError) as error:
                entry["error"] = str(error)
            finally:
                record({**entry, "event": "finished", "finished": time.time(), "sha256": digest.hexdigest()})

    server = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    server.daemon_threads = True
    try:
        # Type=notify makes start wait for the bound listening socket rather
        # than merely the interpreter's exec. No guessed delay or retry is
        # needed before pacman first connects.
        address = os.environ["NOTIFY_SOCKET"]
        if address.startswith("@"):
            address = "\0" + address[1:]
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as notification:
            notification.connect(address)
            notification.sendall(b"READY=1")
            notification.shutdown(socket.SHUT_RDWR)
        server.serve_forever()
    finally:
        server.server_close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("action", choices=("prepare", "relay", "status", "snapshot", "expire", "clear", "stale",
                        "hold", "mode", "remove", "restore", "offline", "online", "marker",
                        "installed-remove", "installed-restore", "upgrade", "cleanup", "report", "diagnose-refresh"))
    parser.add_argument("value", nargs="?")
    arguments = parser.parse_args()
    sys.path.insert(0, str(arguments.root / "scripts"))
    sys.path.insert(0, str(arguments.root / "tools/fresh-install"))
    action = arguments.action
    if action == "relay":
        relay()
        return
    if action == "prepare":
        prepare(arguments.root, arguments.value)
    elif action in ("status", "snapshot"):
        print(json.dumps(status(full=action == "snapshot")))
    elif action in ("expire", "clear", "stale"):
        mutate_cache(clear=action == "clear", stale=action == "stale")
    elif action == "hold":
        set_hold(arguments.value)
    elif action == "mode":
        if arguments.value not in ("normal", "fail", "stall"):
            raise ValueError("Invalid mirror mode")
        import atomic_file
        atomic_file.write_text(WORK / "mode", arguments.value)
    elif action in ("remove", "restore"):
        optional(arguments.value, action == "remove")
    elif action in ("offline", "online"):
        network(action == "offline")
    elif action == "marker":
        marker(arguments.value)
    elif action in ("installed-remove", "installed-restore"):
        print(json.dumps(installed_change(action == "installed-remove")))
    elif action == "upgrade":
        record = native(["/usr/bin/pacman", "--color", "never", "-Syu", "--noconfirm"], timeout=8 * 3600)
        write_json(WORK / "full-upgrade.json", record)
        print(json.dumps(record))
    elif action == "cleanup":
        print(json.dumps(cleanup()))
    elif action == "diagnose-refresh":
        print(json.dumps(refresh_diagnostics()))
    elif action == "report":
        print(json.dumps({entry.name: entry.read_text() for entry in WORK.glob("*.json")} if WORK.exists() else {}))


if __name__ == "__main__":
    main()
