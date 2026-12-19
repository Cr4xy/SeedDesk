#!/usr/bin/env python3
"""One durable maintenance tick; the merge manager owns its process lifetime."""
import argparse
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time

from cache_maintenance import atomic, document, exclusive, git_path, recorded
from diagnostic_lifetime import Keep, owned
from lock_context import LockPurpose
from process_scope import command_main, supervise, ExecutionDeadline

START_DELAY = 15 * 60
#: The objects pass bounds compilation records (record_bytes in cache_budget.py); gates publish ~8
#: GiB/hour between passes, so it runs hourly instead of every six hours.
CADENCE = dict(runtime=6 * 3600, targets=6 * 3600, objects=3600, diagnostics=24 * 3600, bundles=6 * 3600)
RETRY = 15 * 60
# Follow-up ticks continue work left by time/removal budgets: at one pass per cadence, 63,000
# unreferenced compiler objects at 100/pass would take 160 days and 9,535 sealed diagnostic traces
# at daily cadence 95 days.
FOLLOW_UP = 60


def unfinished(result):
    """Why a collector's pass stopped early, from the report it printed last:
    one line of JSON from a cache collector, an indented document from the
    diagnostic one."""
    output = result.get('output') if isinstance(result, dict) else None
    lines = output.splitlines() if isinstance(output, str) else []
    for text in [output, *reversed(lines)] if lines else []:
        try:
            value = json.loads(text)
        except ValueError:
            continue
        if isinstance(value, dict) and 'unfinished' in value:
            return value['unfinished']
    return None


def next_due(collector, result, now, cadence):
    stopped = unfinished(result)
    if stopped == 'budget':
        return now + FOLLOW_UP
    if stopped in ('busy', 'retry'):
        return now + RETRY
    return now + cadence


def tick(root, now=None, run=None):
    def current_time():
        return time.time() if now is None else now
    store = git_path(root, '--git-common-dir') / 'seeddesk/maintenance'
    store.mkdir(parents=True, exist_ok=True)
    owned(store, directory=True)
    results = {}
    with exclusive(store / 'schedule.lock', LockPurpose.DIAGNOSTIC_CLEANUP_PASS, create=True):
        for collector, cadence in CADENCE.items():
            started = current_time()
            path = store / (collector + '.json')
            try:
                state = recorded(path, dict(schema=1, due=started + START_DELAY))
                if (type(state.get('schema')) is not int or state['schema'] != 1
                        or type(state.get('due')) not in (int, float) or not math.isfinite(state['due'])
                        or state['due'] <= 0 or type(state.get('running', False)) is not bool
                        or state.get('running') and (type(state.get('started')) not in (int, float)
                            or not math.isfinite(state['started']) or not 0 < state['started'] <= started)):
                    raise Keep('unknown schedule evidence')
            except (Keep, OSError, ValueError, TypeError, AttributeError) as error:
                results[collector] = dict(retained=str(error))
                continue
            if not path.exists():
                atomic(path, state)
            # A due time an earlier, longer cadence set gives way to this
            # one's: the objects pass went from six hours to one
            # when its last due time was six hours away.
            finished = state.get('finished')
            if (type(finished) in (int, float) and math.isfinite(finished)
                    and not state.get('running') and finished + cadence < state['due']):
                state['due'] = finished + cadence
            if state['due'] > started:
                continue
            # Preserve the due time until completion. A crash can delay the
            # retry by at most RETRY; restarting never grants a fresh cadence.
            if state.get('running') and started - state['started'] < RETRY:
                continue
            state.update(running=True, started=started)
            atomic(path, state)
            command = [sys.executable, '-B', str(root / 'scripts' / (
                'diagnostic_cleanup.py' if collector == 'diagnostics' else 'cache_maintenance.py')),
                '--root', str(root), '--apply']
            if collector != 'diagnostics':
                command += ['--collector', collector]
            try:
                if run is None:
                    # Keep a bounded tail even if a malformed store produces
                    # more diagnostics than the ordinary report budget.
                    tail = ''
                    def output(line):
                        nonlocal tail
                        tail = (tail + line)[-262144:]
                    execution = supervise(command, output=output, merge_stderr=True,
                                          deadline=ExecutionDeadline.after(150))
                    result = dict(status=execution.exit_code, output=tail)
                else:
                    result = run(collector, command)
            except (Keep, OSError, ValueError, subprocess.SubprocessError) as error:
                result = dict(status=1, retained=str(error))
            done = max(started, current_time())
            state.update(running=False, finished=done, due=next_due(collector, result, done, cadence), result=result)
            atomic(path, state)
            results[collector] = result
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', required=True, type=Path)
    parser.add_argument('--apply', action='store_true', required=True)
    args = parser.parse_args()
    os.nice(10)
    # Linux idle I/O scheduling affects only this disposable worker tree.
    subprocess.run(['/usr/bin/ionice', '-c', '3', '-p', str(os.getpid())],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
    try:
        print(json.dumps(tick(args.root), sort_keys=True))
    except (OSError, ValueError, Keep) as error:
        print(json.dumps(dict(retained=str(error))))
        return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(command_main(main))
