#!/usr/bin/python3
"""
Private-bus logind/UPower oracle (never touches system bus); retains inhibitor pipe read ends to
record EOF across the broker boundary.
Uses `GLib.MAXINT` (GDBus's no-timeout, since `-1` defaults to 25s) because the host bounds oracle
start/acks and retires it.
"""
import json
import os
from pathlib import Path
import select
import sys
import time

from gi.repository import Gio, GLib


XML = """<node>
<interface name="org.freedesktop.login1.Manager">
 <method name="CanSuspend"><arg type="s" direction="out"/></method>
 <method name="SuspendWithFlags"><arg type="t" direction="in"/></method>
 <method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="h" direction="out"/></method>
 <method name="ListInhibitors"><arg type="a(ssssuu)" direction="out"/></method>
 <signal name="PrepareForSleep"><arg type="b"/></signal>
</interface>
<interface name="org.freedesktop.UPower">
 <method name="GetCriticalAction"><arg type="s" direction="out"/></method>
</interface>
<interface name="org.freedesktop.DBus.Properties">
 <method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
</interface>
</node>"""


def registered_connection(address, timeout_msec):
    """
    Connect and send `Hello` bounded by `timeout_msec` (avoids `MESSAGE_BUS_CONNECTION`'s 25s
    default; has no signal subscription, fine for an oracle).
    Inlined from `guest_bus.registered_connection` because this fixture is copied whole into the
    guest.
    """
    bus = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT, None, None)
    name, = bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", None,
                          GLib.VariantType.new("(s)"), Gio.DBusCallFlags.NONE, timeout_msec, None).unpack()
    return bus, name


def _publish_whole(path, data, encoding="utf-8"):
    """Atomic rename replacement (inlined from `scripts/atomic_file.py` since `scripts/` is absent
    in the guest) so polling readers never see partial writes.
    """
    path = Path(path)
    staged = path.with_name(f".{path.name}.{os.urandom(6).hex()}.partial")
    with open(staged, "xb") as stream:
        stream.write(data.encode(encoding) if isinstance(data, str) else data)
    os.replace(staged, path)


class Fixture:
    def __init__(self, root, allocation):
        self.root = root
        self.allocation = allocation
        self.control = {}
        self.events = []
        self.holds = {}
        self.sequence = 0
        self.preparing = False
        self.command = 0
        self.pending_suspend = None
        # Unique name and outcome of last `ListInhibitors` caller (matching names before/after prove
        # the caller kept its connection).
        # Stored top-level because the event list retains only the newest entries.
        self.inventory = None
        self.connection, _ = registered_connection(f"unix:path={root}/bus", GLib.MAXINT)
        node = Gio.DBusNodeInfo.new_for_xml(XML)
        for path in ("/org/freedesktop/login1", "/org/freedesktop/UPower",
                     "/org/freedesktop/UPower/devices/DisplayDevice"):
            for interface in node.interfaces:
                self.connection.register_object(path, interface, self.call, None, None)
        for name in ("org.freedesktop.login1", "org.freedesktop.UPower"):
            self.connection.call_sync(
                "org.freedesktop.DBus", "/org/freedesktop/DBus",
                "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", (name, 0)),
                GLib.VariantType.new("(u)"), Gio.DBusCallFlags.NONE, GLib.MAXINT, None,
            )
        self.record("ready")
        GLib.timeout_add(25, self.poll)

    def record(self, event, **fields):
        self.events.append({"event": event, "command": self.command,
                            "time_ns": time.time_ns(), **fields})
        self.events = self.events[-256:]
        self.publish()

    def publish(self):
        snapshot = self.root / "state.new"
        held = [{"serial": serial, "what": what, "mode": mode}
                for serial, what, mode in self.holds.values()]
        _publish_whole(snapshot, json.dumps({"allocation": self.allocation, "command": self.command,
                                        "events": self.events, "preparing": self.preparing,
                                        "held": held, "inventory": self.inventory}))
        snapshot.replace(self.root / "state.json")

    def prepare(self, value):
        self.preparing = value
        self.connection.emit_signal(None, "/org/freedesktop/login1",
                                    "org.freedesktop.login1.Manager", "PrepareForSleep",
                                    GLib.Variant("(b)", (value,)))
        self.record("prepare" if value else "resume")

    def call(self, connection, sender, path, interface, method, arguments, invocation):
        args = arguments.unpack()
        if method == "CanSuspend":
            invocation.return_value(GLib.Variant("(s)", (self.control.get("can_suspend", "yes"),)))
        elif method == "SuspendWithFlags":
            self.record("suspend", flags=args[0])
            if args[0] != 1 or self.control.get("refuse_suspend", False):
                invocation.return_dbus_error("org.freedesktop.login1.BlockedByInhibitorLock", "Fixture refused sleep")
            else:
                self.prepare(True)
                if self.control.get("defer_suspend_reply", False):
                    self.pending_suspend = invocation
                else:
                    invocation.return_value(GLib.Variant("()", ()))
        elif method == "Inhibit":
            what, who, why, mode = args
            if self.control.get("refuse_delay", False) and mode == "delay":
                invocation.return_dbus_error("org.freedesktop.DBus.Error.AccessDenied", "Fixture refused delay")
                return
            read, write = os.pipe2(os.O_CLOEXEC | os.O_NONBLOCK)
            self.sequence += 1
            self.holds[read] = (self.sequence, what, mode)
            descriptors = Gio.UnixFDList.new()
            index = descriptors.append(write)
            os.close(write)
            # The reply lets another process publish possession of this FD.
            # Commit its observation first, so that possession also proves
            # the acquiring event is visible in the fixture's snapshot.
            self.record("inhibit", serial=self.sequence, what=what, mode=mode)
            invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (index,)), descriptors)
        elif method == "ListInhibitors":
            # Rows belong to the fixture's own account unless the control
            # names another; a reason of the given size makes the reply larger
            # than a reader accepts.
            uid = self.control.get("inhibitor_uid", os.geteuid())
            why = "x" * self.control.get("inhibitor_reason_bytes", 0) or "Fixture"
            failing = self.control.get("inhibitors_error", False)
            self.inventory = {"caller": sender, "answer": "error" if failing else "rows"}
            self.publish()
            if failing:
                invocation.return_dbus_error("org.freedesktop.DBus.Error.Failed", "Fixture inventory unavailable")
                return
            rows = []
            for purpose in self.control.get("inhibitors", []):
                rows.append((purpose, "Other desktop", why, "block", uid, 987654))
            invocation.return_value(GLib.Variant("(a(ssssuu))", (rows,)))
        elif method == "GetCriticalAction":
            invocation.return_value(GLib.Variant("(s)", (self.control.get("critical_action", "PowerOff"),)))
        elif method == "GetAll":
            values = {}
            if args[0] == "org.freedesktop.login1.Manager":
                values = {"LidClosed": GLib.Variant("b", self.control.get("lid_closed", False)),
                          "Docked": GLib.Variant("b", self.control.get("docked", False)),
                          "PreparingForSleep": GLib.Variant("b", self.preparing)}
            elif args[0] == "org.freedesktop.UPower":
                values = {"OnBattery": GLib.Variant("b", self.control.get("on_battery", True))}
            elif args[0] == "org.freedesktop.UPower.Device":
                values = {"IsPresent": GLib.Variant("b", True),
                          "Percentage": GLib.Variant("d", self.control.get("percentage", 75.0)),
                          "WarningLevel": GLib.Variant("u", self.control.get("warning", 1)),
                          "State": GLib.Variant("u", 2 if self.control.get("on_battery", True) else 1)}
            invocation.return_value(GLib.Variant("(a{sv})", (values,)))
        else:
            invocation.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", "Unknown fixture method")

    def poll(self):
        # Before a command is acknowledged, so the acknowledgement also says
        # which descriptors had ended before it.
        self.record_released()
        try:
            control = json.loads((self.root / "control.json").read_text())
        except (FileNotFoundError, ValueError):
            control = self.control
        if (type(control) is not dict or control.get("allocation") != self.allocation
                or type(control.get("ordinal")) is not int or control["ordinal"] <= self.command):
            control = self.control
        else:
            self.control = control
            self.command = control["ordinal"]
            # Ahead of the PropertiesChanged below, so a reading it asks for
            # proves the receiver already handled this signal.
            oversized = control.get("addressed_signal_bytes", 0)
            if oversized and self.inventory is not None:
                self.connection.emit_signal(self.inventory["caller"], "/org/freedesktop/login1",
                                            "org.freedesktop.login1.Manager", "Oversized",
                                            GLib.Variant("(s)", ("x" * oversized,)))
            for path, interface in (("/org/freedesktop/login1", "org.freedesktop.login1.Manager"),
                                    ("/org/freedesktop/UPower", "org.freedesktop.UPower")):
                self.connection.emit_signal(None, path, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                                            GLib.Variant("(sa{sv}as)", (interface, {}, [])))
            command = control.get("command")
            if command == "prepare-external":
                self.prepare(True)
            elif command == "resume-external":
                self.prepare(False)
                if self.pending_suspend is not None:
                    if self.control.get("fail_deferred_suspend", False):
                        self.pending_suspend.return_dbus_error("org.freedesktop.login1.SleepFailed", "Fixture sleep failed")
                    else:
                        self.pending_suspend.return_value(GLib.Variant("()", ()))
                    self.pending_suspend = None
            elif command == "restart-login":
                for method, signature, values in (("ReleaseName", "(s)", ("org.freedesktop.login1",)),
                                                  ("RequestName", "(su)", ("org.freedesktop.login1", 0))):
                    self.connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
                                              "org.freedesktop.DBus", method, GLib.Variant(signature, values),
                                              GLib.VariantType.new("(u)"), Gio.DBusCallFlags.NONE, GLib.MAXINT,
                                              None)
                self.record("restarted")
            self.record("acknowledged")
        self.record_released()
        return True

    def record_released(self):
        if self.holds:
            readable, _, _ = select.select(list(self.holds), [], [], 0)
            for descriptor in readable:
                if os.read(descriptor, 1) == b"":
                    serial, what, mode = self.holds.pop(descriptor)
                    os.close(descriptor)
                    self.record("released", serial=serial, what=what, mode=mode)


if __name__ == "__main__":
    Fixture(Path(sys.argv[1]).resolve(), sys.argv[2])
    GLib.MainLoop().run()
