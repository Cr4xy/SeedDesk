from __future__ import annotations

import shlex
import uuid

from typing import TYPE_CHECKING

from .operation import operation_scope

if TYPE_CHECKING:
    from .guest import Guest

from .core import require
from .guest_facts import discover_guest_executable
from .guest_recipes import selected_guest_recipe


def verify_the_desktop_user_can_open_the_sound_devices(guest: Guest) -> None:
    """
    Verify the desktop account can open `/dev/snd` nodes (`root:audio` mode 0660, surviving card
    suspend/reopen and VT inactivity).
    Browsers clock video from the audio renderer, so missing sound access stops playback on frame 1
    and gets misattributed to rendering.
    """
    nodes = guest.ssh(
        "find /dev/snd -maxdepth 1 -type c -print"
    ).stdout.split()
    require(
        bool(nodes),
        "the guest exposes no sound device, so nothing here proves the desktop user may open one",
        "keep the emulated sound card on the QEMU command line: -audiodev none -device intel-hda -device hda-output",
        "ls -l /dev/snd",
    )
    unreachable = guest.ssh(
        "for node in "
        + " ".join(shlex.quote(node) for node in nodes)
        + '; do sudo -u seedtest test -r "$node" -a -w "$node" || echo "$node"; done',
    ).stdout.split()
    require(
        not unreachable,
        f"the desktop user cannot open {unreachable!r}, so every application SeedDesk starts plays silence",
        "install audio/render membership for the desktop account, then reboot",
        "ls -l /dev/snd; getfacl /dev/snd/controlC0",
    )


def verify_the_desktop_opens_no_hid_device_it_was_not_told_to(guest: Guest) -> None:
    """
    Verify undeclared `/dev/hidraw*` nodes stay closed to the desktop user (raw rules must match
    declared USB vendor/product IDs, since widening the HID class exposes keyboards, mice, and
    receivers).
    Testing on an unattached guest verifies this boundary without real hardware.
    """
    nodes = guest.ssh(
        "find /dev -maxdepth 1 -name 'hidraw*' -type c -print"
    ).stdout.split()
    if not nodes:
        # Said rather than passed over: this guest's input devices are not
        # emulated as USB HID, so there was no node to check.
        print("  (no /dev/hidraw node in the guest; the mode check was not exercised)")
        return
    widened = guest.ssh(
        "for node in "
        + " ".join(shlex.quote(node) for node in nodes)
        + '; do if sudo -u seedtest test -r "$node" || sudo -u seedtest test -w "$node";'
        + ' then echo "$node"; fi; done',
    ).stdout.split()
    require(
        not widened,
        f"the desktop user can open {widened!r}, which no generation asked for",
        "widen only the nodes whose recorded USB identity a generation declared, and restore the rest",
        "ls -l /dev/hidraw*; journalctl -t seeddesk | grep hid_device_access_failed",
    )


def verify_input_is_followed_apart_from_rendering(guest: Guest) -> None:
    """
    Guard against single-thread regression where rendering and libinput share the broker thread:
    slow frames exceed the mouse report interval and overflow the kernel evdev buffer, dropping
    events.
    Screenshots and ordinary pointer tests still pass on one thread, so this queries the running
    broker process directly.
    """
    pid = guest.ssh("/opt/seeddesk/account-session show -p MainPID --value").stdout.strip()
    require(
        pid.isdigit() and pid != "0",
        f"the broker service names no running process ({pid!r})",
        "start the account broker before verifying how it follows input",
        "/opt/seeddesk/account-session show -p MainPID --value",
    )
    names = guest.ssh(f"sudo cat /proc/{pid}/task/*/comm").stdout.split()
    require(
        names.count("seeddesk-input") == 1,
        f"the broker runs no thread named seeddesk-input: {sorted(names)}",
        "restore InputThread::start, which moves libinput off the rendering thread",
        f"sudo cat /proc/{pid}/task/*/comm",
    )
    require(
        len(names) > 1,
        "the broker runs a single thread, so whatever reads the mouse also renders",
        "restore InputThread::start, which moves libinput off the rendering thread",
        f"sudo cat /proc/{pid}/task/*/comm",
    )


def verify_sound_render_access_while_inactive(guest: Guest) -> None:
    """
    Open real device nodes with fresh `runuser` credentials while VT8 is inactive (no login owns
    it).
    Reopens sound controls to avoid contending with the sound server's PCM stream, and checks
    render-node opens since the 2D virtio GPU lacks 3D-context creation.
    """
    require(guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty8",
            "the device access probe did not start on the unused VT",
            "switch to VT8 before the inactive device probe", "cat /sys/class/tty/tty0/active")
    recipe = selected_guest_recipe()
    runuser = discover_guest_executable(guest, recipe.executable_candidates["runuser"])
    script = "import glob, grp, os, stat\nrequired = {grp.getgrnam(name).gr_gid for name in " + repr(recipe.sound_render_groups) + "}\n" + """
assert required.issubset(set(os.getgroups()) | {os.getgid()}), 'runuser omitted device groups'
for pattern in ('/dev/snd/controlC*', '/dev/dri/renderD*'):
    paths = [p for p in glob.glob(pattern) if stat.S_ISCHR(os.stat(p).st_mode)]
    assert paths, 'guest has no real device for ' + pattern
    for path in paths:
        descriptor = os.open(path, os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
        os.close(descriptor)
print('inactive sound/render opens passed')
"""
    result = guest.ssh("sudo " + shlex.join((runuser, "--user", recipe.user, "--", "/usr/bin/python3", "-c")) + " "
                       + shlex.quote(script), check=False)
    require(result.returncode == 0 and result.stdout.strip() == "inactive sound/render opens passed",
            f"sound/render access failed while SeedDesk was inactive: {result.stderr}",
            "install device-group membership and reboot; keep udev's audio/render ownership",
            "id seedtest; ls -l /dev/snd /dev/dri")
    require(guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty8",
            "the device probe returned to SeedDesk before opening devices",
            "retain VT inactivity for the whole probe", "cat /sys/class/tty/tty0/active")


# The guest kernel consumes this USB/IP device over a private socket pair.
# Keeping the protocol independent of transport lets deterministic tests prove
# every descriptor and reply that the real vhci-hcd enumerates in the guest.
USBIP_DEVICE = r'''
import errno, struct

class UsbIpHid:
    REPORT = bytes.fromhex('0600ff0901a10175089540810095409100c0')
    HID = struct.pack('<BBHBBBH', 9, 0x21, 0x0111, 0, 1, 0x22, len(REPORT))
    # Use an unassigned FOSS test VID (0xf055) rather than 0x1234:0x5678, which
    # matches Linux's `usbtouchscreen` driver and steals the USB/IP interface
    # whenever `usbhid` was not already loaded by an emulated USB HID device.
    DEVICE = struct.pack('<BBHBBBBHHHBBBB', 18, 1, 0x0200, 0, 0, 0, 64, 0xf055, 0x5678, 0x0100, 1, 2, 3, 1)
    CONFIGURATION = (struct.pack('<BBHBBBBB', 9, 2, 34, 1, 1, 0, 0x80, 50)
                     + bytes((9, 4, 0, 0, 1, 3, 0, 0, 0)) + HID
                     + struct.pack('<BBBBHB', 7, 5, 0x81, 3, 64, 10))

    def __init__(self, serial):
        self.strings = {0: bytes.fromhex('04030904')}
        for index, text in enumerate(('SeedDesk', 'Guest HID regression', serial), 1):
            value = text.encode('utf-16-le')
            assert len(value) <= 252
            self.strings[index] = bytes((len(value) + 2, 3)) + value
        self.pending = set()

    def control(self, setup):
        kind, request, value, index, length = struct.unpack('<BBHHH', setup)
        if kind & 0x60 == 0x20:
            if kind & 0x80 and request == 1:  # GET_REPORT
                return bytes(min(length, 64))
            if kind & 0x80 and request == 3:  # GET_PROTOCOL
                return b'\x01'
            if not kind & 0x80 and request in (9, 10, 11):  # SET_REPORT/IDLE/PROTOCOL
                return b''
        elif kind & 0x60 == 0:
            if request == 6 and kind & 0x80:
                descriptor, number = value >> 8, value & 255
                if descriptor == 3:
                    return self.strings.get(number)
                if number == 0:
                    return {1: self.DEVICE, 2: self.CONFIGURATION,
                            0x21: self.HID, 0x22: self.REPORT}.get(descriptor)
            if request == 0 and kind & 0x80:  # GET_STATUS
                return b'\x00\x00'
            if request == 8 and kind & 0x80:  # GET_CONFIGURATION
                return b'\x01'
            if not kind & 0x80 and request in (5, 9, 11):  # SET_ADDRESS/CONFIGURATION/INTERFACE
                return b''
        return None

    def exchange(self, header, payload=b''):
        if len(header) != 48:
            raise ValueError('incomplete USB/IP header')
        command, sequence, device, direction, endpoint = struct.unpack('>IIIII', header[:20])
        if command == 2:  # CMD_UNLINK names the pending SUBMIT, not itself.
            target = struct.unpack('>I', header[20:24])[0]
            status = -errno.ECONNRESET if target in self.pending else 0
            self.pending.discard(target)
            return struct.pack('>IIIIIi24x', 4, sequence, 0, 0, 0, status)
        if command != 1 or direction not in (0, 1):
            raise ValueError('unknown USB/IP command or direction')
        flags, length, start, packets, interval, setup = struct.unpack('>Iiiii8s', header[20:])
        if not 0 <= length <= 4096 or packets not in (0, -1) or (not direction and len(payload) != length) or (direction and payload):
            raise ValueError('invalid USB/IP transfer')
        if endpoint == 1 and direction == 1:
            if sequence in self.pending or len(self.pending) >= 16:
                raise ValueError('duplicate or excessive pending interrupt requests')
            self.pending.add(sequence)
            return None  # No input is ever generated by this harmless fixture.
        reply = self.control(setup) if endpoint == 0 else None
        status = -errno.EPIPE if reply is None else 0
        data = (reply or b'')[:min(length, struct.unpack('<H', setup[6:])[0])] if direction else b''
        actual = len(data) if direction else length if status == 0 else 0
        return (struct.pack('>IIIIIiiiii8x', 3, sequence, 0, 0, 0,
                            status, actual, start, 0, 0) + data)
'''


# Independent retirement also covers a transport that died during attachment.
HID_CLEANUP = r'''
from pathlib import Path
import json, sys, time
ends = time.monotonic() + float(sys.argv[2])
def remaining():
    value = ends - time.monotonic()
    assert value > 0, 'USB HID fixture deadline expired'
    return value
controller = Path('/sys/devices/platform/vhci_hcd.0')
def ports():
    return [line.split() for line in (controller / 'status').read_text().splitlines()[1:]]
def cleanup():
    marker = Path('/run') / (sys.argv[1] + '.usbip-port')
    if marker.exists():
        expected = json.loads(marker.read_text())
        matches = [row for row in ports() if int(row[1]) == expected['port'] and int(row[4], 16) == expected['device']]
        assert len(matches) <= 1
        if matches and int(matches[0][2]) != 4:
            (controller / 'detach').write_text(str(expected['port']) + '\n')  # atomic-write: exempt USB/IP kernel control detaches the exact fixture port in place
        marker.unlink()
    marker.with_name(marker.name + '.new').unlink(missing_ok=True)
'''

HID_CLIENT = r"""
import array, ctypes, errno, os, socket, struct, subprocess, sys, time
from pathlib import Path
namespace, node, uid, gid, seconds = sys.argv[1:]
uid, gid = int(uid), int(gid)
ends = time.monotonic() + float(seconds)
def remaining():
    value = ends - time.monotonic()
    assert value > 0, 'namespaced HID client deadline expired'
    return value
libc = ctypes.CDLL(None, use_errno=True)
assert libc.setns(int(namespace), 0x20000) == 0, os.strerror(ctypes.get_errno())
os.close(int(namespace))
if uid:
    os.setgroups([]); os.setgid(gid); os.setuid(uid)
fd = os.open(node, os.O_PATH | os.O_NOFOLLOW | os.O_CLOEXEC)
mount = next(line.split()[1] for line in Path(f'/proc/self/fdinfo/{fd}').read_text().splitlines() if line.startswith('mnt_id:'))
assert not any(line.split()[0] == mount for line in Path('/proc/1/mountinfo').read_text().splitlines()), 'fixture did not cross the session mount namespace'
own = [line for line in Path('/proc/self/mountinfo').read_text().splitlines() if line.split()[0] == mount]
assert len(own) == 1 and own[0].split()[3] == '/' and own[0].partition(' - ')[2].split()[0] == 'devtmpfs'
account = int(os.environ['HID_FIXTURE_UID']); group = int(os.environ['HID_FIXTURE_GID'])
def account_open(allowed):
    program = r'''
import errno, os, sys
node, uid, gid, allowed = sys.argv[1:]
if os.geteuid() == 0:
    os.setgroups([]); os.setgid(int(gid)); os.setuid(int(uid))
try:
    fd = os.open(node, os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
except OSError as error:
    assert allowed == 'no' and error.errno in (errno.EACCES, errno.EPERM), error
else:
    os.close(fd); assert allowed == 'yes', 'ungranted device could be opened'
print('account-open-checked')
'''
    result = subprocess.run([sys.executable, '-I', '-B', '-c', program, node, str(account), str(group), 'yes' if allowed else 'no'], capture_output=True, text=True, timeout=remaining())
    assert result.returncode == 0 and result.stdout.strip() == 'account-open-checked', result.stderr
def request(code):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(remaining())
        stream.connect('/run/seeddesk-privileged/control')
        assert struct.unpack('iII', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[1] == 0
        header = struct.pack('<4sB3xiQ', b'SDV1', code, 0x5678f055, 0)
        assert stream.sendmsg([header], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [fd]))]) == len(header)
        result = stream.recv(1)
        assert result == b'\x01', f'installed HID operation {code} refused uid={uid}, mount={mount}: {result!r}'
path = f'/proc/self/fd/{fd}'
def acl():
    try: return os.getxattr(path, 'system.posix_acl_access')
    except OSError as error:
        if error.errno == errno.ENODATA: return None
        raise
before, mode = acl(), os.fstat(fd).st_mode & 0o777
try:
    account_open(False)
    request(40)
    account_open(True)
finally:
    try: request(41)
    finally: os.close(fd)
fd = os.open(node, os.O_PATH | os.O_NOFOLLOW | os.O_CLOEXEC)
try:
    account_open(False)
    assert acl() == before and os.fstat(fd).st_mode & 0o777 == mode, 'HID revoke changed the original ACL/mode'
finally: os.close(fd)
print('namespaced-hid-roundtrip-ready')
"""

HID_PROBE = USBIP_DEVICE + HID_CLEANUP + r'''
import os, socket, subprocess, threading, time
seconds, broker, uid, gid, client = sys.argv[2:]
namespace = os.open(f'/proc/{int(broker)}/ns/mnt', os.O_RDONLY | os.O_CLOEXEC)
kernel = server = thread = None
stop = threading.Event()
failures = []
device = UsbIpHid(sys.argv[1])
def read_exact(count):
    data = b''
    while len(data) < count:
        server.settimeout(remaining())
        part = server.recv(count - len(data))
        if not part:
            raise EOFError('USB/IP kernel socket closed')
        data += part
    return data
def serve():
    try:
        while not stop.is_set():
            header = read_exact(48)
            command, sequence, devid, direction, endpoint = struct.unpack('>IIIII', header[:20])
            length = struct.unpack('>i', header[24:28])[0] if command == 1 else 0
            assert 0 <= length <= 4096
            payload = read_exact(length) if command == 1 and direction == 0 else b''
            response = device.exchange(header, payload)
            if response is not None:
                server.sendall(response)
    except Exception as error:
        if not stop.is_set(): failures.append(repr(error))
try:
    subprocess.run(['modprobe', 'vhci-hcd'], check=True, timeout=remaining())
    subprocess.run(['modprobe', 'usbhid'], check=True, timeout=remaining())
    free = [int(row[1]) for row in ports() if row[0] == 'hs' and int(row[2]) == 4]
    assert free, 'USB/IP virtual controller has no free USB2 port'
    port, devid = free[0], int(sys.argv[1].rsplit('-', 1)[1][:8], 16) or 1
    marker = Path('/run') / (sys.argv[1] + '.usbip-port')
    pending = marker.with_name(marker.name + '.new')
    pending.write_text(json.dumps({'port': port, 'device': devid}))
    pending.replace(marker)
    kernel, server = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    thread = threading.Thread(target=serve)
    thread.start()
    (controller / 'attach').write_text(f'{port} {kernel.fileno()} {devid} 3\n')  # atomic-write: exempt USB/IP kernel control attaches the private fixture socket in place
    node = None
    while node is None:
        remaining()
        assert not failures, failures
        for entry in Path('/sys/class/hidraw').glob('hidraw*'):
            lines = (entry / 'device/uevent').read_text().splitlines()
            if any(line.upper() == 'HID_ID=0003:0000F055:00005678' for line in lines):
                candidate = Path('/dev') / entry.name
                if candidate.exists(): node = candidate; break
        if node is None: time.sleep(min(0.02, remaining()))
    os.chmod(node, 0o600)
    env = dict(os.environ, HID_FIXTURE_UID=uid, HID_FIXTURE_GID=gid)
    for peer in ('0', uid):
        result = subprocess.run([sys.executable, '-I', '-B', '-c', client, str(namespace), str(node), peer, gid, str(remaining())], pass_fds=(namespace,), env=env, text=True, capture_output=True, timeout=remaining())
        assert result.returncode == 0 and result.stdout.strip() == 'namespaced-hid-roundtrip-ready', result.stderr
    assert not failures, failures
    print('installed-namespaced-hid-ready')
finally:
    os.close(namespace)
    stop.set()
    try:
        cleanup()
    finally:
        if server is not None:
            try: server.shutdown(socket.SHUT_RDWR)
            except OSError: pass
        if thread is not None:
            thread.join(timeout=max(0, ends - time.monotonic()))
            assert not thread.is_alive(), 'USB/IP server did not stop'
        if server is not None: server.close()
        if kernel is not None: kernel.close()
'''


class SyntheticUsbHid:
    """One USB/IP port whose independent retirement covers a failed transport."""

    def __init__(self, guest):
        self.guest = guest
        self.name = 'seeddesk-hid-' + uuid.uuid4().hex

    def verify(self, deadline):
        recipe = selected_guest_recipe()
        with operation_scope(deadline, guest=self.guest):
            broker = self.guest.ssh('/opt/seeddesk/account-session show -p MainPID --value').stdout.strip()
            if not broker.isdigit() or int(broker) <= 1:
                raise AssertionError('the installed broker has no process for the HID namespace fixture')
            result = self.guest.ssh('sudo /usr/bin/python3 -I -B -c ' + shlex.quote(HID_PROBE) + ' '
                + shlex.join((self.name, str(deadline.remaining), broker, str(recipe.uid), str(recipe.uid), HID_CLIENT)), check=False)
            if result.returncode != 0 or result.stdout.strip() != 'installed-namespaced-hid-ready':
                raise AssertionError('installed namespaced HID grant/revoke failed: ' + result.stderr)

    def retire(self, deadline):
        with operation_scope(deadline, guest=self.guest):
            self.guest.ssh('sudo /usr/bin/python3 -I -B -c ' + shlex.quote(HID_CLEANUP + '\ncleanup()\n') + ' ' + shlex.join((self.name, str(deadline.remaining))))
