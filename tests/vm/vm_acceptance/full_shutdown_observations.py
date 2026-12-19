from __future__ import annotations

import inspect
import json
import shlex

from .causal_wait import await_condition
from .application_operations import new_journal_lines
from .journal import journal_record
from .operation import operation_scope


def current_capture_message(message, run, pid):
    """One content-free broker record, not a command's duration or stderr."""
    try:
        record = json.loads(message)
    except (TypeError, ValueError):
        return False
    if not isinstance(record, dict) or not isinstance(record.get("fields"), dict):
        return False
    spans = record.get("spans")
    return (isinstance(spans, list) and any(
        isinstance(span, dict) and span.get("name") == "seeddesk_run"
        and span.get("run_id") == run and span.get("pid") == pid for span in spans)
        and record["fields"].get("event") == "performance_capture_window_started"
        and record["fields"].get("interval_seconds") == 1
        and record["fields"].get("window_seconds") == 1)


def current_broker_events(invocation, before, after):
    events = []
    for line in new_journal_lines(before, after).splitlines():
        record = journal_record(line)
        if record is None:
            continue
        fields, spans = record.get("fields"), record.get("spans")
        if not isinstance(fields, dict) or not isinstance(spans, list):
            continue
        if any(isinstance(span, dict) and span.get("name") == "seeddesk_run"
               and span.get("run_id") == invocation.run and span.get("pid") == invocation.pid
               for span in spans):
            events.append(fields)
    return events


def vt_fault_recovered(invocation, before, after, *, target, permission_loss):
    events = current_broker_events(invocation, before, after)
    if any(event.get("event") in {"vt_switch_failed", "vt_switch_verification_timer_failed",
                                  "vt_switch_quiescence_unverified"} for event in events):
        raise RuntimeError("the selected VT fault recorded a failed or unverified switch")
    quiesced = [(index, event) for index, event in enumerate(events)
                if event.get("event") == "vt_switch_render_quiesced" and event.get("to") == target]
    if not quiesced:
        return False
    if len(quiesced) != 1 or type(quiesced[0][1].get("epoch")) is not int or quiesced[0][1]["epoch"] <= 0:
        raise RuntimeError("the VT fault did not retain one exact render-quiescence epoch")
    index, event = quiesced[0]
    if not any(item.get("event") == "vt_switch_requested" and item.get("to") == target
               for item in events[:index]):
        return False
    if permission_loss:
        return any(item.get("event") == "vt_release_render_permission_fault_injected"
                   for item in events[index + 1:])
    return (any(item.get("event") == "vt_switch_acceptance_injected" and item.get("to") == target
                for item in events[:index])
            and any(item.get("event") == "vt_switch_quiescence_cancelled"
                    and item.get("epoch") == event["epoch"] for item in events[index + 1:]))



def await_installed_retirement(guest, retained, *, deadline):
    # Admissions must be made before stopping; callers observing hardware faults
    # have retained their original birth and scope already.
    script = "import json, pathlib\np=pathlib.Path('/proc/" + str(retained.pid) + "/stat')\n"
    script += "print(json.dumps(None if not p.exists() else int(p.read_text().rsplit(')',1)[1].split()[19])))"
    with operation_scope(deadline, guest=guest):
        return await_condition(lambda: json.loads(guest.ssh('python3 -c ' + shlex.quote(script)).stdout),
            lambda birth: birth is None or birth != retained.birth,
            seconds=deadline.remaining, boundary='the original account broker birth retiring')


def log_attachment_source():
    # Reuse the same record decoder in the actual guest source and its
    # delayed/stale controls. The probe owner supplies publish/ACK and custody.
    return "import json\n" + inspect.getsource(current_capture_message) + r'''
import os, pathlib, pwd, select, signal, subprocess, sys, tempfile, time
request = json.loads(sys.argv[1])
end = time.monotonic() + request['seconds']
def remaining():
    result = end - time.monotonic()
    if result <= 0:
        raise TimeoutError('installed logs attachment expired')
    return result
subprocess.run(['journalctl', '--sync'], check=True, timeout=remaining())
before = subprocess.run(['journalctl', '--no-pager', '--output=json',
                         '--identifier=seeddesk'],
                        check=True, text=True, capture_output=True, timeout=remaining())
earlier = {json.loads(line).get('MESSAGE') for line in before.stdout.splitlines()}
account = pwd.getpwnam('seedtest')
os.initgroups(account.pw_name, account.pw_gid)
os.setgid(account.pw_gid)
os.setuid(account.pw_uid)
os.environ.update(HOME=account.pw_dir, PATH=account.pw_dir + '/.cargo/bin:/usr/bin:/bin')
if os.getuid() == 0:
    raise RuntimeError('logs must run as the desktop account')
with tempfile.TemporaryFile() as errors:
    child = subprocess.Popen(['/usr/bin/make', '--no-print-directory', '-C',
                              '/home/seedtest/SeedDesk', 'logs'],
                             stdout=subprocess.PIPE, stderr=errors, start_new_session=True)
    try:
        ticks = int(pathlib.Path('/proc/%s/stat' % child.pid).read_text().rsplit(')', 1)[1].split()[19])
        publish({'stage': 'started', 'run': request['run'], 'invocation': request['invocation'],
                 'pid': child.pid, 'start_ticks': ticks, 'uid': os.getuid()})
        pending = b''
        matched = False
        while not matched:
            readable, _, _ = select.select([child.stdout], [], [], remaining())
            if not readable:
                raise TimeoutError('installed logs published no selected-session record')
            chunk = os.read(child.stdout.fileno(), 65536)
            if not chunk:
                raise RuntimeError('installed logs ended before journal attachment')
            pending += chunk
            if len(pending) > 1 << 20:
                raise RuntimeError('installed logs exceeded the line bound')
            while b'\n' in pending:
                line, pending = pending.split(b'\n', 1)
                text = line.decode('utf-8', errors='replace')
                start = text.find('{')
                message = text[start:] if start >= 0 else ''
                if message not in earlier and current_capture_message(message, request['run'], request['pid']):
                    publish({'stage': 'attached', 'message': message})
                    matched = True
                    break
    finally:
        try:
            os.killpg(child.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        child.wait(timeout=remaining())
        child.stdout.close()
'''
