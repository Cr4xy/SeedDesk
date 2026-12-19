"""Guest-only native PipeWire registry observer with no portal or socket fallback, targeting the
stable 0.3 ABI (also used by PipeWire 1.x). Callbacks and hooks must remain owned until context
retirement.
"""
from __future__ import annotations

import ctypes as C
import os
import socket


class Callbacks(C.Structure):
    _fields_ = [("funcs", C.c_void_p), ("data", C.c_void_p)]


class Interface(C.Structure):
    _fields_ = [("type", C.c_char_p), ("version", C.c_uint32), ("cb", Callbacks)]


class Hook(C.Structure):
    _fields_ = [("next", C.c_void_p), ("prev", C.c_void_p),
                ("cb", Callbacks), ("removed", C.c_void_p), ("priv", C.c_void_p)]


class DictItem(C.Structure):
    _fields_ = [("key", C.c_char_p), ("value", C.c_char_p)]


class Dict(C.Structure):
    _fields_ = [("flags", C.c_uint32), ("count", C.c_uint32),
                ("items", C.POINTER(DictItem))]


class Methods(C.Structure):
    _fields_ = [("version", C.c_uint32), ("functions", C.c_void_p * 8)]


class CoreEvents(C.Structure):
    _fields_ = [("version", C.c_uint32), ("functions", C.c_void_p * 9)]


class RegistryEvents(C.Structure):
    _fields_ = [("version", C.c_uint32), ("global_event", C.c_void_p),
                ("global_remove", C.c_void_p)]


def method(obj, slot, result, arguments, *values):
    iface = C.cast(obj, C.POINTER(Interface)).contents
    table = C.cast(iface.cb.funcs, C.POINTER(Methods)).contents
    address = table.functions[slot]
    if not address:
        raise RuntimeError("PipeWire omitted a required public method")
    return C.CFUNCTYPE(result, C.c_void_p, *arguments)(address)(iface.cb.data, *values)


class Registry:
    """Exactly one held FD, complete initial enumeration and core-sync receipts."""

    def __init__(self, descriptor, *, synchronized, failed, changed=None):
        # Ownership of descriptor transfers to connect_fd. The caller retains
        # another descriptor only to observe socket closure, never to read it.
        self.lib = C.CDLL("libpipewire-0.3.so.0", use_errno=True)
        signatures = {
            "pw_init": (None, [C.c_void_p, C.c_void_p]),
            "pw_thread_loop_new": (C.c_void_p, [C.c_char_p, C.c_void_p]),
            "pw_thread_loop_get_loop": (C.c_void_p, [C.c_void_p]),
            "pw_thread_loop_start": (C.c_int, [C.c_void_p]),
            "pw_thread_loop_lock": (None, [C.c_void_p]),
            "pw_thread_loop_unlock": (None, [C.c_void_p]),
            "pw_thread_loop_stop": (None, [C.c_void_p]),
            "pw_thread_loop_destroy": (None, [C.c_void_p]),
            "pw_context_new": (C.c_void_p, [C.c_void_p, C.c_void_p, C.c_size_t]),
            "pw_context_connect_fd": (C.c_void_p, [C.c_void_p, C.c_int, C.c_void_p, C.c_size_t]),
            "pw_context_destroy": (None, [C.c_void_p]),
            "pw_core_disconnect": (C.c_int, [C.c_void_p]),
            "pw_get_library_version": (C.c_char_p, []),
        }
        for name, (result, arguments) in signatures.items():
            function = getattr(self.lib, name)
            function.restype, function.argtypes = result, arguments
        self.lib.pw_init(None, None)
        self.version = self.lib.pw_get_library_version().decode()
        self.nodes = {}
        self.callbacks = []
        self.sequence = 0
        self.loop = self.context = self.core = None
        self.started = False
        self.retiring = False
        self.synchronized, self.failed, self.changed = synchronized, failed, changed
        self.core_hook, self.registry_hook = Hook(), Hook()
        try:
            self.loop = self.lib.pw_thread_loop_new(b"camera-fixture-registry", None)
            if not self.loop:
                raise RuntimeError("native PipeWire loop allocation failed")
            self.context = self.lib.pw_context_new(self.lib.pw_thread_loop_get_loop(self.loop), None, 0)
            if not self.context:
                raise RuntimeError("native PipeWire context allocation failed")
            self.core = self.lib.pw_context_connect_fd(self.context, descriptor, None, 0)
            if not self.core:
                raise RuntimeError("native PipeWire returned-FD connection failed")
            descriptor = None
            self.core_events = CoreEvents()
            self.core_events.version = 0
            self.core_events.functions[1] = self.callback(None, [C.c_void_p, C.c_uint32, C.c_int], self.done)
            self.core_events.functions[3] = self.callback(None, [C.c_void_p, C.c_uint32, C.c_int, C.c_int, C.c_char_p], self.error)
            if method(self.core, 0, C.c_int, [C.c_void_p, C.c_void_p, C.c_void_p],
                      C.byref(self.core_hook), C.byref(self.core_events), None) < 0:
                raise RuntimeError("native core listener failed")
            self.registry = method(self.core, 5, C.c_void_p, [C.c_uint32, C.c_size_t], 3, 0)
            if not self.registry:
                raise RuntimeError("native registry allocation failed")
            self.registry_events = RegistryEvents(0,
                self.callback(None, [C.c_void_p, C.c_uint32, C.c_uint32, C.c_char_p,
                                     C.c_uint32, C.POINTER(Dict)], self.add),
                self.callback(None, [C.c_void_p, C.c_uint32], self.remove))
            if method(self.registry, 0, C.c_int, [C.c_void_p, C.c_void_p, C.c_void_p],
                      C.byref(self.registry_hook), C.byref(self.registry_events), None) < 0:
                raise RuntimeError("native registry listener failed")
            self.sync_locked()
            if self.lib.pw_thread_loop_start(self.loop) < 0:
                raise RuntimeError("native PipeWire loop start failed")
            self.started = True
        except BaseException:
            if descriptor is not None:
                os.close(descriptor)
            self.close()
            raise

    def callback(self, result, arguments, function):
        def guarded(*values):
            if self.retiring:
                return
            try:
                function(*values)
            except Exception as error:
                self.failed("native-observer: " + str(error))
        callback = C.CFUNCTYPE(result, *arguments)(guarded)
        self.callbacks.append(callback)
        return C.cast(callback, C.c_void_p).value

    def sync_locked(self):
        self.sequence += 1
        returned = method(self.core, 2, C.c_int, [C.c_uint32, C.c_int], 0, self.sequence)
        if returned < 0:
            raise RuntimeError("native PipeWire sync was refused")
        self.pending = returned

    def sync(self):
        self.lib.pw_thread_loop_lock(self.loop)
        try:
            self.sync_locked()
        finally:
            self.lib.pw_thread_loop_unlock(self.loop)

    def done(self, _data, identity, sequence):
        if identity == 0 and sequence == self.pending:
            snapshot = tuple(dict(row) for row in self.nodes.values())
            self.synchronized(sequence, snapshot)

    def error(self, _data, identity, sequence, result, message):
        self.failed(f"core-error:{identity}:{sequence}:{result}:{(message or b'').decode(errors='replace')}")

    def add(self, _data, identity, permissions, interface, version, dictionary):
        if interface != b"PipeWire:Interface:Node":
            return
        properties = {}
        if dictionary:
            value = dictionary.contents
            if value.count > 256:
                raise ValueError("native registry properties were truncated")
            for index in range(value.count):
                item = value.items[index]
                if item.key and item.value:
                    properties[item.key.decode()] = item.value.decode()
        self.nodes[identity] = {"id": identity, "serial": int(properties.get("object.serial", "0")),
            "name": properties.get("node.name", ""), "class": properties.get("media.class", ""),
            "role": properties.get("media.role", ""), "permissions": permissions}
        if self.changed:
            self.changed()

    def remove(self, _data, identity):
        self.nodes.pop(identity, None)
        if self.changed:
            self.changed()

    def close(self):
        self.retiring = True
        if self.loop and self.started:
            self.lib.pw_thread_loop_stop(self.loop)
        if self.core:
            self.lib.pw_core_disconnect(self.core)
            self.core = None
        if self.context:
            self.lib.pw_context_destroy(self.context)
            self.context = None
        if self.loop:
            self.lib.pw_thread_loop_destroy(self.loop)
            self.loop = None


def manager_descriptor(runtime):
    """Only graph production uses a guest socket path; consumers receive FDs."""
    connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        connection.connect(runtime + "/pipewire-0")
        return connection.detach()
    finally:
        connection.close()
