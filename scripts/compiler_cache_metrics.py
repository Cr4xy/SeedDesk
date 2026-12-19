"""
Bounded, content-free compiler-cache observations: no command, crate, path, env, or compiler output
is kept; times sum overlapping runs.
Records each run's peak RSS (including file-mapped memory) and monotonic clock interval to bound
concurrent peak memory.
"""
from collections import Counter
from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import secrets
import stat
import time

MAX_BYTES = 8 * 1024 * 1024
KINDS = {'hit', 'compiled', 'uncacheable', 'cargo_fresh', 'cargo_built'}
PHASES = {'hashing', 'lookup', 'publication', 'compiler', 'lock_wait', 'lifetime_wait',
          'command_lifetime_wait', 'warm_migration'}
REASONS = {'cold', 'input_changed', 'environment_changed', 'invalid_record', 'local_source',
           'executable', 'compiler_probe', 'incremental', 'compiler_configuration',
           'argument_spelling', 'output_path', 'native_input', 'macro_input',
           'dependency_provenance', 'compiler_diagnostics', 'untracked_input',
           'compiler_driver', 'storage_unavailable', 'shared_budget_exhausted', 'disabled', 'other',
           'trace_unavailable', 'trace_refused'}
# What a compilation builds: a registry library, one of the checkout's own path
# libraries, or a test or other executable (build scripts included) of the
# checkout's own packages, which compiles privately.
SCOPES = {'registry', 'path', 'path_test', 'path_executable'}
COMPONENTS = {'compiler', 'distribution', 'arguments', 'environment', 'cwd', 'source', 'generated', 'implementation'}


def duration(value):
    if type(value) not in (float, int) or not 0 <= value < 864000 or not math.isfinite(value):
        raise ValueError('invalid observation duration')
    return float(value)


def timestamp(value):
    """A compiler's start or end on the machine's monotonic clock: a reading
    since boot, which has no ten-day ceiling as an elapsed duration has."""
    try:
        reading = float(value) if type(value) in (float, int) else None
    except OverflowError:
        reading = None
    if reading is None or not math.isfinite(reading) or reading < 0:
        raise ValueError('invalid observation timestamp')
    return reading


def emit(kind, reason=None, phases=None, changed=(), compiler_cpu=0.0, scope=None, *,
         compiler_peak=None, compiler_started=None, compiler_ended=None):
    if kind not in KINDS:
        return
    record = dict(kind=kind, reason=reason if reason in REASONS else None,
                  seconds={k: max(0.0, float(v)) for k, v in (phases or {}).items() if k in PHASES},
                  changed=sorted(set(changed).intersection(COMPONENTS)), compiler_cpu_seconds=max(0.0, compiler_cpu))
    if scope in SCOPES:
        record['scope'] = scope
    if (type(compiler_peak) is int and compiler_peak > 0
            and all(type(value) is float and math.isfinite(value) and value >= 0
                    for value in (compiler_started, compiler_ended))
            and compiler_started <= compiler_ended):
        record.update(compiler_peak_bytes=compiler_peak, compiler_started=compiler_started,
                      compiler_ended=compiler_ended)
    if destination := os.environ.get('SEEDDESK_COMPILER_CACHE_STATS'):
        try:
            fd = os.open(destination, os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW)
            try:
                # Single writes stay below PIPE_BUF; concurrent tail excess is
                # bounded by active wrappers. Reading also enforces MAX_BYTES.
                if os.fstat(fd).st_size < MAX_BYTES:
                    os.write(fd, (json.dumps(record, sort_keys=True) + '\n').encode())
            finally:
                os.close(fd)
        except OSError:
            pass


class Observation:
    def __init__(self):
        self.kind = 'uncacheable'
        self.reason = None
        self.seconds = Counter()
        self.changed = []
        self.compiler_cpu = 0.0
        self.scope = None
        #: The compiler's largest resident set, in bytes, and when it ran.
        self.compiler_peak = None
        self.compiler_started = None
        self.compiler_ended = None

    def compiled(self, started, ended, peak):
        self.compiler_started = started if self.compiler_started is None else min(self.compiler_started, started)
        self.compiler_ended = ended if self.compiler_ended is None else max(self.compiler_ended, ended)
        if peak > 0:
            self.compiler_peak = peak if self.compiler_peak is None else max(self.compiler_peak, peak)

    @contextmanager
    def phase(self, name):
        start = time.monotonic()
        try:
            yield
        finally:
            self.seconds[name] += time.monotonic() - start

    def finish(self):
        emit(self.kind, self.reason, self.seconds, self.changed, self.compiler_cpu, self.scope,
             compiler_peak=self.compiler_peak, compiler_started=self.compiler_started,
             compiler_ended=self.compiler_ended)


def compiler_memory(runs):
    """Peak compiler RSS overall and by scope, plus the maximum concurrent RSS across overlapping
    runs (each counted at its own peak as an upper bound) and which runs they were.
    """
    if not runs:
        return {}
    largest = max(peak for _, _, peak, _ in runs)
    by_scope = {}
    for _, _, peak, scope in runs:
        if scope is not None:
            by_scope[scope] = max(by_scope.get(scope, 0), peak)
    # Every start before every end at the same moment: two compilations that
    # touch held the compiler at once for that moment.
    edges = sorted([(started, 0, index) for index, (started, _, _, _) in enumerate(runs)]
                   + [(ended, 1, index) for index, (_, ended, _, _) in enumerate(runs)])
    running, total, best, best_set = set(), 0, 0, ()
    for _, ending, index in edges:
        if ending:
            running.discard(index)
            total -= runs[index][2]
        else:
            running.add(index)
            total += runs[index][2]
            if total > best:
                best, best_set = total, tuple(running)
    together = Counter(runs[index][3] or 'other' for index in best_set)
    return dict(compiler_peak_bytes=dict(largest=largest, by_scope=by_scope),
                concurrent_compiler_peak_bytes=dict(bytes=best, compilations=len(best_set),
                                                    by_scope=dict(together),
                                                    largest=sorted((runs[index][2] for index in best_set),
                                                                   reverse=True)[:8]))


def summarize(data):
    counts, reasons, seconds, changed = Counter(), Counter(), Counter(), Counter()
    compiler_cpu = 0.0
    costs = {}
    scopes = {}
    memory = []
    malformed = 0
    for line in data[:MAX_BYTES].splitlines():
        try:
            row = json.loads(line)
            if (not isinstance(row, dict) or row['kind'] not in KINDS
                    or not isinstance(row['seconds'], dict) or not isinstance(row['changed'], list)):
                raise ValueError('unknown observation')
            measured = {k: duration(v) for k, v in row['seconds'].items() if k in PHASES}
            cpu = duration(row['compiler_cpu_seconds'])
            peak = row.get('compiler_peak_bytes')
            run = None
            if type(peak) is int and peak > 0:
                # Read before anything is counted, so a malformed record adds nothing.
                started, ended = timestamp(row['compiler_started']), timestamp(row['compiler_ended'])
                if started <= ended:
                    run = (started, ended, peak, row.get('scope') if row.get('scope') in SCOPES else None)
            category = row['reason'] if row['reason'] in REASONS else row['kind']
            inputs = [k for k in row['changed'] if k in COMPONENTS]
            counts[row['kind']] += 1
            if row['reason'] in REASONS:
                reasons[row['reason']] += 1
            seconds.update(measured)
            changed.update(inputs)
            compiler_cpu += cpu
            cost = costs.setdefault(category, dict(count=0, compiler_seconds=0.0, compiler_cpu_seconds=0.0))
            cost['count'] += 1
            cost['compiler_seconds'] += measured.get('compiler', 0)
            cost['compiler_cpu_seconds'] += cpu
            if row.get('scope') in SCOPES:
                scoped = scopes.setdefault(row['scope'], {}).setdefault(
                    row['kind'], dict(count=0, compiler_cpu_seconds=0.0))
                scoped['count'] += 1
                scoped['compiler_cpu_seconds'] += cpu
            if run is not None:
                memory.append(run)
        except (ValueError, TypeError, KeyError, RecursionError):
            malformed += 1
    return dict(schema=1, content_free=True, diagnostic_only=True, counts=dict(counts),
                reasons=dict(reasons), seconds=dict(seconds), changed_inputs=dict(changed),
                compiler_cpu_seconds=compiler_cpu, cost_by_reason=costs, cost_by_scope=scopes,
                **compiler_memory(memory), malformed_records=malformed,
                truncated=len(data) >= MAX_BYTES, timing_scope='summed overlapping compiler invocations')


def retain(root, target, record):
    try:
        from cache_maintenance import atomic
        if target and Path(target).is_dir():
            atomic(Path(target) / '.seeddesk-compiler-cache.json', record)
    except (OSError, ValueError, RuntimeError):
        pass


JOB_REPORT_PREFIX = 'compiler-cache-'


def begin_job_report(environment):
    """Declare one invocation before running so interrupted runs stay incomplete; writes one file
    per invocation in the job report directory to preserve sequential and concurrent Cargo commands.
    """
    directory = environment.get('SEEDDESK_JOB_OUTPUT_DIRECTORY')
    if not directory:
        return None
    import atomic_file
    token = secrets.token_hex(16)
    path = Path(directory) / (JOB_REPORT_PREFIX + token + '.json')
    atomic_file.write_text(path, json.dumps(dict(schema=1, invocation=token, complete=False)) + '\n')
    return path


def finish_job_report(path, evidence, status):
    if path is None:
        return
    import atomic_file
    token = path.name.removeprefix(JOB_REPORT_PREFIX).removesuffix('.json')
    try:
        atomic_file.write_text(path, json.dumps(dict(schema=1, invocation=token, complete=True,
                                                   status=status, evidence=evidence), allow_nan=False) + '\n')
    except (OSError, ValueError):
        # The predeclared incomplete report excludes this job from learning.
        # Observation failure must not replace the compiler's exit status.
        pass


def read_job_reports(directory):
    """Read bounded owned regular reports after execution ends; missing or incomplete observations
    never turn a partially observed job into a cold sample (finalizer freezes this document).
    """
    records, remaining, directory_fd = [], MAX_BYTES, None
    try:
        directory_fd = os.open(directory, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_DIRECTORY)
        with os.scandir(directory_fd) as entries:
            for entry in entries:
                if not entry.name.startswith(JOB_REPORT_PREFIX) or not entry.name.endswith('.json'):
                    continue
                descriptor = os.open(entry.name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
                                     dir_fd=directory_fd)
                with os.fdopen(descriptor, 'rb') as stream:
                    metadata = os.fstat(stream.fileno())
                    if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
                        raise ValueError('invalid report custody')
                    data = stream.read(remaining + 1)
                remaining -= len(data)
                if remaining < 0:
                    raise ValueError('report collection exceeds its observation budget')
                record = json.loads(data)
                if not isinstance(record, dict) or entry.name != JOB_REPORT_PREFIX + str(record.get('invocation')) + '.json':
                    raise ValueError('report identity differs from its invocation')
                records.append(record)
    except (OSError, ValueError, RecursionError):
        return dict(schema=1, complete=False, reason='invalid_or_unreadable_report')
    finally:
        if directory_fd is not None:
            os.close(directory_fd)
    if not records:
        return None
    document = dict(schema=1, complete=True, invocations=sorted(records, key=lambda item: str(item['invocation'])))
    if observed_cache_state(document) is None:
        document['complete'] = False
    return document


def observed_cache_state(document):
    """A cache classification requires every invocation's complete evidence."""
    if (not isinstance(document, dict) or type(document.get('schema')) is not int
            or document['schema'] != 1 or document.get('complete') is not True):
        return None
    records = document.get('invocations')
    if not isinstance(records, list) or not records:
        return None
    seen, reused = set(), False
    for record in records:
        if (not isinstance(record, dict) or set(record) != {'schema', 'invocation', 'complete', 'status', 'evidence'}
                or type(record['schema']) is not int or record['schema'] != 1 or record['complete'] is not True
                or type(record['status']) is not int or record['status'] != 0):
            return None
        token = record['invocation']
        if not isinstance(token, str) or len(token) != 32 or any(c not in '0123456789abcdef' for c in token) or token in seen:
            return None
        seen.add(token)
        evidence = record['evidence']
        if (not isinstance(evidence, dict) or type(evidence.get('schema')) is not int
                or evidence['schema'] != 1 or evidence.get('content_free') is not True
                or evidence.get('truncated') is not False or type(evidence.get('malformed_records')) is not int
                or evidence['malformed_records'] != 0):
            return None
        counts = evidence.get('counts')
        if (not isinstance(counts, dict) or not counts or not set(counts) <= KINDS
                or any(type(value) is not int or value < 0 for value in counts.values()) or not sum(counts.values())):
            return None
        reused = reused or counts.get('hit', 0) > 0 or counts.get('cargo_fresh', 0) > 0
    return 'warm' if reused else 'cold'
