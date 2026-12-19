"""Mount/bytes witness run in an ordinary launched terminal shell using fixture-supplied confirmed
paths. Never enumerates the FUSE tree, changes namespaces, opens USB, or treats unreadable files as
empty.
"""
import base64
import binascii

NAMESPACE_PROBE = r'''
import base64, errno, json, math, os, signal, stat, sys
from select import select
from time import monotonic
from pathlib import PurePosixPath

request = json.loads(sys.argv[1])
if type(request) is not dict or set(request) != {'allocation', 'bridge_root', 'mapped_root', 'paths', 'absent', 'seconds'}:
    raise RuntimeError('invalid MTP namespace probe request')
seconds = request['seconds']
if type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0:
    raise RuntimeError('invalid inherited MTP namespace allowance')
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
expires = monotonic() + seconds
nonce = request['allocation']
if type(nonce) is not str or len(nonce) != 32 or any(c not in '0123456789abcdef' for c in nonce):
    raise RuntimeError('invalid MTP namespace allocation')

def absolute(value):
    if (type(value) is not str or not value.startswith('/') or len(value.encode()) > 4096
            or '\0' in value or any(part in ('', '.', '..') for part in value.split('/')[1:])):
        raise RuntimeError('invalid confirmed MTP path')
    return PurePosixPath(value)

bridge, mapped = absolute(request['bridge_root']), absolute(request['mapped_root'])
mapped.relative_to(bridge)
paths = request['paths']
absent = request['absent']
if type(absent) is not bool or type(paths) is not list or not (len(paths) == 0 if absent else 0 < len(paths) <= 8):
    raise RuntimeError('invalid finite MTP payload set')
for path in paths:
    if (type(path) is not str or not path or len(path.encode()) > 4096
            or '\0' in path or any(part in ('', '.', '..') for part in path.split('/'))):
        raise RuntimeError('invalid enumerated MTP payload path')
if len(set(paths)) != len(paths):
    raise RuntimeError('ambiguous MTP payload set')

def mount_text(value):
    answer, index = '', 0
    escapes = {'040': ' ', '011': '\t', '012': '\n', '134': '\\'}
    while index < len(value):
        if value[index] == '\\':
            code = value[index + 1:index + 4]
            if code not in escapes:
                raise RuntimeError('malformed kernel mountinfo escape')
            answer += escapes[code]
            index += 4
        else:
            answer += value[index]
            index += 1
    return answer

def current_bridge():
    with open('/proc/self/mountinfo', 'rb') as stream:
        document = stream.read(1024 * 1024 + 1)
    if len(document) > 1024 * 1024:
        raise RuntimeError('namespace mount evidence exceeded its bound')
    mounts = []
    for line in document.decode('utf-8', 'strict').splitlines():
        before, separator, after = line.partition(' - ')
        left, right = before.split(), after.split()
        if not separator or len(left) < 6 or len(right) != 3:
            raise RuntimeError('incomplete kernel mountinfo record')
        if mount_text(left[4]) == str(bridge):
            if not left[0].isdigit() or not left[1].isdigit():
                raise RuntimeError('invalid bridge kernel mount identity')
            mounts.append({'id': int(left[0]), 'parent': int(left[1]), 'device': left[2],
                           'root': mount_text(left[3]), 'target': mount_text(left[4]),
                           'options': left[5].split(','), 'filesystem': right[0],
                           'source': mount_text(right[1]), 'super_options': right[2].split(',')})
    if len(mounts) != 1:
        raise RuntimeError('the confirmed bridge has no unique mount in this app namespace')
    mount = mounts[0]
    if ('rw' not in mount['options'] or 'ro' in mount['options']
            or not (mount['filesystem'] == 'fuse' or mount['filesystem'].startswith('fuse.'))):
        raise RuntimeError('the ordinary app did not see the writable FUSE bridge')
    return mount

mount = current_bridge()


if absent:
    # Native unmount completion and the independent FUSE tracker settle
    # separately. Every read names this exact confirmed root; only ENOENT
    # completes absence. A pause follows observed presence and grants no
    # readiness, and never extends the inherited stall allowance.
    while True:
        remaining = expires - monotonic()
        if remaining <= 0:
            raise RuntimeError('the disconnected logical mount remained visible for its inherited allowance')
        try:
            held = os.open(str(mapped), os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        except OSError as error:
            if error.errno != errno.ENOENT:
                raise
            descriptor = None
            break
        else:
            os.close(held)
        select([], [], [], min(0.1, remaining))
else:
    descriptor = os.open(str(mapped), os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)

payloads = {}
try:
    for path in paths:
        directories = []
        parent = descriptor
        try:
            parts = path.split('/')
            for part in parts[:-1]:
                parent = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
                directories.append(parent)
            source = os.open(parts[-1], os.O_RDONLY | os.O_NOFOLLOW, dir_fd=parent)
            try:
                before = os.fstat(source)
                if not stat.S_ISREG(before.st_mode) or not 0 <= before.st_size <= 8192:
                    raise RuntimeError('the enumerated MTP payload is not a bounded regular file')
                content = bytearray()
                while len(content) <= 8192:
                    chunk = os.read(source, min(4096, 8193 - len(content)))
                    if not chunk:
                        break
                    content.extend(chunk)
                after = os.fstat(source)
                if (len(content) != before.st_size or len(content) > 8192
                        or (before.st_dev, before.st_ino, before.st_size) !=
                           (after.st_dev, after.st_ino, after.st_size)):
                    raise RuntimeError('the actual MTP payload changed or exceeded its bound while read')
                payloads[path] = base64.b64encode(content).decode('ascii')
            finally:
                os.close(source)
        finally:
            for child in reversed(directories):
                os.close(child)
finally:
    if descriptor is not None:
        os.close(descriptor)

if current_bridge() != mount:
    raise RuntimeError('the original read-only bridge changed during the ordinary client probe')

print(json.dumps({'allocation': nonce, 'mount_namespace': os.stat('/proc/self/ns/mnt').st_ino,
                  'bridge': mount, 'mapped_root': str(mapped), 'payloads': payloads,
                  'logical_absent': absent}, separators=(',', ':')))
'''


def validate_namespace_probe(value, *, allocation, bridge_root, mapped_root, payloads, expect_absence=False):
    """Joins the witness output to independent fixture originals. Numeric mount IDs are
    namespace-local, so cross-client equivalence uses kernel superblock device, root, and target
    rather than assuming equal mount IDs.
    """
    if (type(value) is not dict or set(value) !=
            {"allocation", "mount_namespace", "bridge", "mapped_root", "payloads", "logical_absent"}
            or value["allocation"] != allocation or value["mapped_root"] != mapped_root
            or type(value["logical_absent"]) is not bool or value["logical_absent"] != expect_absence
            or (expect_absence and payloads)
            or type(value["mount_namespace"]) is not int or value["mount_namespace"] <= 0):
        raise RuntimeError("the namespace probe has no exact completed allocation")
    bridge = value["bridge"]
    if (type(bridge) is not dict or set(bridge) !=
            {"id", "parent", "device", "root", "target", "options", "filesystem", "source", "super_options"}
            or type(bridge["id"]) is not int or bridge["id"] <= 0
            or type(bridge["parent"]) is not int or bridge["parent"] <= 0
            or bridge["target"] != bridge_root
            or any(type(bridge[key]) is not str or not bridge[key] or len(bridge[key].encode()) > 4096
                   for key in ("device", "root", "target", "filesystem", "source"))
            or any(type(bridge[key]) is not list or not bridge[key] or len(bridge[key]) > 128
                   or any(type(flag) is not str or not flag or len(flag) > 128 for flag in bridge[key])
                   or len(set(bridge[key])) != len(bridge[key]) for key in ("options", "super_options"))
            or "rw" not in bridge["options"] or "ro" in bridge["options"]
            or not (bridge["filesystem"] == "fuse" or bridge["filesystem"].startswith("fuse."))):
        raise RuntimeError("the app witness is not the exact writable FUSE bridge")
    parts = bridge["device"].split(":")
    if len(parts) != 2 or any(not part.isdecimal() for part in parts):
        raise RuntimeError("the bridge has no kernel superblock identity")
    actual = value["payloads"]
    if type(actual) is not dict or set(actual) != set(payloads):
        raise RuntimeError("the app witness does not contain the complete selected payload set")
    for path, expected in payloads.items():
        encoded = actual[path]
        if type(encoded) is not str or len(encoded) > 12000:
            raise RuntimeError("the app witness contains an invalid payload")
        try:
            content = base64.b64decode(encoded, validate=True)
        except (binascii.Error, ValueError) as error:
            raise RuntimeError("the app witness contains an invalid payload") from error
        if content != expected:
            raise AssertionError("the ordinary app did not read the independent MTP fixture bytes")
    return (bridge["device"], bridge["root"], bridge["target"], bridge["filesystem"], bridge["source"])
