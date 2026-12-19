"""Root-only disposable-guest witness for the installed PAM executable, NSS/password, and protected
policy (synthetic conversations live in the native real-PAM fixture); never logs prompts or
responses and performs no guest work on import.
"""
from __future__ import annotations

import ctypes
import hashlib
import json
import os
from pathlib import Path
import pwd
import select
import signal
import socket
import stat
import struct
import subprocess
import sys
import time

# The host adapter resolves these placeholders before run or restoration.
HELPER = "@BROKER_PATH@"
SERVICE = Path("@PAM_SERVICE_PATH@")
WIRE_LIMIT = 16384


class Bound:
    """One caller-supplied wall-clock hang guard, never a success criterion."""

    def __init__(self, seconds):
        self.expires = time.monotonic() + seconds

    def remaining(self):
        remaining = self.expires - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("installed PAM witness stopped progressing")
        return remaining


def birth(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return int(fields[19])


def exact(stream, count, bound, *, eof=False):
    data = bytearray()
    while len(data) < count:
        stream.settimeout(bound.remaining())
        part = stream.recv(count - len(data))
        if not part:
            if eof and not data:
                return None
            raise RuntimeError("PAM helper ended inside a frame")
        data.extend(part)
    return data


def send(stream, value, bound):
    data = json.dumps(value).encode()
    stream.settimeout(bound.remaining())
    stream.sendall(struct.pack("!I", len(data)) + data)


# These fixed child instructions run before any account pathname is opened.
# The root driver owns only host policy and stdio pipes; its child takes every
# NSS credential, clears capabilities and then reads or executes account bytes.
_ACCOUNT_STAGE = r'''
import ctypes, os, pwd, sys
account = pwd.getpwuid(int(sys.argv[1]))
if account.pw_uid == 0 or account.pw_gid == 0:
    raise RuntimeError('PAM fixture requires an ordinary account')
libc = ctypes.CDLL(None, use_errno=True)
if os.geteuid() == 0:
    os.initgroups(account.pw_name, account.pw_gid)
    if libc.prctl(8, 0, 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), 'clear kept capabilities')
    os.setresgid(account.pw_gid, account.pw_gid, account.pw_gid)
    os.setresuid(account.pw_uid, account.pw_uid, account.pw_uid)
header = (ctypes.c_uint32 * 2)(0x20080522, 0)
bits = (ctypes.c_uint32 * 6)()
if libc.capset(header, bits) != 0 or libc.prctl(47, 4, 0, 0, 0) != 0:
    raise OSError(ctypes.get_errno(), 'clear account child capabilities')
if (os.getresuid() != (account.pw_uid,) * 3
        or os.getresgid() != (account.pw_gid,) * 3):
    raise RuntimeError('PAM fixture account credentials did not drop')
'''

# The parent pins this birth while the account child is held, before exec can
# refuse instantly. Both control and protocol endpoints occupy only stdio.
_HELD_EXEC = _ACCOUNT_STAGE + r'''
import json, socket
from pathlib import Path
control = socket.socket(fileno=1)
fields = Path('/proc/self/stat').read_text().rsplit(')', 1)[1].split()
control.sendall(json.dumps({'pid': os.getpid(), 'start_ticks': int(fields[19])}).encode() + b'\n')
if control.recv(1) != b'R':
    raise SystemExit(1)
control.close()
null = os.open('/dev/null', os.O_WRONLY)
os.dup2(null, 1)
if null != 1:
    os.close(null)
os.execv(sys.argv[2], sys.argv[2:])
'''


def reap_descendants(bound):
    """A dedicated subreaper drains even children that created another session."""
    while True:
        try:
            while os.waitpid(-1, os.WNOHANG)[0]:
                pass
        except ChildProcessError:
            return
        children = Path(f"/proc/self/task/{os.getpid()}/children").read_text().split()
        descriptors = []
        try:
            for child in children:
                # Only this process reaps its children, and it does so above:
                # each listed child is a process, running or a zombie, to pin.
                descriptor = os.pidfd_open(int(child))
                descriptors.append(descriptor)
                try:
                    signal.pidfd_send_signal(descriptor, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            if descriptors:
                if not select.select(descriptors, [], [], bound.remaining())[0]:
                    raise TimeoutError("PAM descendants did not exit")
            else:
                bound.remaining()
        finally:
            for descriptor in descriptors:
                os.close(descriptor)


def conversation(parent, answers, expected, receipt, bound, observe):
    answers = iter(answers)
    serial = 0
    while True:
        header = exact(parent, 4, bound, eof=True)
        if header is None:
            break
        size = struct.unpack("!I", header)[0]
        if size > WIRE_LIMIT:
            raise RuntimeError("PAM helper exceeded its frame bound")
        try:
            message = json.loads(exact(parent, size, bound))
        except (ValueError, UnicodeError):
            raise RuntimeError("PAM helper sent an invalid frame") from None
        if type(message) is not dict or len(message) != 1:
            raise RuntimeError("PAM helper sent an invalid message")
        if "Finished" in message:
            if expected is None or type(message["Finished"]) is not dict:
                raise RuntimeError("PAM helper produced an unexpected final frame")
            actual = message["Finished"]
            if (set(actual) != set(expected)
                    or any(type(actual[key]) is not type(value) or actual[key] != value
                           for key, value in expected.items())):
                raise RuntimeError("installed PAM final outcome disagreed")
            receipt["final"] = expected
            observe("waiting_eof")
            parent.settimeout(bound.remaining())
            if parent.recv(1):
                raise RuntimeError("PAM helper sent output after its final frame")
            break
        prompt = message.get("Prompt")
        serial += 1
        if (type(prompt) is not dict or set(prompt) != {"serial", "style", "text"}
                or type(prompt.get("serial")) is not int or prompt["serial"] != serial
                or prompt.get("style") != "Masked" or type(prompt.get("text")) is not str):
            raise RuntimeError("installed password prompt identity or style changed")
        receipt["prompts"].append({"serial": serial, "style": "Masked"})
        try:
            response = next(answers)
        except StopIteration:
            raise RuntimeError("PAM helper requested an unexpected response") from None
        send(parent, {"Response": {"serial": serial, "response": response}}, bound)
    if receipt["final"] != expected:
        raise RuntimeError("installed PAM final outcome disagreed")
    if next(answers, None) is not None:
        raise RuntimeError("installed PAM helper did not consume the expected response")
    expected_prompts = [{"serial": 1, "style": "Masked"}] if expected is not None else []
    if receipt["prompts"] != expected_prompts:
        raise RuntimeError("installed PAM password conversation changed")


def attempt(argv, answers, expected, status, bound, cleanup_seconds, *, account_uid=None,
            observe=lambda *_: None):
    """One dispatch, one framed transaction, full EOF, exact exit, then reaping."""
    parent, child = socket.socketpair()
    control, held = socket.socketpair()
    process = None
    pinned = None
    receipt = None
    try:
        process = subprocess.Popen(
            [sys.executable, "-I", "-B", "-c", _HELD_EXEC,
             str(os.getuid() if account_uid is None else account_uid), *argv],
            stdin=child, stdout=held, stderr=subprocess.DEVNULL,
            close_fds=True, start_new_session=True, cwd="/",
            env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"},
        )
        child.close()
        held.close()
        control.settimeout(bound.remaining())
        with control.makefile("rb") as reader:
            ready = json.loads(reader.readline(WIRE_LIMIT))
        if (type(ready) is not dict or set(ready) != {"pid", "start_ticks"}
                or type(ready["pid"]) is not int or ready["pid"] != process.pid
                or type(ready["start_ticks"]) is not int or ready["start_ticks"] < 0):
            raise RuntimeError("PAM helper omitted its held birth")
        pinned = os.pidfd_open(process.pid)
        if birth(process.pid) != ready["start_ticks"] or os.getpgid(process.pid) != process.pid:
            raise RuntimeError("PAM helper birth changed before release")
        receipt = dict(ready, prompts=[], final=None, eof=False, exit_code=None, retired=False)
        observe("helper_ready", receipt)
        control.sendall(b"R")
        control.close()
        conversation(parent, answers, expected, receipt, bound, lambda stage: observe(stage, receipt))
        receipt["eof"] = True
        observe("waiting_exit", receipt)
        if not select.select([pinned], [], [], bound.remaining())[0]:
            raise TimeoutError("PAM helper did not exit after EOF")
        # Keep the leader unreaped until group cleanup; no reused number can
        # acquire this process-group identity in the meantime.
        result = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT)
        actual_status = result.si_status if result.si_code == os.CLD_EXITED else -result.si_status
        receipt["exit_code"] = actual_status
        if receipt["final"] != expected or actual_status != status:
            raise RuntimeError("installed PAM outcome or exact helper exit disagreed")
    finally:
        failure = sys.exc_info()[1]
        for stream in (parent, child, control, held):
            stream.close()
        try:
            cleanup = Bound(cleanup_seconds)
            if process is not None:
                # Popen has not reaped this child, on either success or failure.
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait(timeout=cleanup.remaining())
            reap_descendants(cleanup)
            if receipt is not None:
                receipt["retired"] = True
        except BaseException as cleanup_error:
            if failure is None:
                raise
            failure.add_note("PAM child cleanup also failed: " + type(cleanup_error).__name__)
        finally:
            if pinned is not None:
                os.close(pinned)
    observe("retired", receipt)
    return receipt


_FINGERPRINT_SOURCE = r'''
def fingerprint(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(descriptor, "rb") as source:
        metadata = os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode):
            raise RuntimeError("installed PAM resource is not a regular file")
        return dict(device=metadata.st_dev, inode=metadata.st_ino,
                    uid=metadata.st_uid, gid=metadata.st_gid,
                    mode=stat.S_IMODE(metadata.st_mode), digest=hashlib.sha256(source.read()).hexdigest())
'''
exec(_FINGERPRINT_SOURCE)


def account_fingerprint(path, uid, bound):
    source = (_ACCOUNT_STAGE + '\nimport hashlib, json, stat\n'
              + _FINGERPRINT_SOURCE
              + '\nprint(json.dumps(fingerprint(sys.argv[2])))\n')
    result = subprocess.run([sys.executable, '-I', '-B', '-c', source, str(uid), str(path)],
                            check=True, stdin=subprocess.DEVNULL, capture_output=True, text=True, close_fds=True,
                            cwd='/', env={'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8'},
                            timeout=bound.remaining())
    if len(result.stdout) > WIRE_LIMIT:
        raise RuntimeError('account PAM executable identity exceeded its bound')
    return json.loads(result.stdout)


def save_record(root, name, value):
    temporary = root / (name + ".new")
    temporary.write_text(json.dumps(value) + "\n")  # atomic-write: exempt staged sibling; os.replace publishes it whole
    temporary.chmod(0o600)
    temporary.replace(root / name)


def identity(root):
    value = json.loads((root / "policy.json").read_text())
    if value["allocation"] != root.name.removeprefix("seeddesk-pam-"):
        raise RuntimeError("PAM policy backup belongs to another allocation")
    return value


def backup_path(root):
    return SERVICE.with_name(".seeddesk-unlock-" + root.name.removeprefix("seeddesk-pam-"))


def prepare(root, bound):
    directory = SERVICE.parent.lstat()
    if not stat.S_ISDIR(directory.st_mode) or directory.st_uid != 0 or directory.st_mode & 0o022:
        raise RuntimeError("installed PAM directory is not protected")
    account = pwd.getpwnam("seedtest")
    if account.pw_uid == 0 or pwd.getpwuid(account.pw_uid).pw_name != account.pw_name:
        raise RuntimeError("installed NSS identity does not round-trip")
    helper = account_fingerprint(HELPER, account.pw_uid, bound)
    policy = fingerprint(SERVICE)
    if helper["uid"] != account.pw_uid or helper["mode"] != 0o500:
        raise RuntimeError("installed unlock executable is not protected account-executable code")
    if policy["uid"] != 0 or policy["mode"] & 0o022:
        raise RuntimeError("installed unlock policy is not protected")
    save_record(root, "policy.json", dict(allocation=root.name.removeprefix("seeddesk-pam-"),
                                         policy=policy, helper=helper, uid=account.pw_uid))
    # Same-filesystem hard link retains the exact original inode across the
    # deliberate missing-policy interval. Restoration never overwrites a new file.
    os.link(SERVICE, backup_path(root), follow_symlinks=False)
    if fingerprint(backup_path(root)) != policy:
        raise RuntimeError("PAM policy changed during backup")


def restore(root, *, remove_backup=False):
    saved = identity(root)
    expected = saved["policy"]
    backup = backup_path(root)
    source = backup if backup.exists() else SERVICE
    observed = fingerprint(source)
    if {**observed, "mode": expected["mode"]} != expected:
        raise RuntimeError("PAM restoration no longer owns the original policy")
    if SERVICE.exists():
        current = fingerprint(SERVICE)
        if {**current, "mode": expected["mode"]} != expected:
            raise RuntimeError("another policy replaced the owned PAM service")
    else:
        os.link(backup, SERVICE, follow_symlinks=False)
    SERVICE.chmod(expected["mode"])
    if fingerprint(SERVICE) != expected:
        raise RuntimeError("PAM policy restoration did not preserve its original contents")
    if remove_backup:
        backup.unlink(missing_ok=True)
    return True


def run(root, seconds, cleanup_seconds, emit):
    bound = Bound(seconds)
    allocation = root.name.removeprefix("seeddesk-pam-")
    attempts = []
    passed = False
    restored = False
    error = None
    try:
        if ctypes.CDLL(None, use_errno=True).prctl(36, 1, 0, 0, 0) != 0:
            raise RuntimeError("PAM driver could not become a child subreaper")
        prepare(root, bound)
        saved = identity(root)
        emit(dict(saved, phase="prepared"))
        if (account_fingerprint(HELPER, saved["uid"], bound) != saved["helper"]
                or fingerprint(SERVICE) != saved["policy"]):
            raise RuntimeError("installed PAM resources changed before the admitted run")
        # The helper is told the virtual terminal of the login the session runs
        # inside, the console login a launch opens on VT9.
        argv = [HELPER, "--seeddesk-unlock-helper", str(saved["uid"]), "seedtest", "9"]

        def check(label, answers, expected, status=0, command=None):
            def checkpoint(stage, receipt):
                emit(dict(allocation=allocation, phase="attempt", label=label,
                          stage=stage, helper=receipt))

            receipt = attempt(command or argv, answers, expected, status, bound, cleanup_seconds,
                              account_uid=saved["uid"],
                              observe=checkpoint)
            attempts.append(dict(receipt, label=label))

        check("wrong_password", ["not-the-guest-password"], {"outcome": "rejected", "retry_after_micros": 0})
        check("right_password", ["Test123"], {"outcome": "accepted"})
        check("root_session", [], None, 1, [HELPER, "--seeddesk-unlock-helper", "0", "root", "9"])
        check("mismatched_identity", [], None, 1, [*argv[:-2], "root", argv[-1]])
        SERVICE.chmod(saved["policy"]["mode"] | 0o022)
        check("unprotected_policy", [], None, 1)
        restore(root)
        SERVICE.unlink()
        check("missing_policy", [], None, 1)
        restore(root)
        check("restored_password", ["Test123"], {"outcome": "accepted"})
        passed = True
    except BaseException as failure:
        error = type(failure).__name__
    finally:
        children_retired = False
        try:
            reap_descendants(Bound(cleanup_seconds))
            children_retired = True
        except BaseException as failure:
            error = error or type(failure).__name__
            passed = False
        if children_retired:
            try:
                restored = restore(root) if (root / "policy.json").exists() else True
            except BaseException as failure:
                error = error or type(failure).__name__
                passed = False
        # A failed child drain leaves restoration to the independent backend,
        # after the shared owner has retired the entire service cgroup.
        policy = fingerprint(SERVICE) if restored and (root / "policy.json").exists() else None
        emit(dict(allocation=allocation, phase="complete", passed=passed,
                  policy_restored=restored, policy=policy, attempts=attempts, error=error))
    return 0 if passed else 1


def cancelled(*_):
    raise InterruptedError("PAM driver retirement requested")


def main(*, emit=None):
    command, allocation, *arguments = sys.argv[1:]
    if len(allocation) != 32 or any(c not in "0123456789abcdef" for c in allocation):
        raise RuntimeError("invalid PAM allocation")
    root = Path("/run/seeddesk-pam-" + allocation)
    if command == "run":
        if emit is None:
            raise RuntimeError("PAM work requires the owned guest probe")
        root.mkdir(mode=0o700)
    elif command == "restore" and not root.exists():
        # The shared owner already retired before this independent call; a
        # missing directory therefore means no policy mutation was admitted.
        print(json.dumps({"allocation": allocation, "restored": True}))
        return 0
    metadata = root.lstat()
    if os.getuid() != 0 or not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o077:
        raise RuntimeError("PAM allocation must be a private root directory")
    if command == "run":
        signal.signal(signal.SIGTERM, cancelled)
        return run(root, float(arguments[0]), float(arguments[1]), emit)
    elif command == "restore":
        if (root / "policy.json").exists():
            restore(root, remove_backup=True)
        print(json.dumps({"allocation": allocation, "restored": True}))
    else:
        raise RuntimeError("unknown PAM fixture operation")
    return 0


if __name__ == "__main__":
    if "publish" in globals():
        # GuestProbeProcess owns the root scope before executing this source.
        # Return normally so its supervisor can send the typed terminal frame.
        if main(emit=publish):
            raise RuntimeError("the installed PAM witness failed")
    else:
        raise SystemExit(main())
