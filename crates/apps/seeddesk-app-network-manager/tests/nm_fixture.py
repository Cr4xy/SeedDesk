#!/usr/bin/env python3
"""Private-bus NetworkManager contract fixture; never connects to host bus/device. Validates and
normalizes actual D-Bus profiles via libnm while returning deterministic auth replies (no EAP or
physical-radio simulation).
"""
import signal
import time
from pathlib import Path
import subprocess
import sys
import gi

gi.require_version("NM", "1.0")
from gi.repository import Gio, GLib, NM

socket = sys.argv[1]
started = time.monotonic()
stage_path = Path(socket).parent / "startup.txt"
def stage(name):
    with stage_path.open("a") as output:
        output.write(f"{time.monotonic()-started:.3f} {name}\n")
stage("starting-private-bus")
bus = subprocess.Popen(["dbus-daemon", "--session", "--nofork", f"--address=unix:path={socket}", "--print-address=1"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
address = bus.stdout.readline().strip()
if not address:
    raise RuntimeError("Private fixture bus failed to start")
stage("private-bus-listening")
if "--stop-during-startup" in sys.argv:
    print("INJECTED_STARTUP_STOP", flush=True)
    # The parent must terminate the whole disposable process group on failed readiness.
    signal.pause()
connection = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
stage("authenticated-private-bus")
connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", ("org.freedesktop.NetworkManager", 0)), None, Gio.DBusCallFlags.NONE, 3000, None)

stage("owned-fixture-service")
manager = "/org/freedesktop/NetworkManager"
settings_path = manager + "/Settings"
profile_path = settings_path + "/1"
active_path = manager + "/ActiveConnection/1"
profiles = {}
versions = {}
last_flags = 0
active_state = 0
last_write = GLib.Variant("a{sa{sv}}", {})
scenario = "success"
agent = None
calls = []
secret_answer = ""
registrations = []
retired_connections = []
held_deactivation = None
deactivation_waiters = []
loop = GLib.MainLoop()

def register(path, interface, methods):
    xml = f'<node><interface name="{interface}">{methods}</interface></node>'
    info = Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0]
    registrations.append(connection.register_object(path, info, handle, None, None))

def method(name, ins="", outs=""):
    return '<method name="'+name+'">'+''.join(f'<arg type="{t}" direction="in"/>' for t in ins.split())+''.join(f'<arg type="{t}" direction="out"/>' for t in outs.split())+'</method>'

def denied(invocation, name="PermissionDenied"):
    invocation.return_dbus_error("org.freedesktop.NetworkManager.Settings."+name, "fixture-secret-must-never-reach-ui")

def normalize(value):
    # Use libnm itself to catch wire types, unsupported combinations, and certificate formats.
    con = NM.SimpleConnection.new_from_dbus(value)
    con.normalize()
    con.verify()
    return con.to_dbus(NM.ConnectionSerializationFlags.NO_SECRETS)

def create_profile(value):
    global last_write
    normalized = normalize(value)
    last_write = value
    profiles[profile_path] = normalized
    versions[profile_path] = versions.get(profile_path, 0) + 1

def handle(conn, sender, path, interface, member, params, invocation):
    global scenario, agent, last_write, last_flags, active_state, secret_answer, connection, held_deactivation
    calls.append(member)
    try:
        if interface == "org.seeddesk.NetworkFixture":
            if member == "Scenario":
                scenario = params.unpack()[0]
                if scenario == "changed-version":
                    versions[profile_path] += 1
                if scenario == "active-connected":
                    active_state = 2
                elif scenario == "active-stopped":
                    active_state = 0
                invocation.return_value(None)
            elif member == "WriteFlags":
                invocation.return_value(GLib.Variant("(u)", (last_flags,)))
            elif member == "Written":
                invocation.return_value(GLib.Variant.new_tuple(last_write))
            elif member == "Calls":
                invocation.return_value(GLib.Variant("(as)", (calls,)))
            elif member == "SecretAnswer":
                invocation.return_value(GLib.Variant("(s)", (secret_answer,)))
            elif member == "Seed":
                create_profile(params.get_child_value(0))
                invocation.return_value(None)
            elif member == "WaitDeactivation":
                if held_deactivation is None:
                    deactivation_waiters.append(invocation)
                else:
                    invocation.return_value(None)
            elif member == "ReleaseDeactivation":
                assert held_deactivation is not None
                held = held_deactivation
                held_deactivation = None
                if params.unpack()[0]:
                    active_state = 0
                    held.return_value(None)
                else:
                    denied(held)
                invocation.return_value(None)
            elif member == "ReplaceOwner":
                connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ReleaseName", GLib.Variant("(s)", ("org.freedesktop.NetworkManager",)), None, Gio.DBusCallFlags.NONE, 3000, None)
                retired_connections.append(connection)
                connection = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
                connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", ("org.freedesktop.NetworkManager", 0)), None, Gio.DBusCallFlags.NONE, 3000, None)
                register_all()
                invocation.return_value(None)
            elif member == "Quit":
                invocation.return_value(None)
                loop.quit()
            return
        if scenario == "unavailable":
            invocation.return_dbus_error("org.freedesktop.DBus.Error.ServiceUnknown", "Fixture service unavailable")
            return
        if member == "GetManagedObjects":
            objects = {manager: {"org.freedesktop.NetworkManager": {"Version": GLib.Variant("s", "1.46.0")}}}
            for stored_path in profiles:
                objects[stored_path] = {"org.freedesktop.NetworkManager.Settings.Connection": {"VersionId": GLib.Variant("t", versions[stored_path])}}
            if scenario == "restricted-inventory":
                objects[settings_path+"/2"] = {"org.freedesktop.NetworkManager.Settings.Connection": {"VersionId": GLib.Variant("t", 8)}}
            if active_state and profile_path in profiles:
                props = profiles[profile_path].unpack()["connection"]
                objects[active_path] = {"org.freedesktop.NetworkManager.Connection.Active": {
                    "Uuid": GLib.Variant("s", props["uuid"]), "Connection": GLib.Variant("o", profile_path),
                    "Id": GLib.Variant("s", props["id"]), "Type": GLib.Variant("s", props["type"]),
                    "State": GLib.Variant("u", active_state), "Devices": GLib.Variant("ao", [])}}
            invocation.return_value(GLib.Variant("(a{oa{sa{sv}}})", (objects,)))
        elif member == "ListConnections":
            paths = list(profiles)
            if scenario == "restricted-inventory":
                paths.append(settings_path+"/2")
            invocation.return_value(GLib.Variant("(ao)", (paths,)))
        elif member == "Register":
            if scenario == "deny-agent":
                denied(invocation)
            else:
                agent = sender
                invocation.return_value(None)
        elif member == "Get":
            if params.unpack() == ("org.freedesktop.NetworkManager", "Version"):
                version = "1.42.0" if scenario == "old-manager" else "1.46.0"
                invocation.return_value(GLib.Variant("(v)", (GLib.Variant("s", version),)))
            else:
                assert params.unpack() == ("org.freedesktop.NetworkManager.Settings.Connection", "VersionId")
                invocation.return_value(GLib.Variant("(v)", (GLib.Variant("t", versions[path]),)))
        elif member == "GetSettings":
            if path == settings_path+"/2" or scenario == "deny-load":
                denied(invocation)
                return
            invocation.return_value(GLib.Variant.new_tuple(profiles[path]))
        elif member == "AddConnection2":
            last_flags = params.get_child_value(1).unpack()
            assert last_flags in (0x21, 1)
            if scenario == "deny-add":
                denied(invocation)
                return
            create_profile(params.get_child_value(0))
            invocation.return_value(GLib.Variant("(oa{sv})", (profile_path, {})))
        elif member == "Update2":
            last_flags = params.get_child_value(1).unpack()
            assert last_flags in (0x61, 0x41)
            args = params.get_child_value(2).unpack()
            if scenario == "deny-update":
                denied(invocation)
                return
            if args["version-id"] != versions[path]:
                denied(invocation, "VersionIdMismatch")
                return
            create_profile(params.get_child_value(0))
            invocation.return_value(GLib.Variant("(a{sv})", ({},)))
        elif member == "Delete":
            del profiles[path]
            del versions[path]
            invocation.return_value(None)
        elif member == "ActivateConnection":
            active_state = 1
            assert params.unpack()[0] == profile_path
            if scenario in ("deny-activate", "certificate-failure"):
                denied(invocation, "PermissionDenied" if scenario == "deny-activate" else "InvalidConnection")
            elif scenario in ("request-secrets", "request-new", "cancel-secrets"):
                flags = 3 if scenario == "request-new" else 1
                def answer(conn, result, _):
                    global secret_answer
                    try:
                        reply = conn.call_finish(result).unpack()[0]
                        values = reply.get("802-1x", {})
                        secret_answer = values.get("password", values.get("private-key-password", ""))
                        invocation.return_value(GLib.Variant("(o)", (active_path,)))
                    except GLib.Error:
                        secret_answer = "refused"
                        denied(invocation, "NoSecrets")
                if scenario == "cancel-secrets":
                    conn.call(agent, manager+"/SecretAgent", "org.freedesktop.NetworkManager.SecretAgent", "CancelGetSecrets", GLib.Variant("(os)", (profile_path, "802-1x")), None, Gio.DBusCallFlags.NONE, 3000, None, None, None)
                args = GLib.Variant.new_tuple(profiles[profile_path], GLib.Variant("o", profile_path), GLib.Variant("s", "802-1x"), GLib.Variant("as", []), GLib.Variant("u", flags))
                conn.call(agent, manager+"/SecretAgent", "org.freedesktop.NetworkManager.SecretAgent", "GetSecrets", args, None, Gio.DBusCallFlags.NONE, 3000, None, answer, None)
            else:
                invocation.return_value(GLib.Variant("(o)", (active_path,)))
        elif member == "DeactivateConnection":
            assert params.unpack()[0] == active_path
            if scenario == "hold-deactivate":
                assert held_deactivation is None
                held_deactivation = invocation
                for waiter in deactivation_waiters:
                    waiter.return_value(None)
                deactivation_waiters.clear()
            else:
                active_state = 0
                invocation.return_value(None)
        elif member == "AddAndActivateConnection":
            create_profile(params.get_child_value(0))
            invocation.return_value(GLib.Variant("(oo)", (profile_path, active_path)))
        else:
            raise AssertionError("Unexpected fixture call")
    except Exception as error:
        # Fixture failures never print input settings (which deliberately contain test secrets).
        invocation.return_dbus_error("org.seeddesk.FixtureFailure", type(error).__name__+": "+str(error))

def register_all():
    register(manager, "org.freedesktop.NetworkManager", method("ActivateConnection", "o o o", "o")+method("DeactivateConnection", "o")+method("AddAndActivateConnection", "a{sa{sv}} o o", "o o"))
    register(settings_path, "org.freedesktop.NetworkManager.Settings", method("AddConnection2", "a{sa{sv}} u a{sv}", "o a{sv}")+method("ListConnections", "", "ao"))
    register(manager+"/AgentManager", "org.freedesktop.NetworkManager.AgentManager", method("Register", "s"))
    register(manager, "org.freedesktop.DBus.Properties", method("Get", "s s", "v"))
    register(settings_path+"/2", "org.freedesktop.NetworkManager.Settings.Connection", method("GetSettings", "", "a{sa{sv}}"))
    register(profile_path, "org.freedesktop.NetworkManager.Settings.Connection", method("GetSettings", "", "a{sa{sv}}")+method("Update2", "a{sa{sv}} u a{sv}", "a{sv}")+method("Delete"))
    register(profile_path, "org.freedesktop.DBus.Properties", method("Get", "s s", "v"))
    register("/fixture", "org.seeddesk.NetworkFixture", method("Scenario", "s")+method("Written", "", "a{sa{sv}}")+method("WriteFlags", "", "u")+method("Calls", "", "as")+method("SecretAnswer", "", "s")+method("Seed", "a{sa{sv}}")+method("WaitDeactivation")+method("ReleaseDeactivation", "b")+method("Quit")+method("ReplaceOwner"))
    register("/org/freedesktop", "org.freedesktop.DBus.ObjectManager", method("GetManagedObjects", "", "a{oa{sa{sv}}}"))

register_all()

def stop(*_):
    loop.quit()

signal.signal(signal.SIGTERM, stop)
GLib.timeout_add_seconds(60, lambda: (loop.quit(), False)[1])
stage("ready")
print("READY", flush=True)
try:
    loop.run()
finally:
    connection.close_sync(None)
    bus.terminate()
    bus.wait(timeout=5)
