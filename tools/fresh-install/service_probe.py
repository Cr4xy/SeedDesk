#!/usr/bin/env python3
"""Public-API client for the manual install test; never an acceptance case.

The media consumer is shared with tests/vm/portal_client.py, copied beside this
file. Imports of guest bindings happen only on the guest, never in pure tests.
"""

import argparse
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile


def application_environment(pid: int, start_ticks: int, uid: int) -> dict[str, str]:
    process = Path(f"/proc/{pid}")
    def birth():
        return int((process / "stat").read_text().rsplit(")", 1)[1].split()[19])
    if process.stat().st_uid != uid or birth() != start_ticks:
        raise ValueError("the newly mapped application's process changed")
    environment = dict(item.split("=", 1) for item in (process / "environ").read_bytes().decode().split("\0")
                       if "=" in item)
    if birth() != start_ticks:
        raise ValueError("the application exited while its environment was read")
    address = environment.get("DBUS_SESSION_BUS_ADDRESS", "")
    # The holder overrides included stock listeners: one private filesystem
    # socket on every distribution. An extra endpoint is a product regression.
    if not re.fullmatch(rf"unix:path=/run/user/{uid}/seeddesk/bus/[A-Za-z0-9_.-]+(?:,guid=[a-f0-9]+)?", address):
        raise ValueError("the newly mapped application has no private SeedDesk bus; "
                         f"DBUS_SESSION_BUS_ADDRESS={address[:2048]!r}")
    runtime = environment.get("XDG_RUNTIME_DIR", "")
    if not runtime.startswith("/") or runtime == f"/run/user/{uid}":
        raise ValueError("the newly mapped application has no private launch runtime; "
                         f"XDG_RUNTIME_DIR={runtime[:512]!r}")
    return environment


def application_mount_namespace(pid: int, start_ticks: int, address: str, runtime: str) -> str:
    if pid is None or start_ticks is None or pid <= 0 or start_ticks <= 0:
        raise ValueError("document probe needs the observed application's process birth")
    environment = application_environment(pid, start_ticks, os.getuid())
    if (environment["DBUS_SESSION_BUS_ADDRESS"], environment["XDG_RUNTIME_DIR"]) != (address, runtime):
        raise ValueError("document probe does not name the observed application's bus and runtime")
    application = os.readlink(f"/proc/{pid}/ns/mnt")
    current = os.readlink("/proc/self/ns/mnt")
    if current != application:
        raise ValueError("document probe is outside the application's mount namespace; "
                         f"application={application!r}, probe={current!r}")
    # nsenter may have raced exit/PID reuse. Check the birth again before Add
    # creates anything; the helper has already dropped root through runuser.
    if application_environment(pid, start_ticks, os.getuid()) != environment:
        raise ValueError("the application changed while its mount namespace was checked")
    return current


def probe_evidence(stage: str, **values) -> None:
    print(json.dumps({"stage": stage, **values}), flush=True)


def media_evidence(runtime: str) -> dict:
    evidence = {"logs": {}, "truncated": False}
    directory = Path(runtime) / "seeddesk-portal-media"
    try:
        descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError as error:
        evidence["error"] = str(error)[:512]
        return evidence
    try:
        metadata = os.fstat(descriptor)
        if metadata.st_uid != os.getuid() or metadata.st_mode & 0o077:
            raise ValueError("media helper logs are not a private launch directory")
        with os.scandir(descriptor) as entries:
            for count, entry in enumerate(entries):
                if count == 64:
                    evidence["truncated"] = True
                    break
                if not re.fullmatch(r"capture-[0-9]{1,20}-(?:daemon|session-manager|producer)\.log(?:\.1)?", entry.name):
                    continue
                if len(evidence["logs"]) == 18:
                    evidence["truncated"] = True
                    break
                try:
                    file_descriptor = os.open(entry.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC,
                                              dir_fd=descriptor)
                    with os.fdopen(file_descriptor, "rb") as file:
                        details = os.fstat(file.fileno())
                        if not stat.S_ISREG(details.st_mode) or details.st_uid != os.getuid():
                            raise ValueError("media helper log is not an owned regular file")
                        file.seek(max(0, details.st_size - 16384))
                        tail = file.read(16384)
                    evidence["logs"][entry.name] = {"bytes": details.st_size, "tail": tail.decode(errors="replace"),
                                                    "truncated": details.st_size > len(tail)}
                except (OSError, ValueError) as error:
                    evidence["logs"][entry.name] = {"error": str(error)[:512]}
    except (OSError, ValueError) as error:
        evidence["error"] = str(error)[:512]
    finally:
        os.close(descriptor)
    return evidence


def mount_evidence(mount: str, process: str) -> dict:
    try:
        with Path(f"/proc/{process}/mountinfo").open() as file:
            table = file.read(2 * 1024 * 1024 + 1)
        rows = []
        fuse = False
        for line in table.splitlines():
            fields = line.split()
            if len(fields) < 7 or " - " not in line:
                continue
            point = re.sub(r"\\([0-7]{3})", lambda match: chr(int(match[1], 8)), fields[4])
            if point == mount:
                details = line.split(" - ", 1)[1].split()
                if not details:
                    continue
                filesystem = details[0]
                fuse = fuse or filesystem == "fuse" or filesystem.startswith("fuse.")
                if len(rows) < 8:
                    rows.append(line[:2048])
        return {"fuse": fuse, "matches": rows, "complete": len(table) <= 2 * 1024 * 1024}
    except (OSError, ValueError) as error:
        return {"error": str(error)[:512]}


def directory_evidence(path: Path) -> dict:
    try:
        names = []
        with os.scandir(path) as entries:
            for entry in entries:
                if len(names) == 64:
                    return {"entries": sorted(names), "truncated": True}
                names.append(entry.name[:255])
        return {"entries": sorted(names), "truncated": False}
    except OSError as error:
        return {"error": str(error)[:512]}


def document_owner_evidence(bus, dbus) -> dict:
    evidence = {}
    try:
        control = dbus.Interface(bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus"),
                                 "org.freedesktop.DBus")
        owner = str(control.GetNameOwner("org.freedesktop.portal.Documents", timeout=30))
        evidence["unique_name"] = owner[:255]
        pid = int(control.GetConnectionUnixProcessID(owner, timeout=30))
        evidence["pid"] = pid
        executable = os.readlink(f"/proc/{pid}/exe")
        evidence["executable"] = executable[:4096]
        properties = dbus.Interface(bus.get_object(owner, "/org/freedesktop/portal/documents"),
                                    "org.freedesktop.DBus.Properties")
        evidence["interface_version"] = repr(properties.Get("org.freedesktop.portal.Documents", "version", timeout=30))[:2048]
        metadata = Path(executable).stat()
        if (Path(executable).name == "xdg-document-portal" and stat.S_ISREG(metadata.st_mode)
                and metadata.st_uid == 0 and metadata.st_mode & 0o022 == 0):
            with tempfile.TemporaryFile() as output:
                completed = subprocess.run([executable, "--version"], stdin=subprocess.DEVNULL,
                                           stdout=output, stderr=subprocess.STDOUT, timeout=10)
                output.seek(0)
                evidence["executable_version"] = output.read(2048).decode(errors="replace")
                evidence["version_exit_status"] = completed.returncode
        else:
            evidence["version_error"] = "the owner is not an immutable installed document portal"
    except Exception as error:
        evidence["error"] = str(error)[:512]
    return evidence


def documents(address: str, runtime: str, directory: Path, *, application_pid: int | None = None) -> dict:
    import dbus
    from dbus.mainloop.glib import DBusGMainLoop
    DBusGMainLoop(set_as_default=True)
    bus = dbus.bus.BusConnection(address)
    path = None
    identity = None
    try:
        portal = dbus.Interface(bus.get_object("org.freedesktop.portal.Documents", "/org/freedesktop/portal/documents"),
                                "org.freedesktop.portal.Documents")
        probe_evidence("document-owner", **document_owner_evidence(bus, dbus))
        mount_reply = portal.GetMountPoint(timeout=30)
        probe_evidence("mount-reply", reply=repr(mount_reply)[:2048])
        mount = os.fsdecode(bytes(mount_reply).rstrip(b"\0"))
        expected_mount = str(Path(runtime) / "doc")
        probe_evidence("document-mount", expected=expected_mount, observed=mount,
                       probe=mount_evidence(expected_mount, "self"),
                       application=mount_evidence(expected_mount, str(application_pid)) if application_pid else None,
                       directory=directory_evidence(Path(expected_mount)))
        if mount != str(Path(runtime) / "doc"):
            raise RuntimeError("document service returned the wrong private launch mount")
        with tempfile.NamedTemporaryFile(dir=directory, prefix="document-", suffix=".txt", delete=False) as file:
            path = Path(file.name)
            payload = b"SeedDesk fresh-install document access\n"
            file.write(payload)
            file.flush()
            reply = portal.Add(dbus.types.UnixFd(file.fileno()), False, False, timeout=30)
            probe_evidence("add-reply", reply=repr(reply)[:2048])
            # 1.22.1 generates D-Bus-safe base64 tokens, including underscores:
            # https://github.com/flatpak/xdg-desktop-portal/blob/1.22.1/src/xdp-utils.c
            # Match SeedDesk's bounded safe leaf contract for old/new helpers.
            if not isinstance(reply, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,255}", reply):
                raise RuntimeError(f"document service returned an invalid document identity: {repr(reply)[:2048]}")
            identity = str(reply)
        exported = Path(mount) / identity / path.name
        probe_evidence("document-directory", identity=identity,
                       directory=directory_evidence(Path(mount) / identity))
        if exported.read_bytes() != payload:
            raise RuntimeError("document service did not export the synthetic file's exact bytes")
        return {"document_exported": True, "mount": mount}
    finally:
        try:
            if identity is not None:
                portal.Delete(identity, timeout=30)
        finally:
            if path is not None:
                path.unlink(missing_ok=True)
            bus.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("environment", "documents", "screencast", "media-evidence"))
    parser.add_argument("--pid", type=int)
    parser.add_argument("--start-ticks", type=int)
    parser.add_argument("--runtime")
    parser.add_argument("--address")
    parser.add_argument("--state", type=Path)
    args = parser.parse_args()
    if args.operation == "media-evidence":
        print(json.dumps(media_evidence(args.runtime)))
        return 0
    if args.operation == "environment":
        environment = application_environment(args.pid, args.start_ticks, os.getuid())
        print(json.dumps({key: environment.get(key, "") for key in ("DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR")}))
        return 0
    if args.operation == "documents":
        namespace = application_mount_namespace(args.pid, args.start_ticks, args.address, args.runtime)
        print(f"Document probe: application pid={args.pid}, start_ticks={args.start_ticks}, "
              f"mount_namespace={namespace}", flush=True)
        evidence = documents(args.address, args.runtime, args.state.parent, application_pid=args.pid)
        evidence.update(application_pid=args.pid, application_start_ticks=args.start_ticks, mount_namespace=namespace)
        print(json.dumps(evidence))
        return 0
    from portal_client import State, load_guest_bindings, run_screencast
    state = State(args.state)
    try:
        load_guest_bindings()
        args.types, args.cursor_mode = 1, 2
        args.expect_cancel, args.accept_transport_close = False, False
        run_screencast(args, state)
        return 0
    except Exception as error:
        state.update(phase="failed", error=f"{type(error).__name__}: {error}")
        raise


if __name__ == "__main__":
    raise SystemExit(main())
