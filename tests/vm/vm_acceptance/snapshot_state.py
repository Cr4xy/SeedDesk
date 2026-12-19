"""Bounded guest-side identity and tmpfs challenge used by snapshot fences."""
from __future__ import annotations

import json
import shlex


PROBE_SOURCE = r'''
import json, os, pathlib, stat, subprocess, sys, tempfile, time
nonce, manifest, challenge, write = sys.argv[1:]
if any(len(value) != 32 or any(c not in '0123456789abcdef' for c in value) for value in (nonce, challenge)):
    raise RuntimeError('invalid snapshot identity')
if len(manifest) != 64 or any(c not in '0123456789abcdef' for c in manifest):
    raise RuntimeError('invalid snapshot manifest')
if subprocess.check_output(['findmnt', '-n', '-o', 'FSTYPE', '-T', '/run'], text=True).strip() != 'tmpfs':
    raise RuntimeError('snapshot marker requires guest tmpfs')
path = pathlib.Path('/run/seeddesk-vm-snapshot-' + nonce + '.json')
def identity():
    boot = pathlib.Path('/proc/sys/kernel/random/boot_id').read_text().strip()
    values = dict(line.split('=', 1) for line in subprocess.check_output([
        '/opt/seeddesk/account-session', 'show', '-p', 'ActiveState', '-p', 'MainPID',
        '-p', 'ActiveEnterTimestampMonotonic'], text=True).splitlines())
    pid = int(values['MainPID'])
    ticks = '0' if pid == 0 else pathlib.Path('/proc/' + str(pid) + '/stat').read_text().rpartition(')')[2].split()[19]
    return [boot, values['ActiveState'], str(pid), ticks, values['ActiveEnterTimestampMonotonic']]
before = identity()
low = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
if write == '1':
    descriptor, temporary = tempfile.mkstemp(prefix='.seeddesk-snapshot-', dir='/run')
    try:
        with os.fdopen(descriptor, 'w') as output:
            json.dump({'snapshot': nonce, 'manifest': manifest, 'challenge': challenge}, output)
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary): os.unlink(temporary)
if not stat.S_ISREG(path.lstat().st_mode):
    raise RuntimeError('snapshot marker is not a regular file')
with path.open('rb') as stream: encoded = stream.read(4097)
if len(encoded) > 4096: raise RuntimeError('snapshot marker exceeds its bound')
marker = json.loads(encoded)
realtime = time.time_ns()
high = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
after = identity()
if before != after: raise RuntimeError('guest identity changed inside its snapshot probe')
print(json.dumps({'identity': before, 'uptime_before_ns': low, 'uptime_after_ns': high,
                  'realtime_ns': realtime, 'marker': marker}, separators=(',', ':')))
'''


def probe(guest, nonce: str, manifest: str, challenge: str, *, write=False):
    command = "sudo python3 -c " + shlex.quote(PROBE_SOURCE) + " " + " ".join(
        shlex.quote(value) for value in (nonce, manifest, challenge, "1" if write else "0")
    )
    result = guest.ssh_in_isolated_login(command)
    value = json.loads(result.stdout)
    if (not isinstance(value, dict) or not isinstance(value.get("identity"), list)
            or len(value["identity"]) != 5 or any(type(item) is not str for item in value["identity"])
            or any(type(value.get(name)) is not int or value[name] < 0
                   for name in ("uptime_before_ns", "uptime_after_ns", "realtime_ns"))
            or value["uptime_before_ns"] > value["uptime_after_ns"]
            or value.get("marker") != {"snapshot": nonce, "manifest": manifest, "challenge": challenge}):
        raise RuntimeError("guest snapshot identity or memory challenge did not match")
    return value
