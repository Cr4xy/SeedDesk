from __future__ import annotations

HELPER = "/opt/seeddesk/account-session"
#: Account desktop store (`DESKTOP_STATE_PATH` in `account_locations`);
#: hardcoded to keep this helper import-free and kept in sync by `tests/vm/test_account_launch.py`.
DESKTOP_STORE = "/home/seedtest/.local/share/seeddesk/runtime/data/state/desktop.json"
#: The schema of that store (src/compositor/generation/worker.rs).
DESKTOP_STORE_SCHEMA = 2
#: Idle deadlines zeroed in VM launches: an unconfigured guest blanks and locks after 300 s
#: without input, breaking subsequent picks after long harness waits.
IDLE_POWER = ("blank_ac_seconds", "blank_battery_seconds", "off_ac_seconds",
              "off_battery_seconds", "suspend_ac_seconds", "suspend_battery_seconds")
#: Minimal generation matching non-defaulted `PersistentState` fields
#: (`crates/seeddesk-desktop/src/desktop/state.rs`,
#: checked by `scripts/idle_clock_check.py`); created pre-session because nothing else disables idle
#: deadlines.
REQUIRED_GENERATION = {"hidden_bars": []}


def _quote(value):
    return "'" + value.replace("'", "'\"'\"'") + "'"


def launch_in_parallel(command, fault=None, *, project_root='/home/seedtest/SeedDesk'):
    settings = {"fault": fault}
    # Creates each missing directory level individually so private modes apply per level
    # (`parents=True` uses the guest account umask); inlined to keep this module pure construction.
    update = """import json, os
from pathlib import Path
p=Path('/home/seedtest/.local/share/seeddesk/runtime/vm-launch-settings.json')
for level in reversed((p.parent, *p.parent.parents[:3])):
    try:
        level.mkdir(mode=0o700)
    except FileExistsError:
        pass
v=json.loads(p.read_text()) if p.exists() else {}
v.update(SETTINGS)
t=p.with_name(p.name+'.new')
with t.open('w') as stream:
    os.fchmod(stream.fileno(), 0o600)
    json.dump(v, stream)
t.replace(p)
s=Path(STORE)
for level in reversed((s.parent, *s.parent.parents[:1])):
    try:
        level.mkdir(mode=0o700)
    except FileExistsError:
        pass
d=json.loads(s.read_text()) if s.exists() else {'schema': SCHEMA, 'displays': []}
g=d.get('generation')
g=d['generation']=g if isinstance(g, dict) else REQUIRED
g['lock_after_seconds']=0
w=g.get('power')
w=g['power']=w if isinstance(w, dict) else {}
w.update(dict.fromkeys(IDLE, 0))
t=s.with_name(s.name+'.new')
with t.open('w') as stream:
    os.fchmod(stream.fileno(), 0o600)
    json.dump(d, stream)
t.replace(s)
""".replace('SETTINGS', repr(settings)).replace('STORE', repr(DESKTOP_STORE)).replace(
        'SCHEMA', repr(DESKTOP_STORE_SCHEMA)).replace('IDLE', repr(IDLE_POWER)).replace(
        'REQUIRED', repr(REQUIRED_GENERATION))
    # Full credential drop precedes both the settings write and real launch.
    command = ('python3 -c ' + _quote(update) + ' && ' + command
               + ' && /usr/bin/python3 ' + HELPER + ' capture')
    return ('sudo /usr/bin/python3 ' + HELPER + ' launch ' + _quote(command)
            + ' --project-root ' + _quote(project_root))
