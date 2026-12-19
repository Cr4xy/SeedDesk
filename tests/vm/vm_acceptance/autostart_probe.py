"""Installed autostart witnesses (copied unchanged to guest) and host's strict receipt decoder; env
probe uses real Wayland/XCB libs. Exports D-Bus objects before owning its name and records only
calls consumed by its actual D-Bus callback.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile

SERVICE = "a.seeddesk.AutostartFixture"
OBJECT = "/a/seeddesk/AutostartFixture"
MAX_RECEIPT = 32768


def birth(pid):
    text = Path(f"/proc/{pid}/stat").read_text()
    return {"pid": pid, "start_ticks": int(text.rsplit(")", 1)[1].split()[19])}


def valid_birth(value):
    return (type(value) is dict and set(value) == {"pid", "start_ticks"}
            and all(type(value[key]) is int and value[key] > 0 for key in value))


def validate_receipt(value, allocation, role, phase, *, expected_birth=None):
    if (type(value) is not dict or len(json.dumps(value).encode()) > MAX_RECEIPT
            or type(value.get("schema")) is not int or value["schema"] != 1
            or value.get("allocation") != allocation or value.get("role") != role
            or value.get("phase") != phase or not valid_birth(value.get("birth"))
            or expected_birth is not None and value["birth"] != expected_birth):
        raise ValueError("autostart receipt does not belong to the original operation")
    return value


def validate_environment(value, allocation, root, uid):
    validate_receipt(value, allocation, "environment", "complete")
    environment = value.get("environment")
    if (type(environment) is not dict or not all(type(key) is str and type(item) is str for key, item in environment.items())
            or environment.get("XDG_CURRENT_DESKTOP") != "SeedDesk"
            or environment.get("HOME") != "/home/seedtest"
            or not environment.get("WAYLAND_DISPLAY") or environment.get("DISPLAY") != ":0"
            or not environment.get("DBUS_SESSION_BUS_ADDRESS", "").startswith(f"unix:path=/run/user/{uid}/")
            or "XDG_ACTIVATION_TOKEN" in environment or "DESKTOP_STARTUP_ID" in environment
            or value.get("directory") != root
            or type(value.get("wayland_roundtrip")) is not int or value["wayland_roundtrip"] < 0
            or type(value.get("xcb_reply_sequence")) is not int or value["xcb_reply_sequence"] <= 0
            or type(value.get("bus_guid")) is not str or not value["bus_guid"]
            or type(value.get("bus_unique_name")) is not str or not value["bus_unique_name"].startswith(":")):
        raise ValueError("startup did not complete its own graphical/private-bus connections")
    return value


def validate_ready(value, allocation, role):
    validate_receipt(value, allocation, role, "ready")
    if (value.get("exported") is not True or value.get("name_owned") is not True
            or type(value.get("bus_address")) is not str or not value["bus_address"].startswith("unix:path=/")
            or type(value.get("bus_guid")) is not str or not value["bus_guid"]
            or type(value.get("bus_unique_name")) is not str or not value["bus_unique_name"].startswith(":")):
        raise ValueError("the original application has not exported and acquired its bus name")
    return value


def validate_snapshot(value, allocation, role, original, barrier, uid):
    validate_ready(original, allocation, role)
    validate_receipt(value, allocation, role, "snapshot", expected_birth=original["birth"])
    if (value.get("barrier") != barrier or value.get("bus_address") != original.get("bus_address")
            or value.get("bus_guid") != original.get("bus_guid")
            or value.get("bus_unique_name") != original.get("bus_unique_name")
            or type(value.get("pending")) is not int or value["pending"] != 0 or value.get("exported") is not True
            or value.get("name_owned") is not True or type(value.get("calls")) is not list):
        raise ValueError("the original autostart service has not completed its observation barrier")
    expected = 1 if role == "primary" else 0
    if len(value["calls"]) != expected:
        raise ValueError("autostart activated the companion or repeated its original call")
    if role == "primary":
        call = value["calls"][0]
        if (not value["bus_address"].startswith(f"unix:path=/run/user/{uid}/")
                or type(call) is not dict or call.get("member") != "Activate"
                or call.get("path") != OBJECT or call.get("interface") != "org.freedesktop.Application"
                or call.get("empty_arguments") is not True
                or type(call.get("serial")) is not int or call["serial"] <= 0
                or type(call.get("sender")) is not str or not call["sender"].startswith(":")
                or not valid_birth(call.get("sender_birth"))):
            raise ValueError("the primary service did not consume the original clean activation")
    return value


def publish(root, name, value):
    encoded = json.dumps(value, separators=(",", ":"))
    if len(encoded.encode()) > MAX_RECEIPT:
        raise ValueError("autostart receipt exceeds its bound")
    with tempfile.NamedTemporaryFile(mode="w", dir=root, delete=False) as staged:
        staged.write(encoded)
    try:
        if name.endswith(".birth"):
            # An allocation starts each role once. A second start must fail,
            # never replace the first process identity used for retirement.
            os.link(staged.name, root / (name + ".json"))
        else:
            os.replace(staged.name, root / (name + ".json"))
    finally:
        Path(staged.name).unlink(missing_ok=True)


def bus_connection(address):
    """Connect to address and return its unique name. Uses AUTHENTICATION_CLIENT and calls Hello
    without timeout because MESSAGE_BUS_CONNECTION hardcodes GDBus's 25s default (mirrors
    guest_bus.registered_connection since this file is copied standalone into the guest).
    """
    from gi.repository import Gio, GLib
    bus = Gio.DBusConnection.new_for_address_sync(
        address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT, None, None)
    name, = bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", None,
                          GLib.VariantType.new("(s)"), Gio.DBusCallFlags.NONE, GLib.MAXINT, None).unpack()
    return bus, name


def bus_call(bus, member, parameters=None):
    from gi.repository import Gio, GLib
    # G_MAXINT is Gio's documented no-timeout sentinel. The fixture owner
    # bounds and retires this process; -1 would silently add Gio's default.
    # https://docs.gtk.org/gio/method.DBusConnection.call_sync.html
    return bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
                         "org.freedesktop.DBus", member, parameters, None,
                         Gio.DBusCallFlags.NO_AUTO_START, GLib.MAXINT, None).unpack()[0]


def environment_probe(root, identity):
    import ctypes as c
    wayland = c.CDLL("libwayland-client.so.0")
    wayland.wl_display_connect.argtypes = [c.c_char_p]
    wayland.wl_display_connect.restype = c.c_void_p
    wayland.wl_display_roundtrip.argtypes = [c.c_void_p]
    wayland.wl_display_roundtrip.restype = c.c_int
    wayland.wl_display_disconnect.argtypes = [c.c_void_p]
    wayland.wl_display_disconnect.restype = None
    display = wayland.wl_display_connect(None)
    if not display:
        raise RuntimeError("startup cannot connect to its Wayland display")
    try:
        roundtrip = wayland.wl_display_roundtrip(display)
        if roundtrip < 0:
            raise RuntimeError("startup Wayland roundtrip failed")
    finally:
        wayland.wl_display_disconnect(display)

    class Cookie(c.Structure):
        _fields_ = [("sequence", c.c_uint)]

    xcb = c.CDLL("libxcb.so.1")
    xcb.xcb_connect.argtypes = [c.c_char_p, c.POINTER(c.c_int)]
    xcb.xcb_connect.restype = c.c_void_p
    xcb.xcb_connection_has_error.argtypes = [c.c_void_p]
    xcb.xcb_get_input_focus.argtypes = [c.c_void_p]
    xcb.xcb_get_input_focus.restype = Cookie
    xcb.xcb_get_input_focus_reply.argtypes = [c.c_void_p, Cookie, c.POINTER(c.c_void_p)]
    xcb.xcb_get_input_focus_reply.restype = c.c_void_p
    xcb.xcb_disconnect.argtypes = [c.c_void_p]
    xcb.xcb_disconnect.restype = None
    libc = c.CDLL(None)
    libc.free.argtypes = [c.c_void_p]
    libc.free.restype = None
    connection = xcb.xcb_connect(None, None)
    try:
        if not connection or xcb.xcb_connection_has_error(connection):
            raise RuntimeError("startup cannot connect to its private X server")
        cookie = xcb.xcb_get_input_focus(connection)
        error = c.c_void_p()
        reply = xcb.xcb_get_input_focus_reply(connection, cookie, c.byref(error))
        try:
            if not reply or error.value:
                raise RuntimeError("startup private X server did not answer")
        finally:
            libc.free(reply)
            libc.free(error)
    finally:
        if connection:
            xcb.xcb_disconnect(connection)
    bus, unique_name = bus_connection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
    fields = ("HOME", "XDG_CURRENT_DESKTOP", "WAYLAND_DISPLAY", "DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
              "XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID")
    value = {**identity, "phase": "complete", "environment": {key: os.environ[key] for key in fields if key in os.environ},
             "directory": os.getcwd(), "wayland_roundtrip": roundtrip, "xcb_reply_sequence": cookie.sequence,
             "bus_guid": bus_call(bus, "GetId"), "bus_unique_name": unique_name}
    publish(root, "environment.complete", value)
    bus.close_sync(None)


def application(root, identity):
    from gi.repository import Gio, GLib
    address = os.environ["DBUS_SESSION_BUS_ADDRESS"]
    bus, unique_name = bus_connection(address)
    loop = GLib.MainLoop()
    state = {**identity, "bus_address": address, "bus_guid": bus_call(bus, "GetId"),
             "bus_unique_name": unique_name, "calls": [], "pending": 0,
             "exported": False, "name_owned": False}
    errors = []

    def failed(error):
        errors.append(error)
        publish(root, identity["role"] + ".failed", {**identity, "phase": "failed", "error": str(error)[:1024]})
        loop.quit()

    def invoked(connection, sender, path, interface, method, parameters, invocation):
        try:
            if interface == SERVICE and method == "Snapshot":
                barrier, = parameters.unpack()
                value = {**state, "phase": "snapshot", "barrier": barrier}
                invocation.return_value(GLib.Variant("(s)", (json.dumps(value),)))
                return
            if interface != "org.freedesktop.Application" or method != "Activate":
                raise RuntimeError("unexpected autostart method")
            state["pending"] += 1
            call = {"sender": sender, "serial": invocation.get_message().get_serial(), "path": path,
                    "interface": interface, "member": method, "empty_arguments": parameters.unpack() == ({},)}

            def caller_received(connection, result, _data):
                try:
                    pid, = connection.call_finish(result).unpack()
                    call["sender_birth"] = birth(pid)
                    state["calls"].append(call)
                    state["pending"] -= 1
                    invocation.return_value(None)
                    publish(root, identity["role"] + ".activation", {**state, "phase": "activation"})
                except Exception as error:
                    failed(error)

            bus.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                     "GetConnectionUnixProcessID", GLib.Variant("(s)", (sender,)), None,
                     Gio.DBusCallFlags.NO_AUTO_START, GLib.MAXINT, None, caller_received, None)
        except Exception as error:
            failed(error)

    info = Gio.DBusNodeInfo.new_for_xml('''<node>
<interface name="org.freedesktop.Application"><method name="Activate"><arg type="a{sv}" direction="in"/></method></interface>
<interface name="a.seeddesk.AutostartFixture"><method name="Snapshot"><arg type="s" direction="in"/><arg type="s" direction="out"/></method></interface>
</node>''')
    registrations = [bus.register_object(OBJECT, interface, invoked, None, None) for interface in info.interfaces]
    if not all(registrations):
        raise RuntimeError("could not export the autostart application")
    state["exported"] = True

    def acquired(connection, result, _data):
        try:
            if connection.call_finish(result).unpack() != (1,):
                raise RuntimeError("another service already owns the autostart name")
            state["name_owned"] = True
            publish(root, identity["role"] + ".ready", {**state, "phase": "ready"})
        except Exception as error:
            failed(error)

    # Owning the name releases queued Activate calls. Both objects are exported
    # first; the successful RequestName reply, not spawn, publishes readiness.
    bus.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
             GLib.Variant("(su)", (SERVICE, 4)), None, Gio.DBusCallFlags.NO_AUTO_START, GLib.MAXINT, None, acquired, None)
    loop.run()
    bus.close_sync(None)
    if errors:
        raise errors[0]


def snapshot(address, barrier):
    from gi.repository import Gio, GLib
    bus, _ = bus_connection(address)
    name = bus_call(bus, "GetNameOwner", GLib.Variant("(s)", (SERVICE,)))
    encoded, = bus.call_sync(name, OBJECT, SERVICE, "Snapshot", GLib.Variant("(s)", (barrier,)), None,
                            Gio.DBusCallFlags.NO_AUTO_START, GLib.MAXINT, None).unpack()
    if len(encoded.encode()) > MAX_RECEIPT:
        raise RuntimeError("autostart snapshot exceeds its bound")
    value = json.loads(encoded)
    pid = bus_call(bus, "GetConnectionUnixProcessID", GLib.Variant("(s)", (name,)))
    if value.get("birth") != birth(pid) or value.get("bus_unique_name") != name:
        raise RuntimeError("autostart snapshot came from another process")
    bus.close_sync(None)
    return value


def read_receipt(path):
    try:
        with open(path, "rb") as stream:
            data = stream.read(MAX_RECEIPT + 1)
    except FileNotFoundError:
        return None
    if len(data) > MAX_RECEIPT:
        raise ValueError("autostart receipt exceeds its bound")
    return json.loads(data)


def remaining_births(root, allocation):
    remaining = []
    for role in ("environment", "primary", "companion"):
        value = read_receipt(root / (role + ".birth.json"))
        if value is None:
            continue
        validate_receipt(value, allocation, role, "born")
        try:
            current = birth(value["birth"]["pid"])
        except (FileNotFoundError, ProcessLookupError):
            continue
        # A zombie remains present until its owning parent has reaped it.
        # Permission, malformed proc records and I/O failure are not absence.
        if current == value["birth"]:
            remaining.append(current)
    return remaining


def main():
    if sys.argv[1] == "read":
        print(json.dumps(read_receipt(sys.argv[2])), flush=True)
        return
    if sys.argv[1] == "remaining":
        print(json.dumps(remaining_births(Path(sys.argv[2]), sys.argv[3])), flush=True)
        return
    if sys.argv[1] == "snapshot":
        print(json.dumps(snapshot(sys.argv[2], sys.argv[3])), flush=True)
        return
    role, directory, allocation = sys.argv[1:]
    if role not in {"environment", "primary", "companion"}:
        raise ValueError("invalid autostart probe role")
    root = Path(directory)
    identity = {"schema": 1, "allocation": allocation, "role": role, "birth": birth(os.getpid())}
    publish(root, role + ".birth", {**identity, "phase": "born"})
    try:
        if role == "environment":
            environment_probe(root, identity)
        else:
            application(root, identity)
    except Exception as error:
        publish(root, role + ".failed", {**identity, "phase": "failed", "error": str(error)[:1024]})
        raise


if __name__ == "__main__":
    main()
