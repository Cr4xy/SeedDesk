#!/usr/bin/env python3
"""Opt-in SeedDesk workloads and measurements. Never an acceptance command.

A measuring operation exits 0 when it completed and either read a quiet host
at both ends or ran with --exploratory, 1 when the measurement failed or
--require-quiet-host refused before building, and 2 when it completed without
--exploratory beside other load or without host contention telemetry, so its
numbers are exploratory and cannot be compared with another report.
"""
from __future__ import annotations

from frame_stalls import performance_directory

import argparse
import ctypes
from datetime import datetime, timezone
import hashlib
import itertools
import json
import math
import os
from pathlib import Path
import platform
import re
import resource
import selectors
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import tomllib
import wave
from app_location import APP_MANIFEST, app_roots, application_directory
import app_workloads
import atomic_file
import runtime_assets
from process_scope import command_main

ROOT = Path(__file__).resolve().parents[1]
SCHEMA = 1
# The directory's Test Jobs mapping (`test_job_model.MAPPING_FILE`), which
# sits beside the scenarios and is not one.
TEST_JOB_MAPPING = "tjm.json"
PREFIX = "SEEDDESK_PERF "
PACKAGES = {
    "core": ["-p", "seeddesk-core", "--test", "performance"],
    "workflow": ["-p", "seeddesk-workflow", "--test", "performance"],
    "desktop": ["-p", "seeddesk-desktop", "--bin", "seeddesk-desktop"],
    "mutator": ["-p", "seeddesk-mutator", "--bin", "seeddesk-mutator"],
}
# The test target each package's workloads are compiled into: an integration
# test named `performance` where the package has one, else its binary.
PACKAGE_TARGETS = {
    "core": "performance",
    "workflow": "performance",
    "desktop": "seeddesk-desktop",
    "mutator": "seeddesk-mutator",
}

# Repository apps (`app:<id>`) build ignored-test workloads via their own Makefile because each app
# owns its lockfile and workspace.
# `APP_PERF_GOAL` is fixed so a workload cannot ask an app's Makefile to run arbitrary targets.
APP_PACKAGE_PREFIX = app_workloads.APP_PACKAGE_PREFIX
APP_PERF_GOAL = "perf-build"
APP_WORKLOADS = app_workloads.APP_WORKLOADS


def bounded_integer(minimum, maximum):
    def parse(value):
        number = int(value)
        if not minimum <= number <= maximum:
            raise argparse.ArgumentTypeError(f"must be between {minimum} and {maximum}")
        return number
    return parse


def app_identifier(package):
    if not package.startswith(APP_PACKAGE_PREFIX):
        return None
    return package[len(APP_PACKAGE_PREFIX):]


def known_package(package, root=ROOT):
    app = app_identifier(package)
    if app is None:
        return package in PACKAGES
    # An identifier that could escape the apps directory is not an app, and is
    # rejected here rather than reaching a shell or a path join.
    if app != Path(app).name or app in ("", ".", ".."):
        return False
    return (application_directory(root, app) / "Makefile").is_file()


def seeddesk_workloads(root=ROOT):
    catalog = json.loads((root / "performance/catalog.json").read_text())
    if catalog["schema"] != SCHEMA:
        raise ValueError("unsupported performance catalog schema")
    for case in catalog["cases"]:
        if app_identifier(case.get("package", "")) is not None:
            raise ValueError(f"workload {case.get('id')} belongs to an app; it is declared in that app's "
                             f"own {APP_WORKLOADS}, so SeedDesk's catalog names no app")
    for path in sorted((root / "performance/scenarios").glob("*.json")):
        if path.name == TEST_JOB_MAPPING:
            continue
        case = json.loads(path.read_text())
        if case.get("kind") != "command" or not isinstance(case.get("argv"), list) or not case["argv"]:
            raise ValueError(f"invalid command scenario: {path}")
        for argv in (case["argv"], case.get("prepare", [])):
            if not isinstance(argv, list) or not all(isinstance(arg, str) and arg and "\0" not in arg for arg in argv):
                raise ValueError(f"scenario arguments must be nonempty strings: {path}")
        catalog["cases"].append(case)
    return catalog


def load_catalog(root=ROOT):
    catalog = seeddesk_workloads(root)
    for case in catalog["cases"]:
        if case.get("test_source") and not (root / case["test_source"]).is_file():
            raise ValueError(f"workload {case['id']} has a missing test source")
        for source in case["sources"]:
            if not (root / source).exists():
                raise ValueError(f"workload {case['id']} has a missing source: {source}")
    # Apps (SeedDesk's and trusted-host repos via `scripts/app_location.py`) keep workloads in
    # `performance.json`, so SeedDesk's catalog names no app.
    # Each app may name only itself and relative sources (`scripts/app_workloads.py`, enforced by
    # its job), emitted here as repo paths.
    locations = app_roots(root).locations()
    for location in locations:
        catalog["cases"].extend(app_workloads.catalog_case(root, location.path, case) for case in
                                app_workloads.read(root, location.directory, location.identifier))
    identifiers = set()
    for case in catalog["cases"]:
        if case["id"] in identifiers or (
            case.get("kind") != "command" and not known_package(case["package"], root)
        ):
            raise ValueError("duplicate workload or unknown package")
        identifiers.add(case["id"])
    for location in locations:
        data = tomllib.loads((location.directory / APP_MANIFEST).read_text())
        app, path = location.identifier, location.path
        # An app outside SeedDesk's checkout asks its make for SEEDDESK_ROOT.
        root_argument = "" if location.repository is None else " SEEDDESK_ROOT=<this SeedDesk checkout>"
        catalog["components"].append({
            "id": f"app:{app}", "sources": [path + "/"],
            "description": data.get("description", ""), "tags": data.get("keywords", []),
            "evidence": f"application_work {app}, application process costs and window-frame stalls",
            "extension": f"For this app's own algorithms: add an #[ignore]d #[test] in {path}/src/ that calls "
                         f"seeddesk_app_ui::performance::measure, register it in {path}/{APP_WORKLOADS} with "
                         f'package "app:{app}", and run it — make -C {path} perf-build{root_argument} compiles it '
                         "and the runner selects it by exact name. docs/agents/reference/PERFORMANCE_HARNESS.md walks through a "
                         "worked example. For launch, window, scroll, resize and idle costs across the process "
                         "boundary, use the VM recipe.",
            "manifest": data,
        })
    return catalog


def matches(case, query):
    return query == "all" or query.casefold() in json.dumps({key: case.get(key) for key in ("id", "component", "description", "tags", "sources", "evidence", "extension")}).casefold()


def select(items, query):
    """
    Matches `query` words across items, except an exact `app:<query>` match restricts app components
    to that app alone (avoiding keyword false positives like "settings").
    Non-app workloads and components keep ordinary word matching so the app name still selects
    shared code.
    """
    named = f"app:{query}"
    if not any(item.get("id") == named for item in items):
        named = None
    return [
        item for item in items
        if matches(item, query)
        and (named is None or not str(item.get("id", "")).startswith("app:") or item["id"] == named)
    ]


def duration(nanoseconds):
    """
    Formats nanoseconds in the largest unit preserving significant digits for live sweep output
    (reports retain raw ns).
    Avoids fixed-unit `0.0000 ms` looking identical to unmeasured workloads.
    """
    for limit, scale, unit in ((1e3, 1.0, "ns"), (1e6, 1e3, "us"), (1e9, 1e6, "ms")):
        if nanoseconds < limit:
            return f"{nanoseconds / scale:.3f} {unit}"
    return f"{nanoseconds / 1e9:.3f} s"


def distribution(values):
    if not values or any(not isinstance(x, (int, float)) or isinstance(x, bool)
                         or not math.isfinite(x) or x < 0 for x in values):
        raise ValueError("measurement samples must be nonempty, finite, nonnegative numbers")
    ordered = sorted(values)
    quantile = lambda q: ordered[max(0, math.ceil(q * len(ordered)) - 1)]
    return {"count": len(values), "min": ordered[0], "median": statistics.median(ordered),
            "p25": quantile(.25), "p75": quantile(.75),
            "p95": quantile(.95), "p99": quantile(.99), "max": ordered[-1],
            "mean": statistics.mean(ordered),
            "stdev": statistics.stdev(ordered) if len(ordered) > 1 else None}


def stop_group(process):
    # A workload owns a fresh process group. Never target the caller's group.
    try:
        os.killpg(process.pid, signal.SIGKILL)
        return True
    except ProcessLookupError:
        return False


def failure_snapshot(pid, *, process_limit=32, thread_limit=16):
    """
    Best-effort descendant tree evidence before cancellation: never reads cmdlines, env, exe names,
    or global process lists.
    Procfs mutates during inspection, so the snapshot never establishes ownership.
    """
    started = time.monotonic()
    pending = [(pid, None)]
    seen = set()
    rows = []
    truncated = False
    while pending and len(rows) < process_limit:
        current, parent = pending.pop(0)
        if current in seen:
            continue
        seen.add(current)
        path = Path("/proc") / str(current)
        row = {"pid": current}
        try:
            fields = (path / "stat").read_text().rsplit(")", 1)[1].split()
            if parent is not None and int(fields[1]) != parent:
                row["status"] = "parent changed during inspection"
                rows.append(row)
                continue
            row.update(state=fields[0], parent_pid=int(fields[1]), start_ticks=int(fields[19]),
                       user_cpu_ticks=int(fields[11]), system_cpu_ticks=int(fields[12]))
            for name in ("io", "limits", "wchan"):
                try:
                    row[name] = (path / name).read_text()
                except OSError as error:
                    row[name] = {"unavailable_errno": error.errno}
            tasks = list(itertools.islice((path / "task").iterdir(), thread_limit + 1))
            row["thread_waits"] = []
            descendants = []
            for task in tasks[:thread_limit]:
                try:
                    wait = (task / "wchan").read_text().strip()
                except OSError:
                    wait = "unavailable"
                row["thread_waits"].append({"tid": int(task.name), "wait": wait})
                try:
                    with (task / "children").open() as children:
                        declared = children.read(4096)
                    # A partial trailing PID must not become a different ID.
                    if len(declared) == 4096:
                        declared = declared.rsplit(" ", 1)[0]
                        truncated = True
                    descendants.extend(declared.split())
                except OSError:
                    row["children_unavailable"] = True
            row["threads_truncated"] = len(tasks) > thread_limit
            truncated |= row["threads_truncated"]
            room = max(0, process_limit - len(rows) - 1 - len(pending))
            truncated |= len(descendants) > room
            pending.extend((int(child), current) for child in descendants[:room])
        except (OSError, ValueError, IndexError) as error:
            row["unavailable"] = type(error).__name__
        rows.append(row)
    return {"root_pid": pid, "processes": rows, "truncated": truncated or bool(pending),
            "captured_monotonic_seconds": started, "capture_seconds": time.monotonic() - started,
            "clock_ticks_per_second": os.sysconf("SC_CLK_TCK"),
            "scope": "bounded changing procfs snapshot of the owned descendant tree before cancellation; missing processes or threads remain explicit"}


def execute(argv, *, cwd, timeout, environment=None, output_limit=1024 * 1024, output_sink=None):
    """
    Bounds wall time/output, reaps child, and kills its group; workloads must not daemonize or
    detach.
    `wait4` covers only waited descendants, and `max_rss_kib` is the largest single process, NOT a
    tree RSS sum.
    """
    started = time.monotonic()
    process = subprocess.Popen(argv, cwd=cwd, env=environment, start_new_session=True,
                               close_fds=False,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE)
    selector = None
    pidfd = None
    completed_at = None
    output = {"stdout": bytearray(), "stderr": bytearray()}
    status = "ok"
    usage = None
    failure = None
    try:
        selector = selectors.DefaultSelector()
        # Exit readiness avoids adding a polling period to short commands.
        # Linux pidfds are unprivileged; no process name or global process scan.
        pidfd = os.pidfd_open(process.pid)
        selector.register(pidfd, selectors.EVENT_READ, "exit")
        for stream, name in ((process.stdout, "stdout"), (process.stderr, "stderr")):
            os.set_blocking(stream.fileno(), False)
            selector.register(stream, selectors.EVENT_READ, name)
        while process.returncode is None or selector.get_map():
            if time.monotonic() - started >= timeout and status == "ok":
                status = "timeout"
                failure = failure_snapshot(process.pid)
                stop_group(process)
            for key, _ in selector.select(.02):
                if key.data == "exit":
                    continue
                block = os.read(key.fileobj.fileno(), 65536)
                if not block:
                    selector.unregister(key.fileobj)
                    continue
                room = output_limit - sum(map(len, output.values()))
                retained = block[:max(0, room)]
                output[key.data].extend(retained)
                if output_sink is not None:
                    output_sink.write(retained)
                    output_sink.flush()
                if len(block) > room and status == "ok":
                    status = "output_limit"
                    failure = failure_snapshot(process.pid)
                    stop_group(process)
            if process.returncode is None:
                waited, code, usage_now = os.wait4(process.pid, os.WNOHANG)
                if waited:
                    process.returncode = os.waitstatus_to_exitcode(code)
                    usage = usage_now
                    completed_at = time.monotonic()
                    selector.unregister(pidfd)
                    os.close(pidfd)
                    pidfd = None
                    # Also close descendants that inherited a pipe after their
                    # parent exited successfully; they do not outlive a sample.
                    if stop_group(process) and status == "ok":
                        status = "unfinished_children"
            if process.returncode is not None and time.monotonic() - started > timeout + 1:
                break
    finally:
        stop_group(process)
        if process.returncode is None:
            _, code, usage = os.wait4(process.pid, 0)
            process.returncode = os.waitstatus_to_exitcode(code)
        if selector is not None:
            selector.close()
        if pidfd is not None:
            os.close(pidfd)
        process.stdout.close()
        process.stderr.close()
    if status == "ok" and process.returncode != 0:
        status = "failed"
    return {
        "status": status, "returncode": process.returncode,
        "failure_snapshot": failure,
        "wall_seconds": (completed_at or time.monotonic()) - started,
        "completion_clock": "Linux pidfd readiness; excludes subsequent pipe draining",
        "user_cpu_seconds": usage.ru_utime, "system_cpu_seconds": usage.ru_stime,
        "max_rss_kib": usage.ru_maxrss,
        "major_faults": usage.ru_majflt, "minor_faults": usage.ru_minflt,
        "input_blocks": usage.ru_inblock, "output_blocks": usage.ru_oublock,
        "voluntary_context_switches": usage.ru_nvcsw,
        "involuntary_context_switches": usage.ru_nivcsw,
        "resource_scope": "child and descendants it waited for; RSS is largest process; blocks are kernel block-I/O operations",
        **{key: bytes(value).decode("utf-8", errors="replace") for key, value in output.items()},
    }


def provenance(root=ROOT):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=root))
    try:
        cpu_model = next(line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                         if line.startswith("model name"))
    except (OSError, StopIteration):
        cpu_model = None
    governors = {}
    for path in Path("/sys/devices/system/cpu/cpufreq").glob("policy*/scaling_governor"):
        try:
            governors[path.parent.name] = path.read_text().strip()
        except OSError:
            governors[path.parent.name] = None
    return {"revision": revision, "dirty": dirty, "cpu_model": cpu_model, "governors": governors,
            "catalog_sha256": hashlib.sha256(json.dumps(load_catalog(root), sort_keys=True, separators=(",", ":")).encode()).hexdigest(),
            "machine": platform.machine(), "kernel": platform.release(),
            "logical_cpus": os.cpu_count(), "affinity": sorted(os.sched_getaffinity(0)),
            "python": platform.python_version(),
            "load_average": list(os.getloadavg()),
            "clock": "monotonic wall clock and process CPU clock",
            "started_utc": datetime.now(timezone.utc).isoformat()}


def open_inotify():
    libc = ctypes.CDLL(None, use_errno=True)
    initialize = libc.inotify_init1
    initialize.argtypes = [ctypes.c_int]
    initialize.restype = ctypes.c_int
    descriptor = initialize(os.O_NONBLOCK | os.O_CLOEXEC)
    if descriptor < 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    return descriptor


def resource_snapshot():
    """Content-free limits and a bounded probe; never enumerate other processes."""
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    result = {"file_descriptors": {"soft_limit": soft, "hard_limit": hard},
              "inotify_limits": {}, "inotify_probe": {"requested": 8, "opened": 0},
              "scope": "this process and its shared per-user inotify quota; availability is transient, not reserved"}
    try:
        # /proc enumeration opens one descriptor of its own; do not count it.
        result["file_descriptors"]["open_before_probe"] = len(os.listdir("/proc/self/fd")) - 1
    except OSError as error:
        result["file_descriptors"]["read_error"] = str(error)
    for name in ("max_user_instances", "max_user_watches", "max_queued_events"):
        try:
            result["inotify_limits"][name] = int(Path("/proc/sys/fs/inotify", name).read_text())
        except (OSError, ValueError) as error:
            result["inotify_limits"][name] = {"read_error": str(error)}
    descriptors = []
    probe = result["inotify_probe"]
    try:
        for _ in range(probe["requested"]):
            descriptors.append(open_inotify())
        probe["status"] = "available"
    except (OSError, AttributeError) as error:
        probe.update(status="unavailable", errno=getattr(error, "errno", None), reason=str(error))
    finally:
        probe["opened"] = len(descriptors)
        for descriptor in descriptors:
            os.close(descriptor)
    probe["interpretation"] = (
        "EMFILE can mean the process descriptor limit or the shared per-user instance quota. "
        "Compare the descriptor count and limits; this probe does not count global holders or test watch capacity."
    )
    return result


def resources(args):
    destination = report_path(args.output)
    report = {"schema": SCHEMA, "kind": "resources", "provenance": provenance(),
              "resources": resource_snapshot()}
    report["status"] = report["resources"]["inotify_probe"]["status"]
    write_report(destination, report)
    print(json.dumps(report["resources"], indent=2))
    print(f"{report['status']}: {destination}")
    return 0 if report["status"] == "available" else 1


def write_report(path, data):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    with temporary.open("w") as output:  # atomic-write: exempt staged sibling; os.replace publishes it whole
        os.chmod(temporary, 0o600)
        output.write(json.dumps(data, indent=2, allow_nan=False) + "\n")
    temporary.replace(path)


def report_path(argument):
    if argument:
        return Path(argument).resolve()
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    return ROOT / ".artifacts/performance" / stamp / "report.json"


def app_bin_name(app, root=ROOT):
    """
    Reads the single named bin target from `Cargo.toml` instead of assuming from the directory name.
    Cargo package names cannot start with a digit (e.g., `apps/9-lives` builds `lives-9`).
    """
    manifest = tomllib.loads((application_directory(root, app) / "Cargo.toml").read_text())
    binaries = manifest.get("bin", [])
    if len(binaries) != 1 or not isinstance(binaries[0].get("name"), str):
        raise RuntimeError(f"app {app} must declare exactly one named bin target")
    return binaries[0]["name"]


def production_code_generation(root=ROOT):
    """Reads `lto` and `codegen-units` from `[profile.release]` in `Cargo.toml` to override the
    wrapper's checked-test policy, staying accurate when manifest link settings change.
    """
    release = tomllib.loads((root / "Cargo.toml").read_text())["profile"]["release"]
    # A TOML string, boolean or integer is spelled as JSON spells it.
    return [argument for key in ("lto", "codegen-units")
            for argument in ("--config", f"profile.release.{key}={json.dumps(release[key])}")]


def build(package, directory, timeout, jobs):
    app = app_identifier(package)
    if app is None:
        # Overrides `scripts/cargo.sh`'s checked-test settings on `--release` tests so workloads
        # measure production codegen (debug assertions and overflow checks off, plus manifest LTO
        # and codegen-units).
        command = [str(ROOT / "scripts/cargo.sh"), "--target-dir", str(ROOT / "target/performance"),
                   "test", *PACKAGES[package], "--release", "--config", "profile.release.debug-assertions=false",
                   "--config", "profile.release.overflow-checks=false", *production_code_generation(),
                   "--locked", "--no-run", "--message-format=json", "--jobs", str(jobs)]
        target = PACKAGE_TARGETS[package]
    else:
        # Delegates to the app's `Makefile` (the only place computing the required build identity,
        # passed `SEEDDESK_ROOT` for external repos).
        # `--silent` keeps make echoes out of Cargo's JSON stream (non-JSON lines are skipped
        # anyway).
        command = ["make", "--silent", "-C", str(application_directory(ROOT, app)), APP_PERF_GOAL,
                   f"SEEDDESK_ROOT={ROOT}", f"PERF_CARGO_FLAGS=--message-format=json --jobs {jobs}"]
        target = app_bin_name(app)
    directory.mkdir(parents=True, exist_ok=True)
    log = directory / f"build-{package.replace(':', '-')}.log"
    print(f"Preparing {package} workloads (outside measurements); live log: {log}", flush=True)
    with log.open("wb") as output:  # atomic-write: exempt a live log, appended to as it runs
        os.chmod(log, 0o600)
        result = execute(command, cwd=ROOT, timeout=timeout, output_limit=16 * 1024 * 1024,
                         output_sink=output)
    if result["status"] != "ok":
        raise RuntimeError(f"{package} preparation {result['status']}; see {log}")
    artifacts = []
    for line in result["stdout"].splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if (event.get("reason") == "compiler-artifact" and event.get("executable")
                and event.get("target", {}).get("name") == target
                and event.get("profile", {}).get("test")):
            artifacts.append(event["executable"])
    if len(artifacts) != 1:
        raise RuntimeError(f"expected one exact {package} workload executable, got {len(artifacts)}")
    # Production code generation has no checkout-font fallback. Carry the
    # same verified assets as a runtime before starting any measurements.
    runtime_assets.stage(ROOT, Path(artifacts[0]).parent)
    return artifacts[0]


def parse_measurement(output):
    records = [json.loads(line.split(PREFIX, 1)[1]) for line in output.splitlines() if PREFIX in line]
    if len(records) != 1 or records[0].get("schema") != SCHEMA:
        raise ValueError("workload did not emit exactly one schema-1 measurement (zero selected tests is a failure)")
    result = records[0]
    units = result.get("units_per_operation")
    if not isinstance(units, int) or isinstance(units, bool) or units < 1:
        raise ValueError("workload must declare positive integer units_per_operation")
    for key in ("wall_ns_per_operation", "cpu_ns_per_operation"):
        result[key + "_summary"] = distribution(result[key])
    if len(result["wall_ns_per_operation"]) != len(result["cpu_ns_per_operation"]):
        raise ValueError("wall and CPU sample counts differ")
    return result


def coverage(catalog, results):
    completed = {row["id"] for row in results if row["status"] == "ok"}
    return [{**component,
             "measured_workloads": [case["id"] for case in catalog["cases"]
                                    if case["component"] == component["id"] and case["id"] in completed],
             "status": "partial algorithm coverage" if any(
                 case["component"] == component["id"] and case["id"] in completed
                 for case in catalog["cases"]) else "requires a component workload or live session",
             } for component in catalog["components"]]


def run(args):
    if len(set(args.scales)) != len(args.scales):
        raise ValueError("each scale must be distinct")
    if args.seconds >= args.timeout:
        raise ValueError("--timeout must exceed --seconds, with room for fixture setup and calibration")
    catalog = load_catalog()
    cases = select(catalog["cases"], args.select)
    if not cases:
        raise ValueError("no runnable workload matched; use list to find the component's measurement/extension recipe")
    destination = report_path(args.output)
    exploratory = bool(getattr(args, "exploratory", False))
    started = contention_sample(args.performance_directory)
    report = {"schema": SCHEMA, "kind": "workloads", "provenance": provenance(),
              "configuration": {"scales": args.scales, "samples": args.samples,
                                "timeout_seconds": args.timeout, "jobs": args.jobs,
                                "profile": "release", "concurrency": 1, "seconds_per_case": args.seconds,
                                "exploratory": exploratory},
              "contention": unfinished_contention(started), "comparable": False,
              "results": [], "status": "running"}
    if args.require_quiet_host and started["level"] != "quiet":
        return refuse_contended_host(report, destination)
    print_preflight_contention(started, exploratory=exploratory)
    try:
        binaries = {}
        failed_builds = {}
        for case in cases:
            if case.get("kind") == "command":
                try:
                    run_scenario(case, args, report, destination)
                except (RuntimeError, OSError, ValueError) as error:
                    if not getattr(args, "keep_going", False):
                        raise
                    report["results"].extend({"id": case["id"], "scale": scale, "units": case.get("units", "command invocations"),
                                              "status": "preparation_failed", "error": str(error)}
                                             for scale in args.scales
                                             if not any(row["id"] == case["id"] and row["scale"] == scale
                                                        for row in report["results"]))
                    write_report(destination, report)
                continue
            package = case["package"]
            if package not in binaries and package not in failed_builds:
                try:
                    binaries[package] = build(package, destination.parent, args.build_timeout, args.jobs)
                except (RuntimeError, OSError, ValueError) as error:
                    if not getattr(args, "keep_going", False):
                        raise
                    failed_builds[package] = str(error)
            if package in failed_builds:
                report["results"].extend({"id": case["id"], "scale": scale, "units": case["units"],
                                          "status": "build_failed", "error": failed_builds[package]}
                                         for scale in args.scales)
                write_report(destination, report)
                continue
            for scale in args.scales:
                print(f"Measuring {case['id']} at scale {scale}...", flush=True)
                with tempfile.TemporaryDirectory(prefix="seeddesk-perf-") as temporary:
                    env = dict(os.environ, SEEDDESK_PERF_SCALE=str(scale), SEEDDESK_PERF_SAMPLES=str(args.samples), SEEDDESK_PERF_SECONDS=str(args.seconds))
                    for kind in ("CONFIG", "DATA", "STATE", "CACHE", "RUNTIME"):
                        child_dir = Path(temporary) / kind.lower()
                        child_dir.mkdir(mode=0o700)
                        env[f"XDG_{kind}_HOME" if kind != "RUNTIME" else "XDG_RUNTIME_DIR"] = str(child_dir)
                    try:
                        process = execute([binaries[package], "--exact", case["test"], "--ignored", "--nocapture", "--test-threads=1"],
                                          cwd=temporary, timeout=args.timeout, environment=env)
                    except (RuntimeError, OSError, ValueError) as error:
                        if not getattr(args, "keep_going", False):
                            raise
                        process = {"status": "start_failed", "error": str(error)}
                row = {"id": case["id"], "scale": scale, "units": case["units"], "status": process["status"],
                       "process": process}
                if "error" in process:
                    row["error"] = process["error"]
                if row["status"] == "ok":
                    try:
                        row["measurement"] = parse_measurement(process["stdout"])
                        summary = row["measurement"]["wall_ns_per_operation_summary"]
                        print(f"  median {duration(summary['median'])}/operation; p95 {duration(summary['p95'])}", flush=True)
                    except (ValueError, KeyError, TypeError) as error:
                        row.update(status="invalid_measurement", error=str(error))
                report["results"].append(row)
                report["coverage"] = coverage(catalog, report["results"])
                write_report(destination, report)
        report["observation"] = observe_snapshot(args.performance_directory)
        report["status"] = "ok" if all(row["status"] == "ok" for row in report["results"]) else "failed"
    except (RuntimeError, OSError, ValueError) as error:
        report.update(status="failed", error=str(error))
    except KeyboardInterrupt:
        report.update(status="interrupted")
    finally:
        report["coverage"] = coverage(catalog, report["results"])
        report["contention"] = contention_summary(started, contention_sample(args.performance_directory))
        report["comparable"] = report["contention"]["comparable"]
        write_report(destination, report)
        print(f"{report['status']}: {destination}", flush=True)
        print_contention(report["contention"], exploratory=exploratory)
    return measurement_exit(report, exploratory=exploratory)


def scenario_argv(argv, scale):
    return [arg.replace("{root}", str(ROOT)).replace("{scale}", str(scale)) for arg in argv]


def run_scenario(case, args, report, destination):
    if case.get("prepare"):
        preparation = execute(scenario_argv(case["prepare"], args.scales[0]), cwd=ROOT,
                              timeout=args.build_timeout, output_limit=16 * 1024 * 1024)
        report.setdefault("preparations", []).append({"id": case["id"], **preparation})
        if preparation["status"] != "ok":
            raise RuntimeError(f"{case['id']} preparation {preparation['status']}")
    for scale in args.scales:
        print(f"Measuring command scenario {case['id']} at scale {scale}...", flush=True)
        row = {"id": case["id"], "scale": scale, "units": "command invocations",
               "status": "ok", "process_samples": []}
        # One fresh invocation for warmup, then independent process samples.
        # Use an inner SEEDDESK_PERF producer for operation-only distributions;
        # this adapter deliberately measures the entire command including startup.
        for index in range(args.samples + 1):
            environment = dict(os.environ, SEEDDESK_PERF_SCALE=str(scale),
                               SEEDDESK_PERF_SAMPLES=str(args.samples), SEEDDESK_PERF_SECONDS=str(args.seconds))
            sample = execute(scenario_argv(case["argv"], scale), cwd=ROOT,
                             timeout=args.timeout, environment=environment)
            sample["warmup"] = index == 0
            row["process_samples"].append(sample)
            if sample["status"] != "ok":
                row["status"] = sample["status"]
                break
        if row["status"] == "ok":
            measured = row["process_samples"][1:]
            metrics = {"schema": SCHEMA, "units_per_operation": 1,
                       "wall_ns_per_operation": [sample["wall_seconds"] * 1e9 for sample in measured],
                       "cpu_ns_per_operation": [(sample["user_cpu_seconds"] + sample["system_cpu_seconds"]) * 1e9 for sample in measured]}
            row["measurement"] = parse_measurement(PREFIX + json.dumps(metrics))
        report["results"].append(row)
        write_report(destination, report)


def register(args):
    if not re.fullmatch(r"[a-z0-9][a-z0-9.-]{0,79}", args.name):
        raise ValueError("scenario names use lowercase letters, digits, dots and hyphens")
    argv = args.argv[1:] if args.argv and args.argv[0] == "--" else args.argv
    if not argv:
        raise ValueError("supply an explicit command after --")
    catalog = load_catalog()
    if any(case["id"] == args.name for case in catalog["cases"]):
        raise ValueError("that scenario already exists")
    if args.component not in {entry["id"] for entry in catalog["components"]}:
        raise ValueError("choose a component from list --json")
    destination = ROOT / "performance/scenarios" / (args.name + ".json")
    destination.parent.mkdir(exist_ok=True)
    with destination.open("x") as output:
        json.dump({"id": args.name, "kind": "command", "component": args.component,
                   "description": args.description, "sources": [], "tags": [],
                   "argv": argv, "prepare": []}, output, indent=2)
        output.write("\n")
    print(destination)
    return 0


def observe_snapshot(directory):
    # Retain the documented content-free record, not journals, UI text, or /proc command lines.
    path = Path(directory) / "current.json"
    try:
        if path.stat().st_size > 8 * 1024 * 1024:
            raise ValueError("snapshot exceeds 8 MiB")
        snapshot = json.loads(path.read_text())
        if snapshot.get("schema") not in (5, 6, 7, 8):
            raise ValueError("expected performance snapshot schema 5, 6, 7, or 8")
        age = time.time() - snapshot["captured_unix_seconds"]
        interval = snapshot["interval_seconds"]
        if not (0 <= age <= max(10, interval * 2)):
            return {"status": "stale",
                    "age_seconds": age, "scope": "whole session; phases nest; role rows partition app totals",
                    "snapshot": snapshot}
        if snapshot.get("private"):
            return {"status": "private",
                    "reason": "the lock screen or an administrator password prompt was up during this interval, so it holds no desktop measurements",
                    "age_seconds": age, "scope": "whole session; phases nest; role rows partition app totals",
                    "snapshot": snapshot}
        return {"status": "ok",
                "age_seconds": age, "scope": "whole session; phases nest; role rows partition app totals",
                "snapshot": snapshot}
    except (OSError, ValueError, KeyError, TypeError) as error:
        return {"status": "unavailable", "reason": str(error)}


# Coarse idle thresholds filtering runs concurrent with authoritative build gates (observed gates
# holding 100-350% CPU, 2,084%/3,200 `cpu_busy_percent`, 516% iowait).
# Nothing here waits for a gate, retries, or reads outside the documented record.
GATE_CPU_PERCENT_LIMIT = 50.0
BUSY_CORE_FRACTION_LIMIT = 0.25
LOAD_PER_CORE_LIMIT = 0.5
IOWAIT_CORE_LIMIT = 1.0
GATE_ROLES = ("authoritative_gate", "diagnostic_gate")


def finite(value):
    """One recorded number, or nothing. A malformed field is never a zero."""
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        return None
    return float(value)


def gate_activity(snapshot):
    """Reads `processes.application_roles.<id>.authoritative_gate` (gate sandbox root and its
    process-group descendants) to identify active gates by role rather than guessing from load.
    """
    roles = (snapshot.get("processes") or {}).get("application_roles") or {}
    gates = []
    for application in sorted(roles):
        partition = roles[application]
        if not isinstance(partition, dict):
            continue
        for kind in GATE_ROLES:
            role = partition.get(kind)
            if not isinstance(role, dict):
                continue
            processes = finite(role.get("processes"))
            if not processes or processes < 1:
                continue
            gates.append({"application": application, "role": kind, "processes": int(processes),
                          "cpu_percent": finite(role.get("cpu_percent")) or 0.0,
                          "resident_kib": int(finite(role.get("resident_kib")) or 0)})
    return gates


def contention_sample_of(snapshot):
    sample = {"record": "ok", "level": "unknown", "contended": [], "unmeasured": [], "gates": [],
              "limits": {"gate_cpu_percent": GATE_CPU_PERCENT_LIMIT,
                         "busy_core_fraction": BUSY_CORE_FRACTION_LIMIT,
                         "load_per_core": LOAD_PER_CORE_LIMIT,
                         "iowait_cores": IOWAIT_CORE_LIMIT},
              "run_id": snapshot.get("run_id"), "sequence": snapshot.get("sequence"),
              "captured_unix_seconds": snapshot.get("captured_unix_seconds")}
    sample["gates"] = gate_activity(snapshot)
    gate_cpu = sum(gate["cpu_percent"] for gate in sample["gates"])
    sample["gate_cpu_percent"] = round(gate_cpu, 3)
    if gate_cpu >= GATE_CPU_PERCENT_LIMIT:
        named = ", ".join(f"{gate['application']} {gate['role']} with {gate['processes']} process(es) "
                          f"at {gate['cpu_percent']:.0f}% CPU" for gate in sample["gates"])
        sample["contended"].append(
            f"a trusted build-broker gate is running: {named} "
            f"(limit {GATE_CPU_PERCENT_LIMIT:.0f}%, half a core)")
    system = snapshot.get("system") or {}
    numbers = {}
    for name in ("cpu_cores", "cpu_busy_percent", "cpu_iowait_percent", "load_average_1m"):
        value = finite(system.get(name))
        if value is None:
            sample["unmeasured"].append(f"the snapshot's system section carries no {name}")
        else:
            numbers[name] = value
    cores = numbers.get("cpu_cores", 0.0)
    if cores >= 1 and "cpu_busy_percent" in numbers:
        busy = numbers["cpu_busy_percent"]
        fraction = busy / (100.0 * cores)
        sample.update(cpu_cores=int(cores), cpu_busy_percent=busy, busy_core_fraction=round(fraction, 4))
        if fraction >= BUSY_CORE_FRACTION_LIMIT:
            sample["contended"].append(
                f"{busy:.0f}% of {int(cores) * 100}% CPU is busy, {fraction * 100:.0f}% of the machine "
                f"(limit {BUSY_CORE_FRACTION_LIMIT * 100:.0f}%)")
    if cores >= 1 and "load_average_1m" in numbers:
        load = numbers["load_average_1m"]
        per_core = load / cores
        sample.update(load_average_1m=load, load_per_core=round(per_core, 4))
        if per_core >= LOAD_PER_CORE_LIMIT:
            sample["contended"].append(
                f"load average {load:.2f} is {per_core:.2f} per logical CPU (limit {LOAD_PER_CORE_LIMIT:.2f})")
    if "cpu_iowait_percent" in numbers:
        iowait = numbers["cpu_iowait_percent"]
        iowait_cores = iowait / 100.0
        sample.update(cpu_iowait_percent=iowait, iowait_cores=round(iowait_cores, 4))
        if iowait_cores >= IOWAIT_CORE_LIMIT:
            sample["contended"].append(
                f"iowait {iowait:.0f}% is {iowait_cores:.1f} core(s) waiting on storage "
                f"(limit {IOWAIT_CORE_LIMIT:.1f})")
    sample["level"] = "contended" if sample["contended"] else ("unknown" if sample["unmeasured"] else "quiet")
    return sample


def pool_sandbox_without_performance_record(directory, environ=None):
    """Whether this process runs inside a Test Worker Pool job sandbox where the
    broker's host performance record is intentionally not mounted."""
    env = os.environ if environ is None else environ
    if not (env.get("SEEDDESK_JOB_ID") or env.get("SEEDDESK_TEST_WORKER_LEASE")):
        return False
    if env.get("SEEDDESK_PERFORMANCE"):
        return False
    return Path(directory) == performance_directory({})


def contention_sample(directory):
    """Derives contention from the live record; a missing or stale record yields `unknown`, which is
    never treated as quiet.
    """
    observation = observe_snapshot(directory)
    if observation["status"] not in ("ok", "private"):
        reason = observation.get("reason")
        if observation["status"] == "unavailable" and pool_sandbox_without_performance_record(directory):
            unmeasured = [
                "Test Worker Pool job sandboxes do not mount the broker's host performance record "
                f"(SEEDDESK_PERFORMANCE is unset and {Path(directory) / 'current.json'} is absent); "
                "contention is unmeasured, never zero, so pool runs produce exploratory timings only"
            ]
            extra = {"sandbox": "test_worker_pool"}
        else:
            unmeasured = [f"the performance record is {observation['status']}"
                          + (f" ({reason})" if reason else "")
                          + "; contention is unmeasured, never zero"]
            extra = {}
        return {"record": observation["status"], "level": "unknown", "gates": [],
                "contended": [],
                "unmeasured": unmeasured,
                "limits": {"gate_cpu_percent": GATE_CPU_PERCENT_LIMIT,
                           "busy_core_fraction": BUSY_CORE_FRACTION_LIMIT,
                           "load_per_core": LOAD_PER_CORE_LIMIT,
                           "iowait_cores": IOWAIT_CORE_LIMIT},
                **extra}
    sample = contention_sample_of(observation["snapshot"])
    sample["record"] = observation["status"]
    sample["age_seconds"] = round(float(observation["age_seconds"]), 3)
    return sample


def unfinished_contention(before):
    return {"verdict": "unknown", "comparable": False, "before": before, "after": None,
            "notes": ["the run has not finished, so no closing sample has been read"]}


def contention_summary(before, after):
    levels = (before["level"], after["level"])
    verdict = "contended" if "contended" in levels else ("unknown" if "unknown" in levels else "quiet")
    notes = []
    for name, sample in (("before", before), ("after", after)):
        for reason in sample["contended"] + sample["unmeasured"]:
            notes.append(f"{name}: {reason}")
    if (before.get("sequence") is not None
            and (before.get("run_id"), before.get("sequence")) == (after.get("run_id"), after.get("sequence"))):
        notes.append("both ends read the same snapshot: the run finished inside one recorded interval, so "
                     "contention that started and ended inside it is invisible here")
    return {"verdict": verdict, "comparable": verdict == "quiet", "before": before, "after": after,
            "notes": notes,
            "scope": "the broker's own content-free system and gate-role numbers; no other process is read",
            "interpretation": (
                "Only a quiet verdict may be compared with another report. The closing sample also contains "
                "this runner's own preparation and workload CPU, and the record is written about once a "
                "minute, so a burst entirely between two samples is not visible. Nothing here waits for a "
                "gate to finish.")}


EXPLORATORY_ADVICE = "Keep it as an exploratory number; measure again on a quiet machine to compare."
POOL_EXPLORATORY_ADVICE = (
    "Keep it as an exploratory number (pass --exploratory to exit 0 for intentional pool runs); "
    "measure outside a Test Worker Pool sandbox on a quiet machine to compare."
)
EXPLORATORY_REQUESTED_ADVICE = (
    "Measured with --exploratory (exit 0); the report remains comparable: false "
    "and cannot be compared with another report."
)
REFUSAL_ADVICE = "Nothing was measured: --require-quiet-host refuses a busy machine rather than timing one."
POOL_REFUSAL_ADVICE = (
    "Nothing was measured: --require-quiet-host cannot succeed inside a Test Worker Pool job sandbox "
    "because the broker's host performance record is not mounted there. Pass --exploratory for "
    "exploratory pool runs, or measure outside a pool sandbox on a quiet host for comparable timings."
)


def print_preflight_contention(before, *, exploratory=False):
    if before["level"] == "quiet":
        if exploratory:
            print("Host contention preflight: quiet at start (--exploratory requested; "
                  "comparability will still be rechecked after the run).", flush=True)
        else:
            print("Host contention preflight: quiet at start; comparability will be rechecked after the run.",
                  flush=True)
        return
    detail = "; ".join(before["contended"] + before["unmeasured"]) or "no detail retained"
    if exploratory:
        print(f"Host contention preflight: {before['level']} at start ({detail}). "
              "Running with --exploratory: report will record comparable: false and exit 0 if all cases succeed.",
              flush=True)
        return
    print(f"Host contention preflight: {before['level']} at start ({detail}). "
          "Measurements will be exploratory only (comparable: false, exit 2); pass --exploratory to keep exit 0 "
          "for exploratory checks, or --require-quiet-host to refuse before building.",
          flush=True)


def print_contention(summary, advice=EXPLORATORY_ADVICE, *, exploratory=False):
    """Loud enough that a contended number cannot be mistaken for a quiet one."""
    if summary["comparable"]:
        print("Host contention: quiet at both ends; these numbers may be compared.", flush=True)
        return
    rule = "!" * 78
    if exploratory and advice == EXPLORATORY_ADVICE:
        header = f"HOST CONTENTION {summary['verdict'].upper()}: EXPLORATORY ONLY, NOT USABLE FOR COMPARISON."
        shown_advice = EXPLORATORY_REQUESTED_ADVICE
    else:
        header = f"HOST CONTENTION {summary['verdict'].upper()}: NOT USABLE FOR COMPARISON."
        if advice == EXPLORATORY_ADVICE and (summary.get("before") or {}).get("sandbox") == "test_worker_pool":
            shown_advice = POOL_EXPLORATORY_ADVICE
        else:
            shown_advice = advice
    lines = [rule, header]
    lines += [f"  {note}" for note in summary["notes"]]
    lines.append(f"  {shown_advice}")
    lines.append(rule)
    print("\n".join(lines), file=sys.stderr, flush=True)


def measurement_exit(report, *, exploratory=False):
    if report["status"] != "ok":
        return 1
    return 0 if report.get("comparable") or exploratory else 2


def refuse_contended_host(report, destination):
    """--require-quiet-host: answer the record's own evidence, never wait for it."""
    before = report["contention"]["before"]
    report["status"] = "refused_contended_host"
    report["contention"]["verdict"] = before["level"]
    report["contention"]["notes"] = [f"before: {reason}" for reason in before["contended"] + before["unmeasured"]]
    write_report(destination, report)
    advice = POOL_REFUSAL_ADVICE if before.get("sandbox") == "test_worker_pool" else REFUSAL_ADVICE
    print_contention(report["contention"], advice)
    print(f"{report['status']}: {destination}", flush=True)
    return 1


def observe(args):
    destination = report_path(args.output)
    report = {"schema": SCHEMA, "kind": "observation", "provenance": provenance(), "samples": []}
    started_unix = time.time()
    deadline = time.monotonic() + args.seconds
    seen = set()
    try:
        while True:
            result = observe_snapshot(args.performance_directory)
            snapshot = result.get("snapshot", {})
            key = (snapshot.get("run_id"), snapshot.get("sequence"))
            if key not in seen:
                seen.add(key)
                report["samples"].append(result)
                write_report(destination, report)
            if time.monotonic() >= deadline:
                break
            # sleep: exempt the broker writes its snapshots on its own cadence without an event, and this observation samples them for --seconds by design
            time.sleep(min(1, max(0, deadline - time.monotonic())))
        # Use the existing exact run/minute join; keep its own explicit missing evidence.
        result = execute([sys.executable, str(ROOT / "scripts/frame_stalls.py"), "--json",
                          "--performance-dir", str(args.performance_directory)],
                         cwd=ROOT, timeout=30, output_limit=8 * 1024 * 1024)
        report["frame_stalls"] = json.loads(result["stdout"]) if result["status"] == "ok" else {"status": "unavailable", "reason": result["stderr"]}
    except KeyboardInterrupt:
        report["interrupted"] = True
    identities = [(row["snapshot"].get("run_id"), row["snapshot"].get("sequence"))
                  for row in report["samples"] if "snapshot" in row]
    gaps = sum(max(0, later[1] - earlier[1] - 1) for earlier, later in zip(identities, identities[1:])
               if earlier[0] == later[0] and isinstance(earlier[1], int) and isinstance(later[1], int))
    new_samples = sum(row.get("snapshot", {}).get("captured_unix_seconds", 0) >= started_unix
                      for row in report["samples"])
    private_samples = sum(row["status"] == "private" for row in report["samples"])
    report["sampling"] = {"requested_seconds": args.seconds, "started_unix_seconds": started_unix,
                          "ended_unix_seconds": time.time(), "new_snapshots": new_samples,
                          "private_snapshots": private_samples,
                          "missing_sequences": gaps, "sessions": len({item[0] for item in identities}),
                          "scope": "snapshots retain their complete native intervals; no interpolation or rescaling"}
    complete = (report["samples"] and all(row["status"] == "ok" for row in report["samples"])
                and not gaps and (args.seconds == 0 or new_samples > 0) and not report.get("interrupted"))
    report["status"] = "ok" if complete else "incomplete"
    write_report(destination, report)
    print(f"{report['status']}: {destination}")
    return 0 if report["status"] == "ok" else 1


def command(args):
    argv = args.argv[1:] if args.argv and args.argv[0] == "--" else args.argv
    if not argv:
        raise ValueError("command requires an executable and arguments after --")
    destination = report_path(args.output)
    exploratory = bool(getattr(args, "exploratory", False))
    started = contention_sample(args.performance_directory)
    report = {"schema": SCHEMA, "kind": "command", "provenance": provenance(),
              "id": args.name, "component": args.component, "argv": argv,
              "configuration": {"warmup": args.warmup, "repeats": args.repeats, "timeout_seconds": args.timeout,
                                "exploratory": exploratory},
              "contention": unfinished_contention(started), "comparable": False,
              "results": [], "status": "running"}
    if args.require_quiet_host and started["level"] != "quiet":
        return refuse_contended_host(report, destination)
    print_preflight_contention(started, exploratory=exploratory)
    try:
        for index in range(args.warmup + args.repeats):
            import host_storage
            trees = [(Path(args.cwd) / tree).resolve() for tree in (getattr(args, "output_tree", ()) or ())]
            before = [host_storage.allocated_outputs(tree) for tree in trees]
            result = execute(argv, cwd=Path(args.cwd).resolve(), timeout=args.timeout)
            after = [host_storage.allocated_outputs(tree) for tree in trees]
            if trees:
                result["retained_outputs"] = [
                    {"tree": number, "before": left, "after": right,
                     "net_allocated_growth_bytes": None if left is None or right is None else
                     right["allocated_bytes"] - left["allocated_bytes"]}
                    for number, (left, right) in enumerate(zip(before, after))]
                result["retained_outputs_scope"] = "allocated files at command boundaries; transient peaks and unobserved files are not measured"
            result["warmup"] = index < args.warmup
            report["results"].append(result)
            write_report(destination, report)
            if result["status"] != "ok":
                break
        measured = [row for row in report["results"] if not row["warmup"] and row["status"] == "ok"]
        report["status"] = "ok" if len(measured) == args.repeats else "failed"
        if measured:
            report["summary"] = {key: distribution([row[key] for row in measured]) for key in
                                 ("wall_seconds", "user_cpu_seconds", "system_cpu_seconds", "max_rss_kib", "major_faults", "input_blocks", "output_blocks")}
    except KeyboardInterrupt:
        report["status"] = "interrupted"
    except (OSError, ValueError) as error:
        report.update(status="failed", error=str(error))
    finally:
        report["contention"] = contention_summary(started, contention_sample(args.performance_directory))
        report["comparable"] = report["contention"]["comparable"]
        write_report(destination, report)
        print(f"{report['status']}: {destination}")
        print_contention(report["contention"], exploratory=exploratory)
    return measurement_exit(report, exploratory=exploratory)


def comparison(before, after):
    if before.get("schema") != SCHEMA or after.get("schema") != SCHEMA:
        raise ValueError("unsupported report schema")
    if before.get("kind") != "workloads" or after.get("kind") != "workloads":
        raise ValueError("compare expects two workload reports")
    warnings = []
    comparable = True
    for name, report in (("before", before), ("after", after)):
        summary = report.get("contention")
        if not isinstance(summary, dict):
            comparable = False
            warnings.append(f"the {name} report predates host-contention recording, so its machine's load is unknown")
        elif not summary.get("comparable"):
            comparable = False
            detail = "; ".join(summary.get("notes") or []) or "no detail retained"
            warnings.append(f"the {name} report was measured on a {summary.get('verdict')} host: {detail}")
    for key in ("machine", "kernel", "logical_cpus", "affinity", "cpu_model", "governors", "catalog_sha256"):
        if before["provenance"].get(key) != after["provenance"].get(key):
            warnings.append(f"different {key}")
    if before.get("configuration") != after.get("configuration"):
        warnings.append("different measurement configuration")
    if before["provenance"].get("dirty") or after["provenance"].get("dirty"):
        warnings.append("a report used dirty source; commit IDs alone do not reproduce it")
    previous = {(row["id"], row["scale"]): row for row in before["results"]}
    current = {(row["id"], row["scale"]): row for row in after["results"]}
    rows = []
    for key in sorted(previous.keys() | current.keys()):
        left, right = previous.get(key), current.get(key)
        row = {"id": key[0], "scale": key[1]}
        if left is None or right is None or left["status"] != "ok" or right["status"] != "ok":
            row["status"] = "missing or failed measurement"
        elif left["measurement"]["units_per_operation"] != right["measurement"]["units_per_operation"]:
            row["status"] = "different workload dimensions"
        else:
            row["status"] = "compared"
            for metric in ("wall_ns_per_operation", "cpu_ns_per_operation"):
                a, b = distribution(left["measurement"][metric]), distribution(right["measurement"][metric])
                row[metric] = {"before": a, "after": b,
                               "median_change_percent": (b["median"] / a["median"] - 1) * 100 if a["median"] else None}
        rows.append(row)
    return {"warnings": warnings, "comparable": comparable, "results": rows,
            "interpretation": "Descriptive batch timing, not a statistical verdict or a latency gate. Alternate baseline/candidate runs on the same idle machine. "
                              "Both reports must have measured a quiet host; a contended or unrecorded one is exploratory and its differences mean nothing."}


def fixtures(args):
    directory = Path(args.directory).resolve()
    directory.mkdir(parents=True, exist_ok=False)
    count = args.scale * 1024
    manifest = {"schema": SCHEMA, "generator": 1, "scale": args.scale, "files": []}
    def record(path):
        data = path.read_bytes()
        manifest["files"].append({"name": str(path.relative_to(directory)), "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()})
    for name, content in {
        "document.txt": "Synthetic document λ: search needle and repeated words.\n" * count,
        "conversation.md": "# Synthetic message\n**Bold**, `code`, and a [link](https://example.invalid).\n\n" * count,
        "table.csv": "id,value,label\n" + "".join(f"{i},{i % 97},synthetic-{i}\n" for i in range(count)),
        "terminal.txt": "".join(f"\x1b[3{i % 8}mSynthetic row {i}\x1b[0m\r\n" for i in range(count)),
    }.items():
        path = directory / name
        atomic_file.write_text(path, content)
        record(path)
    entries = directory / "directory"
    entries.mkdir()
    for index in range(count):
        path = entries / f"item-{index:06}.txt"
        atomic_file.write_text(path, f"synthetic {index}\n")
        record(path)
    side = min(2048, 128 * args.scale)
    path = directory / "image.ppm"
    atomic_file.write_bytes(path, f"P6\n{side} {side}\n255\n".encode() + bytes((50, 100, 150)) * side * side)
    record(path)
    path = directory / "audio.wav"
    with atomic_file.replacing(path, "wb") as output, wave.open(output, "wb") as audio:
        audio.setnchannels(1)
        audio.setsampwidth(2)
        audio.setframerate(48000)
        second = b"".join(struct.pack("<h", int(4000 * math.sin(2 * math.pi * 440 * i / 48000))) for i in range(48000))
        for _ in range(args.scale):
            audio.writeframesraw(second)
    record(path)
    write_report(directory / "manifest.json", manifest)
    print(directory)
    return 0


def parser():
    result = argparse.ArgumentParser(description=__doc__)
    commands = result.add_subparsers(dest="operation", required=True)
    listing = commands.add_parser("list", help="search workloads and coverage/extension recipes")
    listing.add_argument("query", nargs="?", default="all")
    listing.add_argument("--json", action="store_true")
    sweep = commands.add_parser("run", help="build once, then measure selected ignored workloads")
    sweep.add_argument("--select", default="all")
    sweep.add_argument("--keep-going", action="store_true",
                       help="retain failed build/preparation rows and continue independent workloads")
    sweep.add_argument("--scales", nargs="+", type=bounded_integer(1, 64), default=[1, 4, 16])
    sweep.add_argument("--samples", type=bounded_integer(3, 200), default=31)
    sweep.add_argument("--seconds", type=bounded_integer(0, 600), default=0, help="sustain each Rust case/scale, excluding calibration; command scenarios receive SEEDDESK_PERF_SECONDS (0: sample batches only)")
    sweep.add_argument("--jobs", type=bounded_integer(1, 32), default=4)
    sweep.add_argument("--build-timeout", type=bounded_integer(1, 7200), default=1800)
    sweep.add_argument("--timeout", type=bounded_integer(1, 3600), default=60)
    capture = commands.add_parser("observe", help="read all existing live component measurements")
    capture.add_argument("--seconds", type=bounded_integer(0, 3600), default=0)
    limits = commands.add_parser("resources", help="report descriptor and watcher limits with an eight-instance probe")
    limits.add_argument("--output")
    for sub in (sweep, capture):
        sub.add_argument("--performance-directory", default=str(performance_directory()))
        sub.add_argument("--output")
    external = commands.add_parser("command", help="repeat any explicit synthetic workload without a shell")
    external.add_argument("--name", required=True)
    external.add_argument("--component", required=True)
    external.add_argument("--warmup", type=bounded_integer(0, 20), default=1)
    external.add_argument("--repeats", type=bounded_integer(1, 200), default=5)
    external.add_argument("--timeout", type=bounded_integer(1, 3600), default=60)
    external.add_argument("--cwd", default=str(ROOT))
    external.add_argument("--performance-directory", default=str(performance_directory()))
    external.add_argument("--output")
    external.add_argument("--output-tree", action="append", default=[],
                          help="measure allocated output bytes before and after each command; incomplete scans stay unknown")
    external.add_argument("argv", nargs=argparse.REMAINDER)
    for sub in (sweep, external):
        mode = sub.add_mutually_exclusive_group()
        mode.add_argument("--require-quiet-host", action="store_true",
                          help="refuse to build or measure when the record already shows contention or is missing "
                               "(cannot succeed inside a Test Worker Pool job sandbox without --performance-directory)")
        mode.add_argument("--exploratory", action="store_true",
                          help="declare an exploratory run up front: still records real contention evidence and keeps "
                               "comparable: false when the host is not proven quiet, but exits 0 instead of 2 on success")
    register_parser = commands.add_parser("register", help="retain an explicit command as a discoverable scenario")
    register_parser.add_argument("--name", required=True)
    register_parser.add_argument("--component", required=True)
    register_parser.add_argument("--description", required=True)
    register_parser.add_argument("argv", nargs=argparse.REMAINDER)
    compare = commands.add_parser("compare", help="compare workload distributions, retaining missing rows")
    compare.add_argument("before", type=Path)
    compare.add_argument("after", type=Path)
    fixture = commands.add_parser("fixtures", help="create deterministic synthetic documents/media in a new directory")
    fixture.add_argument("directory")
    fixture.add_argument("--scale", type=bounded_integer(1, 64), default=1)
    return result


def measurement_identity(args):
    """Content-free pool history for semantic work, independent of output paths."""
    settings = {name: value for name, value in vars(args).items()
                if name not in {"argv", "cwd", "output", "performance_directory"}}
    digest = hashlib.sha256(json.dumps(settings, sort_keys=True).encode()).hexdigest()
    return f"performance:{args.operation}:{digest}"


def main(argv=None):
    arguments = list(sys.argv[1:] if argv is None else argv)
    args = parser().parse_args(arguments)
    try:
        if args.operation == "list":
            catalog = load_catalog()
            selected = {kind: select(catalog[kind], args.query)
                        for kind in ("cases", "components")}
            if args.json:
                print(json.dumps(selected, indent=2))
            else:
                for case in selected["cases"]:
                    print(f"{case['id']:24} {case['description']}")
                for component in selected["components"]:
                    print(f"\n{component['id']}: {component['evidence']}\n  {component['extension']}")
            return 0 if any(selected.values()) else 1
        if args.operation == "compare":
            result = comparison(json.loads(args.before.read_text()), json.loads(args.after.read_text()))
            print(json.dumps(result, indent=2))
            if not result["comparable"]:
                print("These two reports are not comparable; read the warnings above.", file=sys.stderr)
                return 2
            return 0
        return {"run": run, "observe": observe, "command": command, "fixtures": fixtures,
                "register": register, "resources": resources}[args.operation](args)
    except (OSError, ValueError, RuntimeError) as error:
        print(f"Performance diagnostic failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
