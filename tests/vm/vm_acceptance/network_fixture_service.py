"""Guest-only NM supervisor executed via GuestProbeProcess (never on host) using the system bus with
private NM mounts; never restarts services, writes global resolvers, or configures uplinks.
"""
from __future__ import annotations

import configparser
import json
import os
from pathlib import Path
import select
import secrets
import socket
import stat
import subprocess
import sys
import time
from typing import Callable


# probe_source composes the pure observer before this guest program, and
# GuestProbeProcess supplies publish. These annotations declare those injected
# bindings without replacing them or importing host harness modules in the guest.
publish: Callable[[dict], None]
kernel_addresses: Callable[[list, str], list[str]]
require_credential_saved: Callable[..., None]
require_secret_retained: Callable[..., None]
require_installed: Callable[..., None]


NM = "org.freedesktop.NetworkManager"
BASE = "/org/freedesktop/NetworkManager"
SETTINGS = NM + ".Settings.Connection"
PROPERTIES = "org.freedesktop.DBus.Properties"
MARKER = "user.seeddesk-network-fixture"
ACTIONS = (NM + ".settings.modify.system", NM + ".network-control")
# Ubuntu's downstream conversion matches the default keyfile directory:
# https://git.launchpad.net/ubuntu/+source/network-manager/plain/debian/patches/netplan/0002-netplan-make-use-of-libnetplan-for-YAML-backend.patch?h=ubuntu/noble
# NetworkManager.conf(5), keyfile.path, permits this isolated persistent path.
PROFILE_DIRECTORY = Path("/var/lib/NetworkManager/fixture-connections")


def birth(pid):
    value = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    if value[0] in {"Z", "X", "x"}:
        raise RuntimeError("owned process exited")
    return int(value[19])


def own(path, allocation):
    data = path.lstat()
    if data.st_uid != 0 or os.getxattr(path, MARKER) != allocation.encode():
        raise RuntimeError("foreign fixture resource")
    return [data.st_dev, data.st_ino]


def create(path, content, allocation, mode=0o600):
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    try:
        os.setxattr(descriptor, MARKER, allocation.encode())
        with os.fdopen(descriptor, "w", closefd=False) as stream:
            stream.write(content)
    finally:
        os.close(descriptor)


def remaining(end):
    value = end - time.monotonic()
    if value <= 0:
        raise TimeoutError("NetworkManager fixture outcome stalled")
    return value


def run(argv, end, *, check=True):
    result = subprocess.run(argv, capture_output=True, text=True, timeout=remaining(end))
    if check and result.returncode:
        # Command output can contain configuration or a secret. Keep it private.
        raise RuntimeError("owned NetworkManager fixture command failed")
    return result


def wait_for(predicate, end):
    while True:
        remaining(end)
        result = predicate()
        if result is not None:
            return result
        # Poll only after an observed unsatisfied outcome; this is no correctness
        # interval, and never authorizes a second business mutation.
        select.select([], [], [], min(0.1, remaining(end)))


def interface_address(allocation):
    return "02:" + ":".join(allocation[offset:offset + 2] for offset in range(10, 20, 2))


def require_interface(links, interface, allocation, *, index=None, phase, require_alias=True):
    link = links[0] if type(links) is list and len(links) == 1 and type(links[0]) is dict else {}
    current = link.get("ifindex")
    info = link.get("linkinfo")
    dummy = type(info) is dict and info.get("info_kind") == "dummy"
    if (type(current) is int and current > 0 and link.get("ifname") == interface
            and (index is None or current == index)
            and link.get("address") == interface_address(allocation)
            and dummy
            and (link.get("ifalias") == allocation if require_alias
                 else link.get("ifalias") in (None, "", allocation))):
        return current
    # No foreign labels, configuration or secrets enter failure diagnostics.
    try:
        sysfs_alias_matches = Path("/sys/class/net", interface, "ifalias").read_text().strip() == allocation
    except OSError:
        sysfs_alias_matches = None
    print(json.dumps({"network_fixture_interface": phase, "single_link": bool(link),
                      "ifindex": current if type(current) is int else None,
                      "expected_ifindex": index, "name_matches": link.get("ifname") == interface,
                      "address_matches": link.get("address") == interface_address(allocation),
                      "dummy_kind": dummy,
                      "alias_present": "ifalias" in link, "alias_matches": link.get("ifalias") == allocation,
                      "sysfs_alias_matches": sysfs_alias_matches}), file=sys.stderr, flush=True)
    raise RuntimeError("dummy interface incarnation changed at " + phase)


def nm_config(interface):
    return f"""[main]
plugins=keyfile
auth-polkit=true
dns=none
rc-manager=unmanaged
systemd-resolved=false
hostname-mode=none
no-auto-default=*
firewall-backend=none
iwd-config-path=
[keyfile]
path={PROFILE_DIRECTORY}
unmanaged-devices=*,except:interface-name:{interface}
[connectivity]
enabled=false
uri=
[logging]
level=WARN
"""


def profile_storage_file(root, filename):
    path = Path(filename)
    if not path.is_absolute() or path.parent != PROFILE_DIRECTORY:
        raise RuntimeError("synthetic profile left the owned storage boundary")
    return root / "nm/state/fixture-connections" / path.name


# Netplan CLI redirects SNAP over global D-Bus and reloads systemd; invoke the real generator
# directly so rootdir prefixes cleanup/output and empty inputs skip udev reload.
# https://github.com/canonical/netplan/blob/1.0/netplan_cli/cli/commands/generate.py https://github.com/canonical/netplan/blob/1.0/src/generate.c
NETPLAN_WRAPPER = r'''
import os, stat, sys
from pathlib import Path
if sys.argv[1:] != ['generate']:
    raise RuntimeError('undeclared Netplan fixture operation')
root = Path(configuration['root'])
metadata = root.lstat()
if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o077
        or [metadata.st_dev, metadata.st_ino] != configuration['root_identity']
        or os.getxattr(root, 'user.seeddesk-network-fixture') != configuration['allocation'].encode()):
    raise RuntimeError('foreign Netplan fixture root')
for relative in ('etc/netplan', 'lib/netplan', 'run/netplan'):
    path = root / relative
    if not path.is_dir() or path.is_symlink() or any(path.iterdir()):
        raise RuntimeError('Netplan fixture input must remain empty')
executable = configuration['executable']
if not executable or not Path(executable).is_absolute():
    raise RuntimeError('no declared Netplan fixture executable')
descriptor = os.open(executable, os.O_RDONLY | os.O_NOFOLLOW)
try:
    metadata = os.fstat(descriptor)
    if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022
            or not metadata.st_mode & 0o111
            or [metadata.st_dev, metadata.st_ino] != configuration['executable_identity']):
        raise RuntimeError('foreign Netplan fixture executable')
    # Keep both the CLI/Snap environment and generator/Python overrides out of
    # the real generator's environment; no global CLI or service call is used.
    environment = {'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'LANG': 'C.UTF-8', 'LC_ALL': 'C.UTF-8'}
    os.set_inheritable(descriptor, True)
    os.execve(descriptor, [executable, '--root-dir', str(root)], environment)
finally:
    os.close(descriptor)
'''


def netplan_wrapper(configuration):
    return ("#!/usr/bin/python3 -I\nconfiguration = " + repr(configuration) + "\n" + NETPLAN_WRAPPER)


DAEMON_PROGRAM = r'''
import ctypes, os, subprocess, sys
from pathlib import Path
root, executable = Path(sys.argv[1]), sys.argv[2]
# Only the daemon's child changes mount namespace; the root supervisor keeps
# independent cleanup authority even if initialization never completes.
libc = ctypes.CDLL(None, use_errno=True)
if libc.unshare(0x00020000) != 0:  # CLONE_NEWNS
    raise OSError(ctypes.get_errno(), "private NM mount namespace failed")
subprocess.run(["mount", "--make-rprivate", "/"], check=True)
for source, target in (("etc", "/etc/NetworkManager"),
                       ("run", "/run/NetworkManager"),
                       ("state", "/var/lib/NetworkManager")):
    subprocess.run(["mount", "--bind", str(root / "nm" / source), target], check=True)
os.environ['PATH'] = str(root / 'private/bin') + ':/usr/sbin:/usr/bin:/sbin:/bin'
os.execv(executable, [executable, "--no-daemon", "--config=/etc/NetworkManager/NetworkManager.conf",
                     "--config-dir=/etc/NetworkManager/conf.d",
                     "--system-config-dir=/etc/NetworkManager/system-conf.d",
                     "--intern-config=/var/lib/NetworkManager/NetworkManager-intern.conf",
                     "--pid-file=/run/NetworkManager/NetworkManager.pid"])
'''


class Fixture:
    def __init__(self, request, end):
        import dbus
        import dbus.connection
        self.dbus = dbus
        self.request, self.end = request, end
        self.allocation = request["allocation"]
        self.root = Path(request["root"])
        self.interface = request["interface"]
        self.policy = Path(request["rules_directory"]) / ("00-seeddesk-network-" + self.allocation + ".rules")
        self.daemon = None
        self.daemon_log = None
        self.identity = None
        self.profiles = {}
        self.window = None
        self.mode, self.confirmed = "absent", False
        self._reported_gaps = set()
        # A plain connection registered by a Hello that waits what is left of
        # the fixture's run: dbus.SystemBus says Hello, and its helpers ask the
        # bus daemon, under libdbus's 25-second default.
        self.bus = dbus.connection.Connection(
            os.environ.get("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/var/run/dbus/system_bus_socket"))
        self.bus_daemon().Hello(timeout=remaining(self.end))

    def iface(self, path, interface):
        if self.identity is None:
            raise RuntimeError("NM daemon has no admitted unique owner")
        return self.dbus.Interface(self.bus.get_object(self.identity["owner"], path, introspect=False), interface)

    def properties(self, path, interface):
        return self.iface(path, PROPERTIES).GetAll(interface, timeout=remaining(self.end))

    def bus_daemon(self):
        return self.dbus.Interface(self.bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus",
                                                       introspect=False), "org.freedesktop.DBus")

    def owner_pid(self, owner):
        return int(self.bus_daemon().GetConnectionUnixProcessID(owner, timeout=remaining(self.end)))

    def name_owner(self, name):
        return str(self.bus_daemon().GetNameOwner(name, timeout=remaining(self.end)))

    def name_is_owned(self, name):
        return bool(self.bus_daemon().NameHasOwner(name, timeout=remaining(self.end)))

    def check(self):
        if (self.name_owner(NM) != self.identity["owner"]
                or self.owner_pid(self.identity["owner"]) != self.identity["pid"]
                or birth(self.identity["pid"]) != self.identity["birth"]
                or own(self.root, self.allocation) != self.identity["root"]):
            raise RuntimeError("NM daemon or fixture incarnation changed")
        # Retain the ownership metadata explicitly alongside the ordinary link
        # state, including during independent cleanup after a failed setup.
        link = json.loads(run(["ip", "-d", "-j", "link", "show", "dev", self.interface], self.end).stdout)
        require_interface(link, self.interface, self.allocation, index=self.identity["ifindex"], phase="current")
        if self.window is not None and birth(self.window["pid"]) != self.window["birth"]:
            raise RuntimeError("the owned Settings process exited or changed")

    def prepare(self):
        for unit in self.request["masked_services"]:
            state = run(["systemctl", "is-enabled", unit], self.end, check=False)
            if state.stdout.strip() != "masked":
                raise RuntimeError("guest recipe did not mask NM systemd/D-Bus activation")
        if self.name_is_owned(NM):
            raise RuntimeError("a foreign NetworkManager already owns the system bus")
        self.root.mkdir(mode=0o755)
        os.setxattr(self.root, MARKER, self.allocation.encode())
        for path in ("private", "private/bin", "private/netplan", "private/netplan/etc",
                     "private/netplan/etc/netplan", "private/netplan/lib", "private/netplan/lib/netplan",
                     "private/netplan/run", "private/netplan/run/netplan", "nm", "nm/etc", "nm/run", "nm/state",
                     "nm/state/fixture-connections",
                     "nm/etc/system-connections", "nm/etc/conf.d", "nm/etc/system-conf.d"):
            (self.root / path).mkdir(mode=0o700)
        netplan_root = self.root / "private/netplan"
        os.setxattr(netplan_root, MARKER, self.allocation.encode())
        netplan = self.request["netplan"]
        executable_identity = None
        if netplan is not None:
            metadata = Path(netplan).lstat()
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0
                    or metadata.st_mode & 0o022 or not metadata.st_mode & 0o111):
                raise RuntimeError("foreign declared Netplan executable")
            executable_identity = [metadata.st_dev, metadata.st_ino]
            # Netplan may apply units during systemd's initial boot phase.
            # Wait on the manager's completed-boot outcome before permitting
            # this optional generator; host speed never decides readiness.
            def boot_complete():
                result = run(["systemctl", "is-system-running"], self.end, check=False)
                return True if result.stdout.strip() in {"running", "degraded"} else None
            wait_for(boot_complete, self.end)
        create(self.root / "private/bin/netplan", netplan_wrapper({
            "allocation": self.allocation, "root": str(netplan_root), "root_identity": own(netplan_root, self.allocation),
            "executable": netplan, "executable_identity": executable_identity}), self.allocation, mode=0o700)
        create(self.root / "nm/etc/NetworkManager.conf", nm_config(self.interface), self.allocation)
        # Linux rtnl_create_link applies IFLA_ADDRESS but ignores IFLA_IFALIAS.
        # Atomically allocate the nonce-derived name and local MAC first, so
        # cleanup still has ownership evidence if alias initialization is lost.
        run(["ip", "link", "add", "name", self.interface, "address", interface_address(self.allocation),
             "type", "dummy"], self.end)
        index = socket.if_nametoindex(self.interface)
        create(self.root / "private/interface", str(index), self.allocation)
        link = json.loads(run(["ip", "-d", "-j", "link", "show", "dev", self.interface], self.end).stdout)
        require_interface(link, self.interface, self.allocation, index=index, phase="created", require_alias=False)
        run(["ip", "link", "set", "dev", self.interface, "alias", self.allocation], self.end)
        link = json.loads(run(["ip", "-d", "-j", "link", "show", "dev", self.interface], self.end).stdout)
        require_interface(link, self.interface, self.allocation, index=index, phase="tagged")
        # Packaged mount targets are directories installed by the guest recipe.
        for path in ("/etc/NetworkManager", "/run/NetworkManager", "/var/lib/NetworkManager"):
            if not Path(path).is_dir():
                raise RuntimeError("guest recipe omitted a NetworkManager mount target")
        self.daemon_log = (self.root / "private/daemon.log").open("xb")
        self.daemon = subprocess.Popen(["/usr/bin/python3", "-c", DAEMON_PROGRAM,
                                       str(self.root), self.request["executable"]],
                                      stdin=subprocess.DEVNULL, stdout=self.daemon_log, stderr=self.daemon_log)
        daemon_birth = birth(self.daemon.pid)

        def started():
            if self.daemon.poll() is not None:
                raise RuntimeError("the isolated NetworkManager exited during startup")
            if not self.name_is_owned(NM):
                return None
            owner = self.name_owner(NM)
            if self.owner_pid(owner) != self.daemon.pid:
                raise RuntimeError("a foreign daemon acquired NetworkManager")
            return owner

        self.identity = {"owner": wait_for(started, self.end), "pid": self.daemon.pid,
                         "birth": daemon_birth, "ifindex": index, "root": own(self.root, self.allocation)}
        self.check()
        secret = secrets.token_hex(16)
        create(self.root / "private/synthetic-secret", secret, self.allocation)
        D = self.dbus
        for kind, profile in self.request["profiles"].items():
            raw = {"connection": {"id": D.String(profile["label"]), "uuid": D.String(profile["uuid"]),
                                    "type": D.String("dummy" if kind == "dummy" else "802-11-wireless"),
                                    "autoconnect": D.Boolean(False)},
                   "ipv4": {"method": D.String("manual"), "never-default": D.Boolean(True),
                             "address-data": D.Array([D.Dictionary({"address": D.String("192.0.2.2"),
                                            "prefix": D.UInt32(24)}, signature="sv")], signature="a{sv}")},
                   "ipv6": {"method": D.String("disabled")}}
            if kind == "dummy":
                raw["connection"]["interface-name"] = D.String(self.interface)
                raw["dummy"] = {}
            else:
                raw["802-11-wireless"] = {"ssid": D.ByteArray(b"SeedDesk synthetic fixture"), "mode": D.String("infrastructure")}
                raw["802-11-wireless-security"] = {"key-mgmt": D.String("wpa-psk"), "psk": D.String(secret), "psk-flags": D.UInt32(0)}
            settings = D.Dictionary({name: D.Dictionary(values, signature="sv") for name, values in raw.items()}, signature="sa{sv}")
            path = str(self.iface(BASE + "/Settings", NM + ".Settings").AddConnection(settings, timeout=remaining(self.end)))
            self.profiles[kind] = dict(profile, path=path)
        self.check()

    @staticmethod
    def ip(raw):
        return {"method": str(raw.get("method", "")),
                "addresses": [str(item["address"]) + "/" + str(int(item["prefix"])) for item in raw.get("address-data", ())],
                "routes": [[str(item["dest"]), int(item["prefix"]), str(item.get("next-hop", "")), int(item.get("metric", -1))]
                           for item in raw.get("route-data", ())]}

    def stored_secret_retained(self, properties):
        secret = (self.root / "private/synthetic-secret").read_text()
        path = profile_storage_file(self.root, str(properties.get("Filename", "")))
        disk = configparser.ConfigParser(interpolation=None)
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor) as stream:
            metadata = os.fstat(stream.fileno())
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0
                    or metadata.st_mode & 0o077 or metadata.st_size > 65536):
                raise RuntimeError("invalid synthetic keyfile storage")
            try:
                disk.read_file(stream)
            except (configparser.Error, UnicodeError):
                raise RuntimeError("invalid synthetic keyfile data") from None
        return disk.get("wifi-security", "psk", fallback="") == secret

    def synthetic_secret_retained(self, *, expected_version=None):
        self.check()
        expected = self.profiles["credential"]
        properties = self.properties(expected["path"], SETTINGS)
        if expected_version is not None and int(properties["VersionId"]) != expected_version:
            raise RuntimeError("synthetic secret probe lost the saved profile version")
        # GetSecrets may persist an agent's returned secret. A missing stored
        # credential must fail BEFORE that call can repair and conceal its loss.
        if not self.stored_secret_retained(properties):
            raise RuntimeError("the synthetic stored secret was not retained before the probe")
        if properties != self.properties(expected["path"], SETTINGS):
            raise RuntimeError("synthetic secret storage read spanned a profile change")
        secret = (self.root / "private/synthetic-secret").read_text()
        actual = self.iface(expected["path"], SETTINGS).GetSecrets("802-11-wireless-security", timeout=remaining(self.end))
        retained = str(actual.get("802-11-wireless-security", {}).get("psk", "")) == secret
        version = int(self.properties(expected["path"], SETTINGS)["VersionId"])
        self.check()
        return version, retained

    def profile(self, kind, *, credential_secret=None):
        expected = self.profiles[kind]
        raw = self.iface(expected["path"], SETTINGS).GetSettings(timeout=remaining(self.end))
        properties = self.properties(expected["path"], SETTINGS)
        connection = raw["connection"]
        if str(connection["uuid"]) != expected["uuid"] or str(connection["id"]) != expected["label"]:
            raise RuntimeError("NM profile identity changed")
        retained = None
        if kind == "credential" and credential_secret is not None:
            # Only the allocated synthetic secret crosses this root-only boundary.
            # Neither the value nor its digest is published, logged or pictured.
            version, retained = credential_secret
            if int(properties["VersionId"]) != version:
                raise RuntimeError("synthetic secret observation lost its profile version")
            retained = retained and self.stored_secret_retained(properties)
        return {"uuid": expected["uuid"], "path": expected["path"], "version": int(properties["VersionId"]),
                "saved": not bool(properties["Unsaved"]), "ipv4": self.ip(raw.get("ipv4", {})),
                "ipv6": self.ip(raw.get("ipv6", {})), "secret_retained": retained}

    def pending(self, reason):
        # Fixed reason codes only, once each; never private settings or daemon
        # output. A stalled stable bracket must identify the unsatisfied source.
        if reason not in self._reported_gaps:
            self._reported_gaps.add(reason)
            print(json.dumps({"network_fixture_pending": reason}), file=sys.stderr, flush=True)

    def snapshot(self, sequence, *, credential_secret=None):
        self.check()
        profiles = {kind: self.profile(kind, credential_secret=credential_secret) for kind in self.profiles}
        try:
            path = str(self.iface(BASE, NM).GetDeviceByIpIface(self.interface, timeout=remaining(self.end)))
        except self.dbus.DBusException as error:
            if error.get_dbus_name() == NM + ".UnknownDevice":
                self.pending("device-enumeration")
                return None  # Initial device enumeration has not completed.
            raise
        device = self.properties(path, NM + ".Device")
        active_path = str(device["ActiveConnection"])
        active = self.properties(active_path, NM + ".Connection.Active") if active_path != "/" else {}
        configs, config_sources = {}, []
        for family, key, interface in (("ipv4", "Ip4Config", NM + ".IP4Config"),
                                       ("ipv6", "Ip6Config", NM + ".IP6Config")):
            config_path = str(device[key])
            raw = self.properties(config_path, interface) if config_path != "/" else {}
            if config_path != "/":
                config_sources.append((config_path, interface, raw))
            configs[family] = self.ip({"address-data": raw.get("AddressData", ()), "route-data": raw.get("RouteData", ())})
        addresses = json.loads(run(["ip", "-j", "address", "show", "dev", self.interface], self.end).stdout)
        if len(addresses) != 1 or addresses[0]["ifindex"] != self.identity["ifindex"]:
            raise RuntimeError("kernel address source lost the owned interface")
        kernel = {"ifindex": self.identity["ifindex"]}
        for family, flag, kind in (("ipv4", "-4", "inet"), ("ipv6", "-6", "inet6")):
            routes = json.loads(run(["ip", "-j", flag, "route", "show", "dev", self.interface], self.end).stdout)
            converted = []
            for route in routes:
                if "gateway" not in route:
                    continue
                destination, prefix = route["dst"].rsplit("/", 1)
                converted.append([destination, int(prefix), route["gateway"], int(route.get("metric", 0))])
            kernel[family] = {"addresses": kernel_addresses(addresses[0]["addr_info"], kind),
                              "routes": converted}
        # Stable brackets reject a read spanning a concurrent save/reconnect.
        current_profiles = {kind: self.profile(kind, credential_secret=credential_secret) for kind in self.profiles}
        if profiles != current_profiles:
            for kind in self.profiles:
                if profiles[kind] != current_profiles[kind]:
                    self.pending(kind + "-profile-bracket")
            return None
        if device != self.properties(path, NM + ".Device"):
            self.pending("device-bracket")
            return None
        if active_path != "/" and active != self.properties(active_path, NM + ".Connection.Active"):
            self.pending("active-bracket")
            return None
        if any(raw != self.properties(config_path, interface) for config_path, interface, raw in config_sources):
            self.pending("ip-config-bracket")
            return None
        self.check()
        return {"allocation": self.allocation, "sequence": sequence, "complete": True,
                "identity": self.identity, "profiles": profiles,
                "device": {"state": int(device["State"]), "uuid": str(active.get("Uuid", "")),
                           "profile_path": str(active.get("Connection", "")), "ifindex": self.identity["ifindex"], **configs},
                "kernel": kernel, "policy": {"mode": self.mode, "confirmed": self.confirmed}}

    def observe_secret(self, sequence, previous_version):
        # In NM 1.46, GetSecrets (get-new-secrets) updates the connection and bumps VersionId even
        # when the secret is unchanged, so prove the IP edit was saved BEFORE calling it.
        # https://github.com/NetworkManager/NetworkManager/blob/1.46.0/src/core/settings/nm-settings-connection.c#L982-L1026
        def saved():
            value = self.snapshot(sequence)
            if value is None:
                return None
            try:
                require_credential_saved(value, previous_version=previous_version)
            except ValueError:
                return None
            return value
        saved_value = wait_for(saved, self.end)
        retained = self.synthetic_secret_retained(expected_version=saved_value["profiles"]["credential"]["version"])
        value = wait_for(lambda: self.snapshot(sequence, credential_secret=retained), self.end)
        require_secret_retained(value, previous_version=previous_version)
        return value

    def policy_mode(self, window, mode):
        if self.window is None:
            self.window = window
            if birth(window["pid"]) != window["birth"]:
                raise RuntimeError("Settings process incarnation changed before policy installation")
        elif window != self.window:
            raise RuntimeError("policy cannot adopt a replacement Settings process")
        self.check()
        if self.policy.exists():
            own(self.policy, self.allocation)
        # Disposable guest-account rule covering only two actions on the isolated daemon; needs no
        # reusable numeric PID or polkit.spawn watchdog because native birth checks fence the GUI.
        result = "YES" if mode == "allow" else "NO"
        policy = ("polkit.addRule(function(action, subject) {\n"
                  f"  if (subject.user != {self.request['user']!r}) return;\n"
                  f"  if ({json.dumps(list(ACTIONS))}.indexOf(action.id) < 0) return;\n"
                  f"  return polkit.Result.{result};\n}});\n")
        staged = self.policy.with_suffix(".staged")
        create(staged, policy, self.allocation, mode=0o644)
        staged.replace(self.policy)
        self.confirmed = False
        expected = 0 if mode == "allow" else 1

        def confirmed():
            self.check()
            for action in ACTIONS:
                outcome = run(["runuser", "-u", self.request["user"], "--", "pkcheck", "--action-id", action,
                               "--process", f"{window['pid']},{window['birth']},{self.request['uid']}"], self.end, check=False)
                if outcome.returncode not in (0, 1):
                    raise RuntimeError("scoped Polkit observer failed")
                if outcome.returncode != expected:
                    return None
            return True

        self.confirmed = wait_for(confirmed, self.end)
        self.mode = mode

    def serve(self):
        sequence = 0
        self.prepare()
        retained = self.synthetic_secret_retained()
        initial = wait_for(lambda: self.snapshot(sequence, credential_secret=retained), self.end)
        if initial["profiles"]["credential"]["secret_retained"] is not True:
            raise RuntimeError("the synthetic fixture secret was not saved")
        publish(initial)
        while True:
            request = json.loads(sys.stdin.buffer.readline(32769))
            sequence += 1
            if (request["allocation"] != self.allocation or request["sequence"] != sequence
                    or type(request["seconds"]) not in (int, float) or request["seconds"] <= 0):
                raise RuntimeError("stale fixture operation")
            self.end = time.monotonic() + request["seconds"]
            operation = request["operation"]
            if operation == "stop":
                return
            if operation in {"allow", "deny"}:
                self.policy_mode(request["window"], operation)
            if operation not in {"allow", "deny", "snapshot", "installed", "secret"}:
                raise RuntimeError("undeclared fixture operation")
            if operation == "secret":
                publish(self.observe_secret(sequence, request["previous_version"]))
                continue
            def observed():
                value = self.snapshot(sequence)
                if value is None:
                    return None
                if operation == "installed":
                    try:
                        require_installed(value, previous_version=request["previous_version"])
                    except ValueError:
                        return None
                return value
            publish(wait_for(observed, self.end))

    def stop(self):
        if self.daemon is not None:
            if self.daemon.poll() is None:
                self.daemon.terminate()
            try:
                self.daemon.wait(timeout=remaining(self.end))
            finally:
                if self.daemon.poll() is None:
                    self.daemon.kill()
                    self.daemon.wait(timeout=remaining(self.end))
        if self.daemon_log is not None:
            self.daemon_log.close()


def cleanup(request, end):
    """Retire independent owned resources even after the supervisor was killed."""
    import shutil
    failures = []
    allocation, root = request["allocation"], Path(request["root"])
    def attempt(action):
        try:
            action()
        except BaseException as error:
            failures.append(type(error).__name__)
    def policy():
        path = Path(request["rules_directory"]) / ("00-seeddesk-network-" + allocation + ".rules")
        for entry in (path, path.with_suffix(".staged")):
            if entry.exists():
                own(entry, allocation)
                entry.unlink()
    def interface():
        value = run(["ip", "-d", "-j", "link", "show", "dev", request["interface"]], end, check=False)
        if value.returncode:
            # A positively complete link set is needed to prove local absence.
            links = json.loads(run(["ip", "-j", "link", "show"], end).stdout)
            if any(link["ifname"] == request["interface"] for link in links):
                raise RuntimeError("owned interface presence is unresolved")
            return
        links = json.loads(value.stdout)
        index = None
        if root.exists():
            own(root, allocation)
            retained = root / "private/interface"
            if retained.exists():
                own(retained, allocation)
                index = int(retained.read_text())
                if index <= 0:
                    raise RuntimeError("invalid retained interface index")
        # Before alias initialization completes, the atomic creation identity
        # still proves this allocation. A foreign alias remains a refusal.
        require_interface(links, request["interface"], allocation, index=index, phase="cleanup", require_alias=False)
        run(["ip", "link", "delete", "dev", request["interface"]], end)
    def storage():
        if root.exists():
            own(root, allocation)
            shutil.rmtree(root)
    attempt(policy)
    if request["processes_retired"] is True:
        attempt(interface)
        attempt(storage)
    else:
        failures.append("daemon retirement is unproven; interface/storage retained")
    if failures:
        raise RuntimeError("independent network fixture cleanup failed: " + ",".join(failures))
    publish({"allocation": allocation, "cleaned": True})


def main():
    request = json.loads(sys.argv[1])
    end = time.monotonic() + request["seconds"]
    if request["operation"] == "cleanup":
        cleanup(request, end)
        return
    fixture = Fixture(request, end)
    try:
        fixture.serve()
    finally:
        fixture.stop()


if __name__ == "__main__":
    main()
