#!/usr/bin/env python3
"""Freeze SeedDesk release binaries before the VM harness can run."""

from __future__ import annotations

import argparse
import array
import os
import signal
import socket
import stat
import struct
import sys
import traceback
from pathlib import Path


PROTOCOL_MAGIC = b"seeddesk-artifact-handoff-v1"
# Protocol probe for gates that built no runtime to hand over: an unaware server sends no
# `DEFERRED_RESPONSE`, failing the gate rather than letting it pass without an expected runtime.
DEFERRED_REQUEST = b"deferred"
DEFERRED_RESPONSE = b"deferred\n"
MAX_REQUEST_BYTES = 256
# Sanity bound against copying a runaway file, matching MAX_GENERATION_ARTIFACT_BYTES
# and MAX_APP_ARTIFACT_BYTES; copies stream through a fixed 64 KiB buffer.
MAX_ARTIFACT_BYTES = 16 * 1024 * 1024 * 1024
SERVER_CREDENTIAL_ENV = "SEEDDESK_ARTIFACT_HANDOFF_SERVER_CREDENTIAL"


def socket_address(value: str) -> str:
    if value.startswith("@"):
        return "\0" + value[1:]
    return value


def receive_bounded(connection: socket.socket) -> bytes:
    request = bytearray()
    while len(request) <= MAX_REQUEST_BYTES:
        block = connection.recv(min(4096, MAX_REQUEST_BYTES + 1 - len(request)))
        if not block:
            return bytes(request)
        request.extend(block)
    raise RuntimeError("artifact handoff request exceeds its size limit")


def open_directory_nofollow(path: Path) -> int:
    if not path.is_absolute() or path == Path("/"):
        raise RuntimeError(
            f"artifact handoff directory {path} must be absolute and non-root"
        )
    flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0)
    flags |= getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open("/", flags)
    try:
        for component in path.parts[1:]:
            if component in ("", ".", ".."):
                raise RuntimeError(f"artifact handoff directory {path} is not normalized")
            child = os.open(component, flags, dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
        return descriptor
    except Exception:
        os.close(descriptor)
        raise


def copy_artifact(
    source_directory_fd: int,
    destination_directory_fd: int,
    source_directory: Path,
    name: str,
) -> None:
    source = source_directory / name
    input_flags = os.O_RDONLY | os.O_NONBLOCK
    input_flags |= getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    source_fd = os.open(name, input_flags, dir_fd=source_directory_fd)
    destination_fd: int | None = None
    try:
        metadata = os.fstat(source_fd)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o111 == 0:
            raise RuntimeError(f"release artifact {source} is not an executable regular file")
        if metadata.st_size > MAX_ARTIFACT_BYTES:
            raise RuntimeError(f"release artifact {source} exceeds {MAX_ARTIFACT_BYTES} bytes")

        output_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        output_flags |= getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
        destination_fd = os.open(
            name, output_flags, 0o555, dir_fd=destination_directory_fd
        )
        copied = 0
        while True:
            block = os.read(source_fd, 64 * 1024)
            if not block:
                break
            copied += len(block)
            if copied > MAX_ARTIFACT_BYTES:
                raise RuntimeError(f"release artifact {source} grew beyond {MAX_ARTIFACT_BYTES} bytes")
            view = memoryview(block)
            while view:
                written = os.write(destination_fd, view)
                view = view[written:]
        os.fchmod(destination_fd, 0o555)
        os.fsync(destination_fd)
    finally:
        if destination_fd is not None:
            os.close(destination_fd)
        os.close(source_fd)


def release_artifacts(directory_fd: int) -> tuple[str, ...]:
    artifacts: list[str] = []
    for name in os.listdir(directory_fd):
        metadata = os.stat(name, dir_fd=directory_fd, follow_symlinks=False)
        if stat.S_ISREG(metadata.st_mode) and metadata.st_mode & 0o111:
            artifacts.append(name)
    if not artifacts:
        raise RuntimeError("release output contains no executable artifacts")
    return tuple(sorted(artifacts))


def freeze_release(source_directory: Path, destination_directory: Path) -> None:
    source_directory_fd = open_directory_nofollow(source_directory)
    destination_directory_fd = open_directory_nofollow(destination_directory)
    try:
        if os.listdir(destination_directory_fd):
            raise RuntimeError("artifact quarantine must start empty")
        for artifact in release_artifacts(source_directory_fd):
            copy_artifact(
                source_directory_fd,
                destination_directory_fd,
                source_directory,
                artifact,
            )
        os.fsync(destination_directory_fd)
    finally:
        os.close(destination_directory_fd)
        os.close(source_directory_fd)


def peer_uid(connection: socket.socket) -> int:
    credentials = connection.getsockopt(
        socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")
    )
    _pid, uid, _gid = struct.unpack("3i", credentials)
    return uid


def mark_ready(path: Path) -> None:
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    flags |= getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags, 0o600)
    os.close(descriptor)


def serve(args: argparse.Namespace) -> None:
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.settimeout(60 * 60)
    listener.bind(socket_address(args.socket))
    listener.listen(1)
    if args.ready_file is not None:
        mark_ready(args.ready_file)
    # Said on a descriptor the launcher reads, so its wait ends the moment
    # this listens, or the moment this ends without listening.
    ready_fd = getattr(args, "ready_fd", None)
    if ready_fd is not None:
        with os.fdopen(ready_fd, "w", encoding="ascii") as ready:
            ready.write("ready\n")
    try:
        while True:
            connection, _ = listener.accept()
            with connection:
                connection.settimeout(120)
                if peer_uid(connection) != args.expected_uid:
                    continue
                expected = PROTOCOL_MAGIC + b" " + args.credential.encode("ascii") + b"\n"
                if receive_bounded(connection) != expected:
                    continue
                try:
                    freeze_release(args.source_directory, args.destination_directory)
                except Exception:
                    # Flush the server's error before closing the peer socket so
                    # the launcher's failure cleanup cannot kill the server
                    # before its diagnosis reaches stderr.
                    traceback.print_exc(file=sys.stderr)
                    sys.stderr.flush()
                    raise
                connection.sendall(b"ok\n")
                return
    finally:
        listener.close()


def request(args: argparse.Namespace) -> None:
    connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    connection.settimeout(120)
    with connection:
        connection.connect(socket_address(args.socket))
        if getattr(args, "deferred", False):
            connection.sendall(
                PROTOCOL_MAGIC + b" " + args.credential.encode("ascii") + b" " + DEFERRED_REQUEST + b"\n"
            )
            connection.shutdown(socket.SHUT_WR)
            if receive_bounded(connection) != DEFERRED_RESPONSE:
                raise RuntimeError("trusted artifact handoff did not acknowledge the deferred runtime")
            return
        connection.sendall(
            PROTOCOL_MAGIC + b" " + args.credential.encode("ascii") + b"\n"
        )
        connection.shutdown(socket.SHUT_WR)
        response, ancillary, _flags, _address = connection.recvmsg(
            MAX_REQUEST_BYTES,
            socket.CMSG_SPACE(struct.calcsize("i")),
            getattr(socket, "MSG_CMSG_CLOEXEC", 0),
        )
        descriptors = array.array("i")
        for level, kind, data in ancillary:
            if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
                descriptors.frombytes(data[: len(data) - (len(data) % descriptors.itemsize)])
        if descriptors:
            if response != b"bundle\n" or len(descriptors) != 1:
                for descriptor in descriptors:
                    os.close(descriptor)
                raise RuntimeError("trusted artifact handoff returned an invalid descriptor set")
            ready_read, ready_write = os.pipe2(getattr(os, "O_CLOEXEC", 0))
            keeper = os.fork()
            if keeper == 0:
                try:
                    os.close(ready_read)
                    connection.close()
                    os.setsid()
                    null = os.open("/dev/null", os.O_RDWR)
                    for standard in (0, 1, 2):
                        os.dup2(null, standard)
                    if null > 2:
                        os.close(null)
                    os.write(ready_write, b"1")
                    os.close(ready_write)
                    while True:
                        signal.pause()
                finally:
                    os._exit(1)
            os.close(ready_write)
            if os.read(ready_read, 1) != b"1":
                raise RuntimeError("sealed artifact keeper did not start")
            os.close(ready_read)
            print("bundle-v2")
            for descriptor in descriptors:
                print(f"/proc/{keeper}/fd/{descriptor}")
                os.close(descriptor)
            return
        response += receive_bounded(connection)
        if response != b"ok\n":
            raise RuntimeError("trusted artifact handoff did not acknowledge the snapshot")


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser()
    commands = result.add_subparsers(dest="command", required=True)

    server = commands.add_parser("server")
    server.add_argument("--socket", required=True)
    server_credentials = server.add_mutually_exclusive_group(required=True)
    server_credentials.add_argument("--credential")
    server_credentials.add_argument("--credential-environment", action="store_true")
    server.add_argument("--expected-uid", required=True, type=int)
    server.add_argument("--source-directory", required=True, type=Path)
    server.add_argument("--destination-directory", required=True, type=Path)
    server.add_argument("--ready-file", type=Path)
    server.add_argument("--ready-fd", type=int)
    server.set_defaults(function=serve)

    client = commands.add_parser("client")
    client.add_argument("--socket", required=True)
    client_credentials = client.add_mutually_exclusive_group(required=True)
    client_credentials.add_argument("--credential")
    client_credentials.add_argument("--credential-stdin", action="store_true")
    client.add_argument("--deferred", action="store_true",
                        help="say that the gate built no runtime to freeze, instead of asking for a freeze")
    client.set_defaults(function=request)
    return result


def main() -> None:
    args = parser().parse_args()
    if getattr(args, "credential_environment", False):
        args.credential = os.environ.pop(SERVER_CREDENTIAL_ENV, "")
    elif getattr(args, "credential_stdin", False):
        args.credential = sys.stdin.readline().rstrip("\n")
    if not args.credential or not args.credential.isascii():
        raise RuntimeError("artifact handoff credential must be nonempty ASCII")
    args.function(args)


if __name__ == "__main__":
    main()
