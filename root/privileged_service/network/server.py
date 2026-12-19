"""Independent bounded socket service; it never forks or executes programs."""
from __future__ import annotations

import array
import importlib
import os
from pathlib import Path
import socket
import struct
import sys
import threading
import time

from ..core import (APPLIED, FAILED, MUTATION_WAIT_SECONDS, NOT_YOURS,
                    Deadline, Operation, Refused, accept_client, account_uid,
                    activated_listener, dispatch_request, login_scope,
                    peer_credentials, peer_pidfd, prepare_request, receive)
from . import bpf, groups

SOCKET_PATH = "/run/seeddesk-network/control"


def load_operations():
    result = {}
    for name in ("groups", "counters"):
        module = importlib.import_module(f"{__package__}.operations.{name}")
        for operation in module.OPERATIONS:
            if (not isinstance(operation, Operation) or not 20 <= operation.code <= 29
                    or operation.code in result
                    or (operation.prepare is not None and not callable(operation.prepare))
                    or 'stream' in getattr(getattr(operation.handle, '__code__', None), 'co_names', ())):
                raise ValueError("invalid network operation")
            result[operation.code] = operation
    return result


RECOVERY_SECONDS = 30.0


class State:
    def __init__(self, clock=None):
        self.clock = clock or time.monotonic
        self.collector = None
        self.ready = False
        self.published = False
        self.retry_at = 0.0
        self.retry_delay = 1.0
        self.links = {}
        self.scope = None

    def close_links(self):
        for links in self.links.values():
            for link in links:
                os.close(link)
        self.links.clear()

    def attach(self, directory):
        key = groups.identity(directory)
        if key not in self.links:
            if len(self.links) >= groups.MAX_GROUPS:
                raise OSError("application counter group limit reached")
            step = Deadline(MUTATION_WAIT_SECONDS, clock=self.clock)
            step.remaining()
            links = self.collector.attach_group(directory)
            try:
                step.remaining()
            except Refused:
                for link in links:
                    os.close(link)
                raise
            self.links[key] = links

    def recover(self, uid, deadline, lock):
        # Enumeration and provenance opens run outside the mutation lock.
        # A group created after this snapshot attaches to the pending map in
        # create(); the identity table makes overlapping recovery idempotent.
        for directory in groups.created_handles(uid):
            deadline.remaining()
            with lock:
                deadline.remaining()
                if os.fstat(directory).st_nlink:
                    self.attach(directory)

    def initialize(self, uid, deadline, lock):
        """Maintenance-only work. Never borrow a client request's deadline."""
        if self.clock() < self.retry_at:
            return
        try:
            scope = login_scope(uid)
            with lock:
                if self.ready and scope == self.scope:
                    return
                self.ready = False
                if scope != self.scope:
                    self.close_links()
                collector = self.collector
            if collector is None:
                try:
                    loopback = int(Path("/sys/class/net/lo/ifindex").read_text().strip())
                    if not 0 < loopback < 2**31:
                        loopback = 1
                except (OSError, ValueError):
                    loopback = 1
                # Loading programs/maps and reopening bpffs can be slow. No
                # request or shared mutation lock is held during this work.
                collector = bpf.Collector(loopback)
                with lock:
                    self.collector = collector
            with lock:
                self.scope = scope
            if collector.storage:
                self.recover(uid, deadline, lock)
            with lock:
                deadline.remaining()
                if login_scope(uid) != scope:
                    raise Refused(FAILED)
                self.ready = self.published = True
                self.retry_delay = 1.0
                self.retry_at = 0.0
            mode = "per-launch storage" if collector.storage else "machine hash"
            print("SeedDesk fixed network counters use " + mode, flush=True)
            if collector.machine_failure is not None:
                print("Machine network counters unavailable: " + collector.machine_failure, file=sys.stderr)
        except (OSError, ValueError, Refused) as error:
            with lock:
                self.ready = False
                self.close_links()
                # Once clients hold a map, retain its identity across login
                # recovery. The service pidfd still names this incarnation.
                if self.collector is not None and not self.published:
                    self.collector.close()
                    self.collector = None
                self.scope = None
                self.retry_at = self.clock() + self.retry_delay
                self.retry_delay = min(30.0, self.retry_delay * 2)
            print("SeedDesk fixed network counters unavailable: " + str(error), file=sys.stderr)

    def create(self, uid, deadline):
        deadline.remaining()
        handle, serial = groups.create(uid)
        try:
            if self.collector is not None and self.collector.storage:
                parent, directory, _ = groups.validate(handle, uid)
                os.close(parent)
                try:
                    self.attach(directory)
                finally:
                    os.close(directory)
            return APPLIED, struct.pack("<QQ", serial, os.fstat(handle).st_ino), [handle]
        except BaseException:
            try:
                groups.remove(handle, uid)
            finally:
                os.close(handle)
            raise

    def adopt(self, handle, uid, deadline):
        """Count an account-made launch group. Machine-wide counters already
        see it by its cgroup identity; per-launch storage needs an attach."""
        deadline.remaining()
        group = groups.validate_delegated(handle, uid)
        try:
            if self.collector is not None and self.collector.storage:
                self.attach(group)
            return APPLIED, struct.pack("<Q", os.fstat(group).st_ino), []
        finally:
            os.close(group)

    def remove(self, handle, uid):
        identity = groups.identity(handle)
        groups.remove(handle, uid)
        for link in self.links.pop(identity, []):
            os.close(link)
        return APPLIED, b"", []

    def counters(self, uid, deadline):
        login_scope(uid)
        deadline.remaining()
        if self.collector is None or not self.ready:
            raise Refused(FAILED)
        readonly = os.dup(self.collector.readonly)
        try:
            pidfd = os.pidfd_open(os.getpid())
        except BaseException:
            os.close(readonly)
            raise
        return APPLIED, bytes([2 if self.collector.storage else 1]), [readonly, pidfd]


def send(stream, outcome, payload, descriptors, deadline):
    deadline.arm(stream)
    contents = bytes([outcome]) + payload
    rights = [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", descriptors))] if descriptors else []
    sent = stream.sendmsg([contents], rights)
    if sent <= 0:
        raise OSError("network response not delivered")
    if sent < len(contents):
        deadline.arm(stream)
        stream.sendall(contents[sent:])


def answer(stream, uid, credentials, state, lock, slots, deadline, operations):
    dispatch_request(stream, uid, credentials, {20: state}, lock, slots, deadline, operations,
                     send_reply=send, always_lock=True, with_descriptors=True,
                     extra_errors=(struct.error,), gone_errors=(FileNotFoundError,),
                     refusal_log="SeedDesk fixed network request refused",
                     read_request=receive, read_peer_pidfd=peer_pidfd, prepare=prepare_request)


def accept_one(listener, uid, state, lock, slots, stop, operations):
    accept_client(listener, uid, slots, stop, answer,
                  lambda stream, credentials, deadline: (
                      stream, uid, credentials, state, lock, slots, deadline, operations),
                  accept_error="SeedDesk fixed network accept failed",
                  refuse_error="SeedDesk fixed network admission failed",
                  read_credentials=peer_credentials)


def serve():
    uid = account_uid()
    listener = activated_listener(SOCKET_PATH, missing_error="network service requires its packaged socket",
                                  endpoint_error="unexpected network endpoint")
    state, lock, slots, stop = State(), threading.Lock(), threading.BoundedSemaphore(16), threading.Event()

    def maintain():
        while not stop.is_set():
            # Independent of adopted desktop login; SSH builders need the
            # same fixed socket mechanism. This never runs under dispatch.
            state.initialize(uid, Deadline(RECOVERY_SECONDS, clock=state.clock), lock)
            if stop.wait(0.5):
                break
            if not lock.acquire(timeout=0.25):
                continue
            try:
                if state.collector is not None:
                    state.collector.prune()
            except (OSError, ValueError) as error:
                print("SeedDesk network counter cleanup failed: " + str(error), file=sys.stderr)
            finally:
                lock.release()

    threading.Thread(target=maintain, name="network-counters", daemon=True).start()
    operations = load_operations()
    while not stop.is_set():
        accept_one(listener, uid, state, lock, slots, stop, operations)
