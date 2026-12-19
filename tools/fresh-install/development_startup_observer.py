"""Bounded, read-only startup evidence beside a manual native command.

This is a sibling of the observed command, so its CPU and output cannot count
as command progress. Only QEMU descendants of that command may be contacted.
No QMP, input, activation, assertion, admission or acceptance operation is used.
"""

import argparse
import json
import os
from pathlib import Path
import re
import select
import shlex
import signal
import subprocess
import sys
import time

STREAM_BYTES = 8 * 1024 * 1024
SAMPLE_COUNT = 900
PROCESS_LIMIT = 24
THREAD_LIMIT = 32


def read(path, limit=4096):
    try:
        with path.open('rb') as source:
            return source.read(limit).decode(errors='replace')
    except OSError as error:
        return {'unavailable': str(error)[:256]}


def processes(proc=Path('/proc')):
    rows = {}
    for path in proc.iterdir():
        if not path.name.isdecimal():
            continue
        try:
            value = (path / 'stat').read_text()
            fields = value[value.rfind(')') + 2:].split()
            rows[int(path.name)] = dict(pid=int(path.name), ppid=int(fields[1]),
                state=fields[0], start_ticks=int(fields[19]),
                cpu_ticks=int(fields[11]) + int(fields[12]))
        except (OSError, ValueError, IndexError):
            continue
    return rows


def descendants(rows, root):
    selected = {root}
    while True:
        added = {pid for pid, row in rows.items() if row['ppid'] in selected} - selected
        if not added:
            return selected
        selected.update(added)


def qemu_facts(pid, row, proc=Path('/proc')):
    try:
        executable = os.readlink(proc / str(pid) / 'exe')
        if Path(executable).name != 'qemu-system-x86_64':
            return None
        words = (proc / str(pid) / 'cmdline').read_bytes().decode().strip('\0').split('\0')
        def argument(name):
            return words[words.index(name) + 1]
        port = re.search(r'hostfwd=tcp:127\.0\.0\.1:(\d+)-:22(?:,|$)', argument('-netdev'))
        shares = [words[index + 1] for index, word in enumerate(words[:-1]) if word == '-virtfs']
        payload = next(value for value in shares if 'mount_tag=seeddesk-artifacts,' in value)
        path = re.search(r'(?:^|,)path=([^,]+)', payload)
        if port is None or path is None:
            return None
        return dict(row, executable=executable, port=int(port[1]),
                    work=str(Path(path[1]).parent), vcpus=int(argument('-smp')),
                    memory_mib=int(argument('-m')))
    except (OSError, ValueError, IndexError, StopIteration):
        return None


def selected_guests(guests, owned, job, proc=Path('/proc')):
    """
    Narrow guest observation via inherited SEEDDESK_JOB_ID; read only enough environ to match that
    field and never retain env.
    Missing identity means no contact, never a broader match.
    """
    selected = []
    expected = ('SEEDDESK_JOB_ID=' + job).encode() if job else None
    for facts in guests:
        if facts['pid'] not in owned:
            continue
        if expected is not None:
            try:
                with (proc / str(facts['pid']) / 'environ').open('rb') as source:
                    # Require the terminating separator too; a truncated field
                    # cannot turn a longer identity into an exact match.
                    fields = source.read(131072).split(b'\0')[:-1]
                if expected not in fields:
                    continue
            except OSError:
                continue
        selected.append(facts)
    return selected


def probe(command):
    try:
        result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True,
                                text=True, timeout=1)
        return {'exit_status': result.returncode, 'stdout': result.stdout[:8192],
                'stderr': result.stderr[:1024]}
    except (OSError, subprocess.TimeoutExpired) as error:
        return {'unavailable': str(error)[:256]}


def guest_processes(rows, identities, proc=Path('/proc')):
    selected = set()
    executable_paths = {}
    for pid in rows:
        try:
            executable = os.readlink(proc / str(pid) / 'exe')
            if Path(executable).name.startswith('seeddesk'):
                selected.add(pid)
                executable_paths[pid] = executable
        except OSError:
            pass
    for pid in tuple(selected):
        selected.update(descendants(rows, pid))
    result = []
    for pid in sorted(selected)[:PROCESS_LIMIT]:
        path = proc / str(pid)
        try:
            executable = executable_paths.get(pid) or os.readlink(path / 'exe')
            metadata = (path / 'exe').stat()
            identity = (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns)
            if identity not in identities:
                identities[identity] = (probe(['readelf', '-p', '.seeddesk_build_id', str(path / 'exe')])
                    if Path(executable).name.startswith('seeddesk') else None)
            tasks = sorted((path / 'task').iterdir(), key=lambda entry: int(entry.name))
            threads = [{name: read(task / name) for name in ('comm', 'stat', 'wchan', 'syscall', 'stack')}
                       | {'tid': int(task.name)} for task in tasks[:THREAD_LIMIT]]
            result.append(dict(rows[pid], executable=executable, executable_identity=identity,
                build_identity_section=identities[identity], io=read(path / 'io'),
                cgroup=read(path / 'cgroup'), schedstat=read(path / 'schedstat'),
                threads=threads, threads_truncated=len(tasks) > THREAD_LIMIT))
        except OSError:
            continue
    return result, len(selected) > PROCESS_LIMIT


def emit(value):
    print(json.dumps(value), flush=True)


def guest_sample():
    """Run as root in the already-owned disposable nested guest only."""
    monitor = None
    identities = {}
    total = 0
    pending = b''
    def stopped(signum, frame):
        raise KeyboardInterrupt
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, stopped)
    try:
        # Retain seat0 Properties.Get and login1 replies with cookies and sender names: periodic
        # show-seat uses GetAll, so it cannot masquerade as capture_return_session.
        # Sender attribution and absent coverage stay explicit at analysis time.
        monitor = subprocess.Popen(['busctl', '--system', '--json=short',
            '--augment-creds=yes', '--no-pager',
            "--match=type='method_call',path='/org/freedesktop/login1/seat/seat0',"
            "interface='org.freedesktop.DBus.Properties',member='Get',"
            "arg0='org.freedesktop.login1.Seat',arg1='ActiveSession'",
            "--match=type='method_return',sender='org.freedesktop.login1'",
            'monitor'], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        os.set_blocking(monitor.stdout.fileno(), False)
        emit({'schema': 1, 'observations_only': True, 'native_gate_passed': False,
              'samples_limit': SAMPLE_COUNT, 'stream_bytes_limit': STREAM_BYTES,
              'seat_read_attribution': 'monitor sender/cookie; periodic samples are not the exact opener read'})
        for index in range(SAMPLE_COUNT):
            if select.select([sys.stdin], [], [], 0)[0] and not os.read(0, 1):
                break
            began = time.monotonic()
            unit = probe(['systemctl', 'show', 'seeddesk-login@seedtest.service',
                '-p', 'MainPID', '-p', 'ControlPID', '-p', 'ActiveState', '-p', 'SubState',
                '-p', 'Result', '-p', 'ExecMainStartTimestampMonotonic', '-p', 'TimeoutStartUSec'])
            # Detailed threads each second during startup, sparse snapshots
            # otherwise: ready-session rendering must not exhaust the evidence
            # bound before a later deliberately rejected X-server launch.
            detailed = index % 10 == 0 or 'ActiveState=activating\n' in unit.get('stdout', '')
            rows, truncated = guest_processes(processes(), identities) if detailed else ([], False)
            seat = probe(['loginctl', 'show-seat', 'seat0', '-p', 'ActiveSession'])
            sessions = probe(['loginctl', 'list-sessions', '--no-legend', '--no-pager'])
            facts = []
            if sessions.get('exit_status') == 0:
                for line in sessions['stdout'].splitlines()[:8]:
                    identifier = line.split()[0]
                    if re.fullmatch('[A-Za-z0-9]{1,64}', identifier):
                        facts.append({'id': identifier, 'properties': probe(['loginctl', 'show-session', identifier,
                            '-p', 'User', '-p', 'Leader', '-p', 'VTNr', '-p', 'Seat', '-p', 'State',
                            '-p', 'Type', '-p', 'Class', '-p', 'Service', '-p', 'Desktop', '-p', 'TTY'])})
            bus = []
            try:
                pending += os.read(monitor.stdout.fileno(), 65536)
            except BlockingIOError:
                pass
            lines = pending.split(b'\n')
            pending = lines.pop()[-65536:]
            for line in lines[:128]:
                bus.append(line[:8192].decode(errors='replace'))
            record = dict(index=index, unix_ns=time.time_ns(), monotonic_ns=time.monotonic_ns(),
                          processes=rows, processes_truncated=truncated, seat=seat, sessions=facts,
                          process_coverage='sampled' if detailed else 'sparse outside console startup',
                          unit=unit, login1_monitor=bus, monitor_exit=monitor.poll(),
                          monitor_lines_truncated=len(lines) > 128,
                          monitor_line_bytes_truncated=any(len(line) > 8192 for line in lines),
                          sample_seconds=round(time.monotonic() - began, 3))
            encoded = json.dumps(record)
            if total + len(encoded) > STREAM_BYTES:
                emit({'observation_stopped': 'byte bound reached; command continues unchanged'})
                break
            emit(record)
            total += len(encoded)
            time.sleep(max(0, 1 - (time.monotonic() - began)))  # sleep: exempt clock-paced manual measurements; no outcome or readiness is awaited
        else:
            emit({'observation_stopped': 'sample bound reached; command continues unchanged'})
    except KeyboardInterrupt:
        pass
    finally:
        if monitor is not None:
            monitor.terminate()
            try:
                monitor.wait(timeout=2)
            except subprocess.TimeoutExpired:
                monitor.kill()
                monitor.wait()


def ssh_command(root, facts, source):
    work = Path(facts['work'])
    work.resolve().relative_to((root / 'tests/vm/artifacts').resolve())
    known = work / 'known_hosts'
    key = root / 'tests/vm/cache/harness_ed25519'
    for path in (known, key):
        if path.is_symlink() or not path.is_file() or path.stat().st_uid != os.getuid():
            raise ValueError('observer requires the owned harness key and established known_hosts')
    return ['ssh', '-F', '/dev/null', '-q', '-i', str(key), '-p', str(facts['port']), '-o', 'BatchMode=yes',
        '-o', 'IdentitiesOnly=yes', '-o', 'IdentityAgent=none', '-o', 'ControlPath=none',
        '-o', 'StrictHostKeyChecking=yes', '-o', 'HostKeyAlias=seeddesk-vm-guest',
        '-o', 'UserKnownHostsFile=' + str(known), '-o', 'GlobalKnownHostsFile=/dev/null',
        '-o', 'ConnectTimeout=5', '-o', 'ServerAliveInterval=5', '-o', 'ServerAliveCountMax=2',
        'seedtest@127.0.0.1', 'sudo -n python3 -u -B -c ' + shlex.quote(source) + ' --guest-sample']


def close(process):
    # EOF ends the remote loop and reaps its bus monitor. A dead guest or
    # broken transport may instead need local SSH termination; neither ends
    # the job or changes the guest's system services.
    if process.stdin is not None:
        process.stdin.close()
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        process.terminate()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def host_sample(root_pid, records, job=None):
    root = Path.cwd()
    initial = processes().get(root_pid)
    if initial is None:
        return
    # Resume preserves old evidence on disk. Bind this command's stream names
    # to a fresh invocation, not only PID/start ticks from a previous boot.
    invocation = str(time.time_ns())
    boot = read(Path('/proc/sys/kernel/random/boot_id'))
    sys.path.insert(0, str(root / 'scripts'))
    import atomic_file
    atomic_file.write_text(records / 'startup-invocation.json', json.dumps({
        'invocation': invocation, 'outer_boot_id': boot, 'root_pid': root_pid,
        'root_start_ticks': initial['start_ticks'], 'selected_job': job, 'observations_only': True,
        'native_gate_passed': False}) + '\n')
    active, attempts, finished = {}, {}, set()
    source = Path(__file__).read_text()
    refusals = []
    began = time.monotonic()
    def stopped(signum, frame):
        raise KeyboardInterrupt
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, stopped)
    try:
        with (records / 'startup-host.jsonl').open('a') as log:  # atomic-write: exempt bounded live append-only manual observations retain incomplete evidence
            for index in range(21600):
                rows = processes()
                if rows.get(root_pid, {}).get('start_ticks') != initial['start_ticks']:
                    break
                owned = descendants(rows, root_pid)
                guests = [facts for pid, row in rows.items() if (facts := qemu_facts(pid, row)) is not None]
                selected = selected_guests(guests, owned, job)
                live = {(row['pid'], row['start_ticks']) for row in selected}
                for identity, (process, output) in list(active.items()):
                    if identity not in live or process.poll() is not None:
                        if process.poll() == 0:
                            finished.add(identity)
                        close(process)
                        output.close()
                        del active[identity]
                for facts in selected:
                    identity = (facts['pid'], facts['start_ticks'])
                    if facts['pid'] not in owned or identity in active or identity in finished:
                        continue
                    if attempts.get(identity, 0) >= 12 or index % 5:
                        continue
                    try:
                        command = ssh_command(root, facts, source)
                        # Revalidate the exact QEMU birth before contacting its
                        # slot's loopback endpoint. Record no private key bytes.
                        if processes().get(facts['pid'], {}).get('start_ticks') != identity[1]:
                            continue
                        output = (records / f'startup-guest-{invocation}-{identity[0]}-{identity[1]}.jsonl').open('ab')  # atomic-write: exempt bounded live guest observation stream retains incomplete samples
                        try:
                            process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=output, stderr=output)
                        except BaseException:
                            output.close()
                            raise
                        active[identity] = process, output
                        attempts[identity] = attempts.get(identity, 0) + 1
                    except (OSError, ValueError) as error:
                        refusals.append({'qemu_identity': identity, 'unavailable': str(error)[:256]})
                        refusals = refusals[-16:]
                        continue
                if index % 15 == 0:
                    with (records / 'startup-pool-decisions.jsonl').open('ab') as output:  # atomic-write: exempt bounded live scheduler status snapshots are observational only
                        process = subprocess.Popen([sys.executable, '-B', '-c',
                            'import json, sys; sys.path.insert(0, "scripts"); import sdscheduler_client as s; print(json.dumps(s.status(auto_start=False)))'],
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
                        try:
                            data, _ = process.communicate(timeout=3)
                            output.write(json.dumps({'invocation': invocation, 'unix_ns': time.time_ns(), 'exit_status': process.returncode,
                                'tail': data[-65536:].decode(errors='replace'), 'truncated': len(data) > 65536}).encode() + b'\n')
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.communicate()
                    log.write(json.dumps({'invocation': invocation, 'outer_boot_id': boot,
                        'unix_ns': time.time_ns(), 'monotonic_ns': time.monotonic_ns(),
                        'worker_cpus': len(os.sched_getaffinity(0)), 'qemus': guests,
                        'owned_qemu_identities': sorted(live), 'observer_attempts': list(attempts.values()),
                        'unavailable': refusals,
                        'diagnostic': True, 'native_gate_passed': False}) + '\n')
                    log.flush()
                # Bounds stop observations alone, never the original command.
                if time.monotonic() - began >= 21600:
                    break
                time.sleep(1)  # sleep: exempt bounded manual proc/boot inventory cadence; no outcome or readiness is awaited
    except KeyboardInterrupt:
        pass
    finally:
        for process, output in active.values():
            close(process)
            output.close()


if __name__ == '__main__':
    if sys.argv[1:] == ['--guest-sample']:
        guest_sample()
    else:
        parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
        parser.add_argument('root_pid', type=int)
        parser.add_argument('records', type=Path)
        parser.add_argument('--job')
        arguments = parser.parse_args()
        host_sample(arguments.root_pid, arguments.records, arguments.job)
