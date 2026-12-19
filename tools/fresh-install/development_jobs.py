"""Run a manual diagnostic cohort through ordinary, independently pooled jobs."""

import argparse
import json
from pathlib import Path
import signal
import subprocess
import sys

from development_runner import inherited_descriptors, stop_group
import atomic_file


def run(jobs, records, stall_seconds, runner, *, parallelism=1, stop_on_failure=False):
    if parallelism < 1:
        raise ValueError('diagnostic parallelism must be positive')
    records.mkdir(parents=True, exist_ok=True)
    processes = []
    results = {}
    stop_reason = None
    def interrupted(signum, frame):
        raise KeyboardInterrupt
    previous = {number: signal.signal(number, interrupted)
                for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
    inherited = inherited_descriptors()
    active = []
    next_index = 0
    def persist():
        atomic_file.write_text(records / 'diagnostic-jobs.json', json.dumps({
            'diagnostic': True, 'native_gate_passed': False, 'jobs': list(jobs),
            'startup_observed_job': jobs[0], 'parallelism': parallelism,
            'stop_on_failure': stop_on_failure, 'stop_reason': stop_reason, 'exit_statuses': results,
            'not_started': list(jobs[next_index:])}, indent=2) + '\n')
    try:
        while active or next_index < len(jobs):
            while next_index < len(jobs) and len(active) < parallelism:
                index = next_index
                job = jobs[index]
                directory = records / ('diagnostic-job' if index == 0 else 'diagnostic-job-' + job)
                command = [sys.executable, '-B', str(runner), '--records', str(directory),
                    '--stall-seconds', str(stall_seconds), '--nested-vm-diagnostics']
                if index == 0:
                    command.append('--startup-diagnostics')
                command += ['--', 'make', 'job', 'ID=' + job]
                # Bound waiting launchers too: each requester holds memory
                # before the pool admits its ordinary prerequisite closure.
                child = (job, subprocess.Popen(command, stdin=subprocess.DEVNULL,
                    start_new_session=True, pass_fds=inherited))
                next_index += 1
                processes.append(child)
                active.append(child)
                persist()
            job, process = active.pop(0)
            results[job] = process.wait()
            stop_group(process)
            processes.remove((job, process))
            persist()
            print(f'Diagnostic jobs: {len(results)} of {len(jobs)} finished; {job} exited {results[job]}.', flush=True)
            directory = records / ('diagnostic-job' if jobs.index(job) == 0 else 'diagnostic-job-' + job)
            try:
                observation = json.loads((directory / 'result.json').read_text())
            except (OSError, ValueError):
                observation = {}
            if results[job] and isinstance(observation, dict) and observation.get('memory_ceiling_reached') is True:
                stop_reason = 'memory-ceiling'
                print('Diagnostic cohort stopped after a recorded memory-ceiling failure; '
                      'the guest budget remains unchanged.', flush=True)
                break
            if results[job] in (137, -signal.SIGKILL):
                # A killed launcher cannot reliably inventory the next job.
                # This is signal termination, not an assertion or an OOM claim.
                stop_reason = 'launcher-killed'
                break
            if results[job] and stop_on_failure:
                stop_reason = 'job-failed'
                break
        return next((status if status >= 0 else 128 - status for status in results.values() if status), 0)
    except KeyboardInterrupt:
        return 130
    finally:
        for job, process in processes:
            stop_group(process)
            results.setdefault(job, process.returncode)
        for number, handler in previous.items():
            signal.signal(number, handler)
        persist()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--records', type=Path, required=True)
    parser.add_argument('--stall-seconds', type=int, required=True)
    parser.add_argument('--runner', type=Path, required=True)
    parser.add_argument('--parallelism', type=int, default=1)
    parser.add_argument('--stop-on-failure', action='store_true')
    parser.add_argument('jobs', nargs='+')
    arguments = parser.parse_args()
    raise SystemExit(run(arguments.jobs, arguments.records, arguments.stall_seconds, arguments.runner,
                        parallelism=arguments.parallelism, stop_on_failure=arguments.stop_on_failure))
