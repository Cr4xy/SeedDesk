#!/usr/bin/env python3
"""What a compiler process touched, as the kernel saw it rather than rustc.

rustc's dep-info names the sources rustc itself read. A procedural macro runs
inside rustc and can open any file without rustc hearing of it:
`wayland-scanner` reads protocol XML through `std::fs`, `document-features`
the crate's own `Cargo.toml`. rustc also probes for files it then does not
read, `foo.rs` before `foo/mod.rs`. The compiler cache records such a
compilation only from what this module observed: the compiler runs under
`strace`, every system call that names a path, starts a process, touches the
network or receives a descriptor is written down, one file per thread, and
`read` turns those files into accesses or refuses to.

The tracer is optional. `available` answers whether this host can trace at
all; without it the cache keeps such compilations private, as before.
Nothing here decides what an access means for the key: that is the cache's
(`compiler_cache.Observed`). This module only refuses what no key can account
for -- a child process, a network or descriptor-passing call, a changed
working directory, a call it does not know, a result it cannot read, and a
trace that ended before every thread did.
"""
from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess

#: Where a tracer is looked for. The compiler runs with scripts/cargo.sh's
#: fixed PATH, whose system directories these are.
SEARCH = "/usr/bin:/bin"
#: Every call that names a path, starts or replaces a process, or opens a way
#: in for a descriptor or data that names no path.
CALLS = ("%file", "%process", "%network", "getdents64", "getdents", "recvmsg", "recvmmsg",
         "pidfd_getfd", "pidfd_open", "open_by_handle_at", "name_to_handle_at", "io_uring_setup",
         "fchdir", "chdir")
#: Where a call names its path: the argument, and the descriptor argument it
#: is relative to, or None for the working directory.
#: The calls that read a path's content, or create it when asked to write.
OPENING = {"open": (0, None), "openat": (1, 0), "openat2": (1, 0), "creat": (0, None)}
#: The calls that ask whether a path exists and what it is.
PROBING = {"stat": (0, None), "lstat": (0, None), "newfstatat": (1, 0), "fstatat64": (1, 0),
           "statx": (1, 0), "statfs": (0, None), "access": (0, None), "faccessat": (1, 0),
           "faccessat2": (1, 0), "getxattr": (0, None), "lgetxattr": (0, None), "listxattr": (0, None),
           "llistxattr": (0, None)}
READLINK = {"readlink": (0, None), "readlinkat": (1, 0)}
#: The calls that change the filesystem; the cache accepts them only inside
#: the compiler's own output directories. A rename or link names two paths.
WRITING = {"mkdir": [(0, None)], "mkdirat": [(1, 0)], "unlink": [(0, None)], "unlinkat": [(1, 0)],
           "rmdir": [(0, None)], "rename": [(0, None), (1, None)], "renameat": [(1, 0), (3, 2)],
           "renameat2": [(1, 0), (3, 2)], "link": [(0, None), (1, None)], "linkat": [(1, 0), (3, 2)],
           "symlink": [(1, None)], "symlinkat": [(2, 1)], "chmod": [(0, None)], "fchmodat": [(1, 0)],
           "fchmodat2": [(1, 0)], "chown": [(0, None)], "lchown": [(0, None)], "fchownat": [(1, 0)],
           "utime": [(0, None)], "utimes": [(0, None)], "utimensat": [(1, 0)], "futimesat": [(1, 0)],
           "truncate": [(0, None)], "mknod": [(0, None)], "mknodat": [(1, 0)], "setxattr": [(0, None)],
           "lsetxattr": [(0, None)], "removexattr": [(0, None)], "lremovexattr": [(0, None)]}
#: Calls that change nothing a key could miss: the process ending, waiting
#: for its threads, signalling them, and asking where it is.
HARMLESS = {"exit", "exit_group", "wait4", "waitid", "kill", "tkill", "tgkill", "rt_sigqueueinfo",
            "rt_tgsigqueueinfo", "getcwd", "pidfd_send_signal"}
#: What the cache refuses outright, with the reason it names.
REFUSED = {
    "fork": "it started a child process", "vfork": "it started a child process",
    "execveat": "it started a child process",
    "recvmsg": "it may have received a descriptor", "recvmmsg": "it may have received a descriptor",
    "pidfd_getfd": "it took another process's descriptor", "pidfd_open": "it opened another process",
    "open_by_handle_at": "it opened a file by handle", "name_to_handle_at": "it opened a file by handle",
    "io_uring_setup": "it set up I/O no trace sees",
    "chdir": "it changed its working directory", "fchdir": "it changed its working directory",
    "chroot": "it changed its root directory", "pivot_root": "it changed its root directory",
    "inotify_add_watch": "it watched a path", "fanotify_mark": "it watched a path",
    "mount": "it mounted a filesystem", "umount2": "it mounted a filesystem",
    "swapon": "it changed the system", "swapoff": "it changed the system", "acct": "it changed the system",
    "quotactl": "it changed the system", "uselib": "it loaded a library no trace names",
}
NETWORK = {"socket", "socketpair", "bind", "connect", "listen", "accept", "accept4", "getsockname",
           "getpeername", "sendto", "recvfrom", "setsockopt", "getsockopt", "shutdown", "sendmsg",
           "sendmmsg"}
#: An open with any of these may change the file rather than read it.
WRITE_FLAGS = ("O_WRONLY", "O_RDWR", "O_CREAT", "O_TRUNC", "O_APPEND", "O_TMPFILE")

LINE = re.compile(r"(?P<call>[a-z_0-9]+)\((?P<arguments>.*)\)\s+= (?P<result>.*)\Z")
STRING = re.compile(r'"((?:\\x[0-9a-f]{2})*)"(\.\.\.)?')
ANNOTATED = re.compile(r"<((?:\\x[0-9a-f]{2})*)>")
DESCRIPTOR = re.compile(r"(?:AT_FDCWD|-?\d+)(?:<((?:\\x[0-9a-f]{2})*)>)?\Z")
RESULT = re.compile(r"(?P<value>-?\d+|0x[0-9a-f]+|\?)(?:<(?P<path>(?:\\x[0-9a-f]{2})*)>)?"
                    r"(?: (?P<errno>E[A-Z0-9]+) \(.*\))?(?: <unavailable>)?\Z")


class Refused(Exception):
    """The trace cannot vouch for this compilation."""


@dataclass(frozen=True)
class Access:
    """One thing the compiler did to one path.

    `kind` is `read`, `write`, `probe` (asked whether it exists and what it
    is), `link` (read a symbolic link), `listing` (read a directory's names)
    or `exec`. `found` is false when the path did not exist. `resolved` is
    what the kernel opened, when it said, and `target` a link's content.
    """

    kind: str
    path: str
    found: bool
    resolved: str | None = None
    target: str | None = None


@dataclass(frozen=True)
class TraceAvailability:
    tracer: str | None
    reason: str = ""
    broken: bool = False


def availability(*, search=SEARCH):
    """Probe the same compiler tracer, retaining absence versus failure facts."""
    tracer = shutil.which("strace", path=search)
    if tracer is None:
        return TraceAvailability(None, "strace is not installed in the compiler's system search path")
    try:
        probe = subprocess.run([tracer, "-f", "--seccomp-bpf", "-q", "-e", "trace=execve", "-o", "/dev/null",
                                "--", "/bin/true"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                               stderr=subprocess.PIPE, text=True, timeout=30)
    except (OSError, subprocess.SubprocessError) as error:
        return TraceAvailability(None, "compiler tracer probe failed: " + str(error), broken=True)
    detail = " ".join(probe.stderr.split())[:1000]
    if (any(text in detail.lower() for text in ("operation not permitted", "permission denied"))
            and any(text in detail.lower() for text in ("ptrace", "seccomp"))):
        return TraceAvailability(None, "the test environment refuses seccomp/ptrace tracing: " + detail)
    if "seccomp-bpf" in detail and any(text in detail.lower() for text in
                                      ("not supported", "cannot be enabled", "unrecognized option")):
        return TraceAvailability(None, "the installed tracer cannot supply seccomp filtering: " + detail)
    if probe.returncode != 0:
        return TraceAvailability(None, f"compiler tracer probe exited {probe.returncode}: {detail}", broken=True)
    return TraceAvailability(tracer)


def available(*, search=SEARCH):
    """The tracer this host offers, or None: present and allowed to trace."""
    return availability(search=search).tracer


def command(tracer, directory):
    """What runs before the compiler's own command line to observe it.

    Every string as hexadecimal, so no path can be misread; every descriptor
    with the path it names; one file per thread, so no line is split between
    two of them.
    """
    return [tracer, "-f", "--seccomp-bpf", "-q", "-y", "-xx", "-s", "65536", "-e", "signal=none",
            "-e", "trace=" + ",".join(CALLS), "-ff", "-o", os.fspath(Path(directory) / "t"), "--"]


def text(hexadecimal):
    data = bytes.fromhex(hexadecimal.replace("\\x", ""))
    try:
        return data.decode("utf-8", "surrogateescape")
    except UnicodeDecodeError:
        raise Refused("a traced path is not text") from None


def split(arguments):
    """The top-level arguments of one call, as strace printed them."""
    parts, depth, start, quoted = [], 0, 0, False
    for index, character in enumerate(arguments):
        if character == '"':
            quoted = not quoted
        elif quoted:
            continue
        elif character in "[{(<":
            depth += 1
        elif character in "]})>":
            depth -= 1
        elif character == "," and depth == 0:
            parts.append(arguments[start:index].strip())
            start = index + 1
    parts.append(arguments[start:].strip())
    return parts


def path_argument(parts, place, cwd):
    """The absolute path a call's argument names, from the descriptor it is
    relative to when the call takes one."""
    index, directory = place
    if index >= len(parts):
        raise Refused("a traced call is missing its path")
    if parts[index] == "NULL":
        return None  # The call acts on its descriptor alone.
    match = STRING.fullmatch(parts[index])
    if match is None:
        raise Refused("a traced path cannot be read")
    if match.group(2):
        raise Refused("a traced path was cut short")
    path = text(match.group(1))
    if path.startswith("/"):
        return os.path.normpath(path)
    if directory is None:
        base = cwd
    else:
        descriptor = DESCRIPTOR.fullmatch(parts[directory])
        if descriptor is None or descriptor.group(1) is None:
            raise Refused("a traced path is relative to a descriptor that names no path")
        base = text(descriptor.group(1))
    if not path:
        return None  # AT_EMPTY_PATH: the descriptor itself, opened before.
    return os.path.normpath(os.path.join(base, path))


def flags(parts, index):
    return parts[index] if index < len(parts) else ""


def calls(lines, cwd):
    """The accesses of one thread's trace, refusing what no key accounts for."""
    accesses = []
    ended = False
    for raw in lines:
        line = raw.rstrip("\n")
        if not line:
            continue
        if line.startswith("+++ "):
            if not line.startswith("+++ exited with "):
                raise Refused("a traced thread was killed")
            ended = True
            continue
        if line.startswith("--- "):
            continue
        match = LINE.fullmatch(line)
        if match is None:
            raise Refused("a traced call cannot be read")
        call, arguments, result = match.group("call"), match.group("arguments"), match.group("result")
        outcome = RESULT.fullmatch(result)
        if outcome is None:
            raise Refused("a traced result cannot be read")
        if call in HARMLESS:
            continue
        if call in REFUSED:
            raise Refused(REFUSED[call])
        if call in NETWORK:
            raise Refused("it used the network")
        failed = outcome.group("value").startswith("-")
        if outcome.group("value") == "?":
            raise Refused("a traced call ended without a result")
        errno = outcome.group("errno")
        parts = split(arguments)
        if call in ("clone", "clone3"):
            if "CLONE_THREAD" not in arguments:
                raise Refused("it started a child process")
            continue
        if call == "execve":
            accesses.append(Access("exec", path_argument(parts, (0, None), cwd) or "", not failed))
            continue
        if call in ("getdents64", "getdents"):
            descriptor = DESCRIPTOR.fullmatch(parts[0])
            if descriptor is None or descriptor.group(1) is None:
                raise Refused("a directory was listed through a descriptor that names no path")
            accesses.append(Access("listing", text(descriptor.group(1)), True))
            continue
        if call in OPENING:
            path = path_argument(parts, OPENING[call], cwd)
            mode = "O_WRONLY|O_CREAT|O_TRUNC" if call == "creat" else flags(parts, OPENING[call][0] + 1)
            writes = any(flag in mode for flag in WRITE_FLAGS)
            if failed:
                if writes:
                    accesses.append(Access("write", path, False))
                elif errno in ("ENOENT", "ENOTDIR") or (errno in ("ENXIO", "ENODEV")
                                                         and path.startswith("/dev/")):
                    # A device without a driver or a terminal: there is
                    # nothing behind it to read.
                    accesses.append(Access("read", path, False))
                else:
                    raise Refused(f"a traced open failed with {errno}")
                continue
            resolved = text(outcome.group("path")) if outcome.group("path") is not None else None
            accesses.append(Access("write" if writes else "read", path, True, resolved=resolved))
            continue
        if call in PROBING:
            path = path_argument(parts, PROBING[call], cwd)
            if path is None:
                continue
            if failed and errno not in ("ENOENT", "ENOTDIR", "ENODATA"):
                raise Refused(f"a traced probe failed with {errno}")
            accesses.append(Access("probe", path, not failed or errno == "ENODATA"))
            continue
        if call in READLINK:
            path = path_argument(parts, READLINK[call], cwd)
            if path is None:
                continue
            if failed:
                if errno == "EINVAL":
                    accesses.append(Access("probe", path, True))  # There, and no link.
                elif errno in ("ENOENT", "ENOTDIR"):
                    accesses.append(Access("probe", path, False))
                else:
                    raise Refused(f"a traced readlink failed with {errno}")
                continue
            target = STRING.fullmatch(parts[READLINK[call][0] + 1])
            if target is None or target.group(2):
                raise Refused("a traced link's content cannot be read")
            accesses.append(Access("link", path, True, target=text(target.group(1))))
            continue
        if call in WRITING:
            for place in WRITING[call]:
                if (path := path_argument(parts, place, cwd)) is not None:
                    accesses.append(Access("write", path, not failed))
            continue
        raise Refused(f"it made a call the cache does not know: {call}")
    if not ended:
        raise Refused("the trace ended before the compiler did")
    return accesses


def read(directory, *, compiler, cwd):
    """Every access the compiler made, from the trace `command` wrote into
    `directory`. The one program started must be the compiler itself; any
    other start, even a failed one, is a child process."""
    files = sorted(Path(directory).glob("t.*"))
    if not files:
        raise Refused("the tracer wrote nothing")
    accesses = []
    for path in files:
        with path.open(encoding="ascii", errors="strict") as stream:
            try:
                accesses.extend(calls(stream, cwd))
            except UnicodeDecodeError:
                raise Refused("the trace is not text") from None
    started = [access for access in accesses if access.kind == "exec"]
    if len(started) > 1:
        raise Refused("it started a child process")
    if not started or not started[0].found or os.path.realpath(started[0].path) != os.path.realpath(compiler):
        raise Refused("the trace does not begin with the compiler")
    return [access for access in accesses if access.kind != "exec"]


def launched(directory, compiler):
    """Whether the tracer got as far as starting the compiler; when it did
    not, its failure is the tracer's and the compilation runs again untraced."""
    for path in Path(directory).glob("t.*"):
        try:
            with path.open(encoding="ascii", errors="replace") as stream:
                first = stream.readline()
        except OSError:
            continue
        match = LINE.fullmatch(first.rstrip("\n"))
        if match and match.group("call") == "execve" and match.group("result").startswith("0"):
            name = STRING.match(match.group("arguments"))
            if name and os.path.realpath(text(name.group(1))) == os.path.realpath(compiler):
                return True
    return False
