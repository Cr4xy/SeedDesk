"""Bounded, read-only failure diagnostics; none of these observations is a verdict."""

import json
from pathlib import Path
import shlex

from . import account_locations


PUBLICATION_STATE = r'''
import json, os, pathlib, stat, sys
paths = json.loads(sys.argv[1])
rows = {}
for name in paths:
    for path in reversed(pathlib.Path(name).parents):
        rows.setdefault(str(path), None)
    rows.setdefault(name, None)
for name in rows:
    path = pathlib.Path(name)
    try:
        info = path.lstat()
        value = {'uid':info.st_uid, 'gid':info.st_gid, 'mode':oct(stat.S_IMODE(info.st_mode)),
                 'device':info.st_dev, 'inode':info.st_ino, 'size':info.st_size, 'links':info.st_nlink}
        if stat.S_ISREG(info.st_mode):
            for label, access in [('read',os.O_RDONLY), ('read_write',os.O_RDWR)]:
                try:
                    fd = os.open(path, access | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
                    os.close(fd)
                    value[label] = 'opened without creating or writing'
                except OSError as error:
                    value[label] = {'errno':error.errno, 'error':str(error)}
        rows[name] = value
    except OSError as error:
        rows[name] = {'errno':error.errno, 'error':str(error)}
print(json.dumps({'observing_uid':os.getuid(), 'paths':rows}, sort_keys=True))
'''


RENDERER_JOURNAL = r'''
import datetime, json, os, pathlib, subprocess, time
fields = ('_PID','_EXE','_COMM','SYSLOG_IDENTIFIER','_TRANSPORT','MESSAGE',
          '__REALTIME_TIMESTAMP','__MONOTONIC_TIMESTAMP','_SOURCE_REALTIME_TIMESTAMP')
now = datetime.datetime.now(datetime.timezone.utc)
since = now - datetime.timedelta(hours=2)
pids = []
for path in pathlib.Path('/proc').iterdir():
    if not path.name.isdecimal():
        continue
    try:
        executable = os.readlink(path/'exe').removesuffix(' (deleted)')
        uid = next(line.split()[1] for line in (path/'status').read_text().splitlines() if line.startswith('Uid:'))
        if uid == '1000' and pathlib.Path(executable).name in ('app-gpu-canary','seeddesk-app-gpu-canary','gpu-canary'):
            pids.append(path.name)
    except (OSError, StopIteration):
        pass
all_pids = sorted(pids, key=int)
pids = all_pids[:32]
result = {'observational_only':True, 'since':since.isoformat(), 'until':now.isoformat(),
          'observed_canary_pids':pids, 'entries':[], 'queries':[], 'truncated':len(all_pids)>len(pids)}
ends = time.monotonic() + 20
def query(pid, identifier=None):
    args = ['journalctl','-b','--no-pager','-o','json','-n','32','--grep=GPU rendering',
            '--since='+since.isoformat(), '--until='+now.isoformat(), '_UID=1000', '_PID='+pid,
            '--output-fields='+','.join(fields)]
    if identifier is not None:
        args.append('SYSLOG_IDENTIFIER='+identifier)
    remaining = ends - time.monotonic()
    if remaining <= 0:
        result['truncated'] = True
        return []
    try:
        response = subprocess.run(args, capture_output=True, timeout=min(15, remaining))
    except subprocess.TimeoutExpired:
        result['queries'].append({'pid':pid, 'identifier':identifier, 'error':'diagnostic collection deadline'})
        result['truncated'] = True
        return []
    result['queries'].append({'pid':pid, 'identifier':identifier, 'exit_status':response.returncode,
                              'stderr':response.stderr[:2048].decode(errors='replace')})
    if len(response.stdout)>262144:
        result['truncated'] = True
        return []
    records = []
    for line in response.stdout.splitlines():
        try:
            entry = json.loads(line)
        except ValueError:
            result['truncated'] = True
            continue
        if not isinstance(entry,dict):
            continue
        records.append({key:entry[key] for key in fields if key in entry})
    return records
for pid in pids:
    # Discover the stream's actual identifier, then collect that exact pid and
    # identifier in the fixed window; never infer the identifier from short output.
    discovered = query(pid)
    identifiers = sorted({row['SYSLOG_IDENTIFIER'] for row in discovered
                          if isinstance(row.get('SYSLOG_IDENTIFIER'),str)})[:8]
    for identifier in identifiers:
        result['entries'].extend(query(pid, identifier))
    if not identifiers:
        result['entries'].extend(discovered)
while len(json.dumps(result).encode())>262144:
    # Query metadata can also be large; the bound applies to the whole file.
    if result['entries']:
        result['entries'].pop()
    else:
        result['queries'].pop()
    result['truncated'] = True
print(json.dumps(result, sort_keys=True))
'''


def publication_state_command():
    names = ('PRIVATE_ROOT', 'ARTIFACT_DIRECTORY', 'STAGED_DIRECTORY',
             'GENERATION_CATALOG_DIRECTORY', 'CANONICAL_GENERATION_PATH', 'LAUNCH_OPERATION_LOCK_PATH')
    paths = [account_locations.resolve(name) for name in names]
    paths.extend((str(Path(paths[0]) / account_locations.resolve('RUNTIME_LAYOUT_RECEIPT_NAME')),
                  str(Path(paths[1]) / account_locations.resolve('ACCOUNT_ARTIFACT_NONCE_NAME'))))
    return shlex.join(['python3', '-B', '-c', PUBLICATION_STATE, json.dumps(paths)])


def renderer_journal_command():
    return shlex.join(['sudo', 'python3', '-B', '-c', RENDERER_JOURNAL])
