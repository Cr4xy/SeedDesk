"""Independent DDC ACL fixtures; all files and device state are injected."""
import json
from pathlib import Path
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]


_PRELUDE = r"""
import importlib.util, json, os, stat, struct, sys, tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module
for name in ('atomic_file', 'lock_context'):
    load(name, Path(sys.argv[2]) / (name + '.py'))
atomic_file = sys.modules['atomic_file']
a = load(sys.argv[3], sys.argv[1])
uid = 1234
def encode(entries):
    return struct.pack('<I', 2) + b''.join(struct.pack('<HHI', *entry) for entry in entries)
before_entries = [(a.USER_OBJ, 6, a.UNDEFINED), (a.USER, 4, 789),
                  (a.GROUP_OBJ, 6, a.UNDEFINED), (a.MASK, 6, a.UNDEFINED), (a.OTHER, 0, a.UNDEFINED)]
"""


class DdcAclTests(unittest.TestCase):
    def check(self, fixture_name, program):
        result = subprocess.run(
            ["/usr/bin/python3", "-I", "-B", "-c", _PRELUDE + program,
             str(ROOT / "package/ddc/access.py"), str(ROOT / "scripts"), fixture_name],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_account_acl_grants_preserve_admin_entries_masks_and_removal_changes(self):
        result = self.check("ddc_access_fixture", r"""
before = before_entries
raw = encode(before)
granted = a.grant_acl(raw, 0o660, uid)
assert a.acl_entries(granted, 0o660) == [before[0], before[1], (a.USER, 6, uid), *before[2:]]
assert a.grant_acl(granted, 0o660, uid) is None
for permissions in (0, 4):
    admin = encode([before[0], (a.USER, permissions, uid), *before[2:]])
    assert a.grant_acl(admin, 0o660, uid) is None
limited = encode([before[0], before[1], before[2], (a.MASK, 4, a.UNDEFINED), before[4]])
assert a.grant_acl(limited, 0o640, uid) is None
assert a.grant_acl(None, 0o640, uid) is None
simple = a.grant_acl(None, 0o660, uid)
assert (a.MASK, 6, a.UNDEFINED) in a.acl_entries(simple, 0o660)
saved = {'granted': granted.hex(), 'before': raw.hex()}
assert a.restore_acl(granted, saved) == (True, raw)
assert a.restore_acl(limited, saved) == (False, raw)
assert a.restore_acl(simple, {'granted': simple.hex(), 'before': None}) == (True, None)
for invalid in (b'', b'\x01' * 28, encode([*before, before[0]])):
    try: a.grant_acl(invalid, 0o660, uid)
    except ValueError: pass
    else: raise AssertionError('accepted malformed ACL')
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    def connector(name, bus, status='connected'):
        actual = root / 'sys/devices/gpu' / name
        adapter = root / 'sys/devices/gpu' / ('i2c-' + str(bus))
        actual.mkdir(parents=True, exist_ok=True)
        adapter.mkdir(parents=True, exist_ok=True)
        classes = root / 'sys/class/drm'
        classes.mkdir(parents=True, exist_ok=True)
        (classes / name).symlink_to(actual)
        (actual / 'ddc').symlink_to(adapter)
        atomic_file.write_bytes(actual / 'status', (status + '\n').encode())
        device = root / 'sys/class/i2c-dev' / ('i2c-' + str(bus))
        device.mkdir(parents=True, exist_ok=True)
        if not (device / 'device').exists(): (device / 'device').symlink_to(adapter)
    connector('card0-DP-1', 2)
    connector('card0-eDP-1', 3)
    connector('card0-HDMI-A-1', 4, 'disconnected')
    assert a.connected_buses(root) == {2}
    connector('card0-DP-2', 2)
    assert a.connected_buses(root) == set()
print(json.dumps({'existing_admin_entries_preserved':True, 'mask_unchanged':True, 'revokes_only_unchanged_grant':True, 'connector_scope':True}))
""")
        self.assertEqual(result, {'existing_admin_entries_preserved': True, 'mask_unchanged': True, 'revokes_only_unchanged_grant': True, 'connector_scope': True})

    def test_reconciliation_retains_admin_withdrawals_and_leaves_ambiguous_grants_read_only(self):
        result = self.check("ddc_reconcile_fixture", r"""
before = encode(before_entries)
edited = encode([before_entries[0], (a.USER, 6, 789), *before_entries[2:]])

class Fixture:
    def __init__(self, initial):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.device = self.root / 'device-1'
        self.device.touch()
        self.device.chmod(0o660)
        self.current = initial
        self.writes = []
        self.fds = set()
        real_lstat = Path.lstat
        def lstat(path):
            result = real_lstat(path)
            if path == self.root / a.STATE:
                # Inject root custody for this fixture's private directory;
                # all actual files and locks remain inside the temporary tree.
                return SimpleNamespace(st_mode=stat.S_IFDIR | 0o700, st_uid=0)
            return result
        def node(root, bus):
            assert root == self.root and bus == 2
            fd = os.open(self.device, os.O_RDONLY | os.O_CLOEXEC)
            self.fds.add(fd)
            return fd
        def get(fd):
            assert fd in self.fds
            return self.current
        def set_acl(fd, name, value):
            assert fd in self.fds and name == a.ACL
            self.current = value
            self.writes.append(('set', value))
        def remove_acl(fd, name):
            assert fd in self.fds and name == a.ACL
            self.current = None
            self.writes.append(('remove', None))
        self.patches = [patch.object(Path, 'lstat', lstat), patch.object(a, 'account', lambda _: uid),
                        patch.object(a, 'connected_buses', lambda _: {2}), patch.object(a, 'node', node),
                        patch.object(a, 'get_acl', get), patch.object(a.os, 'setxattr', set_acl),
                        patch.object(a.os, 'removexattr', remove_acl),
                        patch.object(a.lock_context, 'publish_exclusive_context', lambda *_: None)]
    def __enter__(self):
        for patcher in self.patches: patcher.start()
        return self
    def __exit__(self, *_):
        for patcher in reversed(self.patches): patcher.stop()
        self.temporary.cleanup()
    def reconcile(self, mode):
        a.reconcile(self.root, mode)
    def record(self):
        return json.loads((self.root / a.STATE / 'grants.json').read_text())
    def save_record(self, record):
        a.save(self.root / a.STATE, record)

cases = 0
for initial in (None, before):
    for withdrawal in (initial, edited):
        with Fixture(initial) as fixture:
            fixture.reconcile('configure')
            granted = fixture.current
            assert granted != initial and len(fixture.writes) == 1
            assert fixture.record()['entries']['2'].get('state', 'granted') == 'granted'
            fixture.current = withdrawal  # Inject an administrator's edit.
            fixture.writes.clear()
            for mode in ('device', 'configure', 'device', 'configure', 'remove', 'device', 'configure'):
                fixture.reconcile(mode)
                assert fixture.current == withdrawal and fixture.writes == []
                assert fixture.record()['entries']['2']['state'] == 'withdrawn'
            # Even a later administrator grant must not become ours to revoke.
            fixture.current = granted
            fixture.reconcile('remove')
            assert fixture.current == granted and fixture.writes == []
            cases += 1
for phase in ('pending', 'legacy'):
    for installed in (False, True):
        with Fixture(before) as fixture:
            fixture.reconcile('configure')
            record = fixture.record()
            if phase == 'pending': record['entries']['2']['state'] = 'pending'
            else: record['entries']['2'].pop('state')
            fixture.save_record(record)
            if not installed: fixture.current = before
            unchanged = fixture.current
            fixture.writes.clear()
            for mode in ('device', 'configure', 'remove', 'configure'):
                fixture.reconcile(mode)
                assert fixture.current == unchanged and fixture.writes == []
                assert fixture.record()['entries']['2']['state'] == 'withdrawn'
            cases += 1
for initial in (None, before):
    with Fixture(initial) as fixture:
        fixture.reconcile('configure')
        fixture.writes.clear()
        fixture.reconcile('remove')
        assert fixture.current == initial and len(fixture.writes) == 1
        assert fixture.record()['entries'] == {}
        cases += 1
with Fixture(before) as fixture:
    fixture.reconcile('configure')
    fixture.current = edited
    fixture.reconcile('device')
    assert fixture.record()['entries']['2']['state'] == 'withdrawn'
    # A genuinely different node can receive its own grant; retain the old
    # fixture file so inode reuse cannot make this assertion timing-dependent.
    fixture.device = fixture.root / 'device-2'
    fixture.device.touch()
    fixture.device.chmod(0o660)
    fixture.writes.clear()
    fixture.reconcile('configure')
    assert len(fixture.writes) == 1 and fixture.record()['entries']['2']['state'] == 'granted'
    cases += 1
print(json.dumps({'reconcile_cases':cases,'administrator_withdrawal_preserved':True,'ambiguous_grants_read_only':True}))
""")
        self.assertEqual(result, {'reconcile_cases': 11, 'administrator_withdrawal_preserved': True, 'ambiguous_grants_read_only': True})
