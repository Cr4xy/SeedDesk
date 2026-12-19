"""Explicit sudo entry: stage raw setup bytes, then leave account paths behind.

This file and the small Make/shell entry are the initial checkout trust handoff.
All subsequent root Python imports come from a fresh root-owned directory.
The source producer and package/build worker execute with the account's IDs.
"""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import pwd
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile

MAX_KIT_FILES = 32
MAX_KIT_BYTES = 2 * 1024 * 1024
STAGE_PREFIX = "seeddesk-root-setup-"
LIFETIME = ".setup-lifetime-v1"


def process_ticks(pid, *, owner=0):
    # Cleanup evidence only: no PID from this record is signalled or adopted.
    descriptor = os.open(f"/proc/{pid}", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        if os.fstat(descriptor).st_uid != owner:
            raise ValueError("setup process ownership could not be verified")
        source = os.open("stat", os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=descriptor)
        try:
            data = os.read(source, 4097)
        finally:
            os.close(source)
        if len(data) > 4096:
            raise ValueError("setup process observation exceeds its bound")
        fields = data.rsplit(b") ", 1)[1].split()
        return None if fields[0] == b"Z" else int(fields[19])
    finally:
        os.close(descriptor)


def stage_lifetime(directory, state, *, owner=0):
    value = dict(version=1, state=state, pid=os.getpid(), ticks=process_ticks(os.getpid(), owner=owner))
    data = json.dumps(value).encode() + b"\n"
    parent = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    temporary = LIFETIME + "." + os.urandom(16).hex()
    try:
        metadata = os.fstat(parent)
        if metadata.st_uid != owner or stat.S_IMODE(metadata.st_mode) != 0o700:
            raise ValueError("setup staging is not protected")
        descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                             0o600, dir_fd=parent)
        with os.fdopen(descriptor, "wb") as output:  # atomic-write: exempt unpublished create-new cleanup evidence
            os.fchmod(output.fileno(), 0o600)
            if owner == 0:
                os.fchown(output.fileno(), 0, 0)
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        os.rename(temporary, LIFETIME, src_dir_fd=parent, dst_dir_fd=parent)
        os.fsync(parent)
        return value
    finally:
        try:
            os.unlink(temporary, dir_fd=parent)
        except FileNotFoundError:
            pass
        os.close(parent)


def valid_process_identity(value):
    return (isinstance(value, dict) and type(value.get("pid")) is int and 0 < value["pid"] < 2**31
            and type(value.get("ticks")) is int and value["ticks"] > 0)


def unique_fields(pairs):
    value = {}
    for name, item in pairs:
        if name in value:
            raise ValueError("duplicate setup lifetime field")
        value[name] = item
    return value


def stopped_process(value, *, owner):
    try:
        return process_ticks(value["pid"], owner=owner) != value["ticks"]
    except FileNotFoundError:
        return True


def stopped_stage(descriptor, *, owner=0):
    record = os.open(LIFETIME, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=descriptor)
    try:
        metadata = os.fstat(record)
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != owner or metadata.st_nlink != 1
                or stat.S_IMODE(metadata.st_mode) != 0o600 or metadata.st_size > 1024):
            return False
        value = json.loads(os.read(record, 1025), object_pairs_hook=unique_fields)
    finally:
        os.close(record)
    if (not isinstance(value, dict)
            or type(value.get("version")) is not int or value["version"] != 1
            or value.get("state") != "preparing"
            or not valid_process_identity(value)):
        return False
    keys = {"version", "state", "pid", "ticks"}
    if set(value) != keys:
        return False
    return stopped_process(value, owner=owner)


def reclaim_stages(path=Path("/run"), *, owner=0):
    """Bounded cleanup of stopped setup copies, never snapshots or account data."""
    parent = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        info = os.fstat(parent)
        if info.st_uid != owner or info.st_mode & 0o022:
            raise ValueError("setup cleanup needs protected runtime storage")
        with os.scandir(parent) as entries:
            names = []
            for number, item in enumerate(entries):
                if number >= 4096:
                    return  # Incomplete inventory grants no cleanup.
                if re.fullmatch(STAGE_PREFIX + r"[a-z0-9_]{8}", item.name):
                    names.append(item.name)
        for name in sorted(names)[:128]:
            try:
                stage = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
                try:
                    info = os.fstat(stage)
                    if info.st_uid != owner or stat.S_IMODE(info.st_mode) != 0o700 or not stopped_stage(stage, owner=owner):
                        continue
                    remove_stage_contents(stage, owner=owner)
                finally:
                    os.close(stage)
                os.rmdir(name, dir_fd=parent)
            except (OSError, ValueError, KeyError, IndexError, TypeError):
                # Missing, unsafe and incomplete evidence is retained. Retry a
                # partial stopped cleanup on the next explicit setup.
                continue
    finally:
        os.close(parent)


def bounded_stage_names(descriptor, limit):
    names = []
    with os.scandir(descriptor) as entries:
        for item in entries:
            if len(names) >= limit:
                raise ValueError("setup staging exceeds its entry bound")
            names.append(item.name)
    return names


def remove_stage_contents(stage, *, owner=0):
    # The setup kit is flat. Validate every entry before deleting any of it.
    names = bounded_stage_names(stage, MAX_KIT_FILES + 1)
    for name in names:
        info = os.stat(name, dir_fd=stage, follow_symlinks=False)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_nlink != 1 or info.st_mode & 0o022:
            raise ValueError("unsafe setup staging entry")
    for name in names:
        if name != LIFETIME:
            os.unlink(name, dir_fd=stage)
    os.unlink(LIFETIME, dir_fd=stage)


def receive_kit(source, directory, *, owner=0):
    total = 0
    names = set()
    while True:
        raw = source.readline(1025)
        if not raw.endswith(b"\n") or len(raw) > 1024:
            raise ValueError("incomplete setup source transfer")
        header = json.loads(raw)
        if header == {"end": True} and type(header["end"]) is bool:
            break
        if (not isinstance(header, dict) or set(header) != {"name", "size", "sha256"}
                or not isinstance(header["name"], str)
                or re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", header["name"]) is None
                or header["name"] in names or len(names) >= MAX_KIT_FILES
                or type(header["size"]) is not int or not 0 < header["size"] <= MAX_KIT_BYTES
                or not isinstance(header["sha256"], str)
                or re.fullmatch(r"[0-9a-f]{64}", header["sha256"]) is None):
            raise ValueError("invalid setup source transfer")
        total += header["size"]
        if total > MAX_KIT_BYTES:
            raise ValueError("setup sources exceed their transfer bound")
        descriptor = os.open(directory / header["name"],
                             os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
        digest = hashlib.sha256()
        with os.fdopen(descriptor, "wb") as output:  # atomic-write: exempt unpublished create-new kit inode
            os.fchmod(output.fileno(), 0o600)
            if owner == 0:
                os.fchown(output.fileno(), 0, 0)
            remaining = header["size"]
            while remaining:
                data = source.read(min(remaining, 65536))
                if not data:
                    raise ValueError("incomplete setup source bytes")
                digest.update(data)
                output.write(data)
                remaining -= len(data)
            if digest.hexdigest() != header["sha256"]:
                raise ValueError("setup sources changed during transfer")
            output.flush()
            os.fchmod(output.fileno(), 0o400)
            os.fsync(output.fileno())
        names.add(header["name"])
    if "main.py" not in names:
        raise ValueError("setup source transfer has no root entry")
    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def invoking_account():
    uid = os.environ.get("SUDO_UID", "")
    if not uid.isascii() or not uid.isdecimal() or not 0 < int(uid) < 2**32:
        raise ValueError("Run sudo make run-fast from the account that builds SeedDesk.")
    account = pwd.getpwuid(int(uid))
    if pwd.getpwnam(account.pw_name).pw_uid != account.pw_uid or os.environ.get("SUDO_USER") != account.pw_name:
        raise ValueError("The sudo account does not agree with the host account database.")
    return account


def drop_account(account):
    # The root interpreter never runs the worker's account pathname. The
    # credential drop precedes Python's exec and every account source read.
    import ctypes
    library = ctypes.CDLL(None, use_errno=True)
    if library.prctl(8, 0, 0, 0, 0) != 0:  # PR_SET_KEEPCAPS
        raise OSError(ctypes.get_errno(), "cannot clear retained capabilities")
    if library.prctl(47, 4, 0, 0, 0) != 0:  # PR_CAP_AMBIENT_CLEAR_ALL
        raise OSError(ctypes.get_errno(), "cannot clear ambient capabilities")
    os.setsid()
    os.initgroups(account.pw_name, account.pw_gid)
    os.setresgid(account.pw_gid, account.pw_gid, account.pw_gid)
    os.setresuid(account.pw_uid, account.pw_uid, account.pw_uid)
    class Header(ctypes.Structure):
        _fields_ = [("version", ctypes.c_uint32), ("pid", ctypes.c_int)]
    class Data(ctypes.Structure):
        _fields_ = [("effective", ctypes.c_uint32), ("permitted", ctypes.c_uint32), ("inheritable", ctypes.c_uint32)]
    header = Header(0x20080522, 0)
    data = (Data * 2)()
    if library.capset(ctypes.byref(header), ctypes.byref(data)) != 0:
        raise OSError(ctypes.get_errno(), "cannot clear child capabilities")
    if library.prctl(38, 1, 0, 0, 0) != 0:  # PR_SET_NO_NEW_PRIVS
        raise OSError(ctypes.get_errno(), "cannot prevent renewed privileges")


def stop_worker(child):
    # Keep the worker unreaped until its whole private process group has ended.
    # Even an exited worker may have left a compiler or transfer descendant.
    if child.returncode is not None:
        return  # Its PID is no longer pinned; never signal a recycled group.
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    child.wait()


def account_worker(arguments, account, channel):
    """The account worker's command line and its whole environment.

    The person's choices reach it as explicit options; of the environment
    only REPLACE_CRASH_HANDLER passes, as before. ACCEPT_KNOWN_ADVISORIES=1
    becomes --accept-known-advisories, and ACCEPT_UNREADABLE_AUDITS=1
    --accept-unreadable-audits, so neither travels as a variable.
    """
    command = ["/usr/bin/python3", "-I", "-B", str(arguments.root / "root/scripts/root_setup_account.py"),
               "--root", str(arguments.root), "--channel", str(channel)]
    for option in ("fast", "install_only", "development", "keep_pulseaudio", "replace_crash_handler", "report_reboot",
                   "accept_known_advisories", "accept_unreadable_audits"):
        if getattr(arguments, option):
            command.append("--" + option.replace("_", "-"))
    environment = {"PATH": "/usr/bin:/bin", "HOME": account.pw_dir, "LANG": "C.UTF-8"}
    if os.environ.get("REPLACE_CRASH_HANDLER") == "1":
        environment["REPLACE_CRASH_HANDLER"] = "1"
    return command, environment


def parse_arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--fast", action="store_true")
    parser.add_argument("--install-only", action="store_true")
    parser.add_argument("--development", action="store_true")
    parser.add_argument("--keep-pulseaudio", action="store_true")
    parser.add_argument("--replace-crash-handler", action="store_true")
    parser.add_argument("--report-reboot", action="store_true")
    # The explicit yes to the listed hardware fixes for a run without a terminal.
    parser.add_argument("--apply-hardware-fixes", action="store_true")
    # The person's explicit choice to build past a known security advisory of a
    # dependency, at their own risk: ACCEPT_KNOWN_ADVISORIES=1 on sudo make
    # run-fast or sudo make run, which make hands this process as the variable.
    parser.add_argument("--accept-known-advisories", action="store_true")
    # The same kind of choice for a crate only an audit set that could not be
    # read might vouch for: ACCEPT_UNREADABLE_AUDITS=1.
    parser.add_argument("--accept-unreadable-audits", action="store_true")
    arguments = parser.parse_args(argv)
    accepting = os.environ.get("ACCEPT_KNOWN_ADVISORIES", "")
    if accepting not in ("", "1"):
        raise ValueError("ACCEPT_KNOWN_ADVISORIES takes only the value 1.")
    arguments.accept_known_advisories = arguments.accept_known_advisories or accepting == "1"
    unvouched = os.environ.get("ACCEPT_UNREADABLE_AUDITS", "")
    if unvouched not in ("", "1"):
        raise ValueError("ACCEPT_UNREADABLE_AUDITS takes only the value 1.")
    arguments.accept_unreadable_audits = arguments.accept_unreadable_audits or unvouched == "1"
    return arguments


def main():
    arguments = parse_arguments()
    if arguments.keep_pulseaudio and arguments.install_only and not arguments.development:
        raise ValueError("--keep-pulseaudio needs the development claim, which --install-only alone leaves out.")
    if os.geteuid() != 0:
        raise ValueError("Root setup needs sudo make run-fast from your own terminal.")
    account = invoking_account()
    root_end, account_end = socket.socketpair()
    command, environment = account_worker(arguments, account, account_end.fileno())
    # /run is a protected system directory; the new private directory is
    # explicit-mode and unpublished until every source has been verified.
    parent = os.lstat("/run")
    if not stat.S_ISDIR(parent.st_mode) or parent.st_uid != 0 or parent.st_mode & 0o022:
        raise ValueError("Root setup needs the protected host runtime directory.")
    reclaim_stages()
    directory = Path(tempfile.mkdtemp(prefix=STAGE_PREFIX, dir="/run"))
    child = None
    try:
        directory.chmod(0o700)
        os.chown(directory, 0, 0)
        stage_lifetime(directory, "preparing")
        child = subprocess.Popen(command, env=environment, cwd="/", close_fds=True,
                                 pass_fds=(account_end.fileno(),), preexec_fn=lambda: drop_account(account))
        account_end.close()
        with root_end.makefile("rwb") as channel:
            receive_kit(channel, directory)
            sys.path.insert(0, str(directory))
            spec = importlib.util.spec_from_file_location("seeddesk_root_setup", directory / "main.py")
            module = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
            result = module.run(channel, account, arguments, directory)
        # Observe without reaping: the worker PID pins its private process
        # group until cleanup, even when a descendant kept running.
        outcome = os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOWAIT)
        if outcome.si_code != os.CLD_EXITED or outcome.si_status != 0:
            raise ValueError("Account preparation did not finish; review its error above.")
        return result
    finally:
        root_end.close()
        if child is not None:
            stop_worker(child)
        account_end.close()
        shutil.rmtree(directory)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(f"SeedDesk root setup could not finish: {error}", file=sys.stderr)
        raise SystemExit(1)
