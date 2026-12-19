#!/usr/bin/env python3
"""Measure build-cache-cold and build-cache-warm production releases.

Cold means every runtime component's own production Cargo target is absent;
warm is the same targets once the cold run filled them. The fault executables
are no release build (`scripts/runtime_components.py fault`), so nothing here
measures them.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import signal
import stat
import subprocess
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
from dependency_security_attempt import (
    ATTEMPT_REQUIRED_ENVIRONMENT,
    AttemptError,
    inherited_attempt_descriptors,
)


ROOT = SCRIPTS.parent
DEFAULT_PARENT = ROOT / ".artifacts/release-build-benchmarks"
CARGO_CACHE_MARKER = Path("release/.fingerprint")
# Where `scripts/release-builds.py` compiles each runtime component, below the
# production target.
COMPONENT_TARGET = Path("seeddesk-component-targets")
COMPONENTS = ("mutator", "desktop", "root")


class BenchmarkError(RuntimeError):
    """The benchmark could not establish comparable release-build evidence."""


def _git(*arguments: str) -> str:
    result = subprocess.run(
        ["/usr/bin/git", "-C", os.fspath(ROOT), *arguments],
        text=True,
        capture_output=True,
        timeout=30,
    )
    if result.returncode != 0:
        raise BenchmarkError(
            f"Git could not identify the benchmark source: {result.stderr.strip()}"
        )
    return result.stdout.rstrip("\n")


def _owned_real_directory(path: Path, label: str) -> None:
    path.mkdir(mode=0o755, parents=True, exist_ok=True)
    metadata = path.lstat()
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or stat.S_ISLNK(metadata.st_mode)
        or metadata.st_uid != os.geteuid()
    ):
        raise BenchmarkError(
            f"the {label} must be a real directory owned by this user: {path}"
        )


def _write_json(path: Path, value: object) -> None:
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}")
    try:
        with temporary.open("x", encoding="utf-8") as output:
            json.dump(value, output, indent=2, sort_keys=True)
            output.write("\n")
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def _write_text(path: Path, value: str) -> None:
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}")
    try:
        with temporary.open("x", encoding="utf-8") as output:
            output.write(value)
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def _is_warm_cache(cache: Path) -> bool:
    return (cache / CARGO_CACHE_MARKER).is_dir() or any((cache / "release/build").glob("*/*/fingerprint"))


def _run_once(
    label: str,
    command: list[str],
    environment: dict[str, str],
    log: Path,
    caches: tuple[Path, ...],
    attempt_descriptors: tuple[int, ...],
) -> dict[str, object]:
    cache_states = {
        os.fspath(cache): (
            "warm" if _is_warm_cache(cache) else "cold"
        )
        for cache in caches
    }
    distinct_states = set(cache_states.values())
    build_cache_state = (
        next(iter(distinct_states)) if len(distinct_states) == 1 else "mixed"
    )
    started = time.monotonic_ns()
    with log.open("xb") as output:
        process = subprocess.Popen(
            command,
            cwd=ROOT,
            env=environment,
            stdout=output,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            pass_fds=attempt_descriptors,
        )
        try:
            returncode = process.wait()
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()
            raise
    finished = time.monotonic_ns()
    return {
        "label": label,
        "build_cache_state_before": build_cache_state,
        "variant_cache_states_before": cache_states,
        "duration_seconds": (finished - started) / 1_000_000_000,
        "returncode": returncode,
        "log": log.name,
    }


def _precheck_dependencies(
    environment: dict[str, str],
    log: Path,
    production_target: Path,
    attempt_descriptors: tuple[int, ...],
) -> None:
    with log.open("xb") as output:
        result = subprocess.run(
            [
                "/usr/bin/python3",
                "-I",
                os.fspath(ROOT / "scripts/dependency_security_attempt.py"),
                "check",
                "--root",
                os.fspath(ROOT),
                "--manifest",
                os.fspath(ROOT / "Cargo.toml"),
                "--cache-directory",
                os.fspath(production_target / "seeddesk-dependency-security"),
                "--required",
            ],
            cwd=ROOT,
            env=environment,
            stdout=output,
            stderr=subprocess.STDOUT,
            pass_fds=attempt_descriptors,
            timeout=900,
        )
    if result.returncode != 0:
        raise BenchmarkError(
            "the release benchmark dependency precheck failed with status "
            f"{result.returncode}; inspect {log}"
        )


def _enter_dependency_attempt() -> tuple[int, ...]:
    required = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
    if required is None:
        os.execv(
            "/usr/bin/python3",
            [
                "/usr/bin/python3",
                "-I",
                os.fspath(ROOT / "scripts/dependency_security_attempt.py"),
                "coordinate",
                "--root",
                os.fspath(ROOT),
                "--",
                "/usr/bin/python3",
                "-I",
                os.fspath(Path(__file__).resolve()),
                *sys.argv[1:],
            ],
        )
        raise AssertionError("execv returned")
    if required != "1":
        raise BenchmarkError("the dependency-security attempt marker is malformed")
    try:
        return inherited_attempt_descriptors(required=True)
    except AttemptError as error:
        raise BenchmarkError(
            f"the live dependency-security attempt is unavailable: {error}"
        ) from error


def _arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output-parent",
        type=Path,
        default=DEFAULT_PARENT,
        help="absolute directory below which a new retained benchmark is created",
    )
    return parser.parse_args()


def main() -> int:
    arguments = _arguments()
    output_parent = arguments.output_parent
    if not output_parent.is_absolute():
        print("The release benchmark output parent must be absolute.", file=sys.stderr)
        return 2
    try:
        attempt_descriptors = _enter_dependency_attempt()
        head = _git("rev-parse", "--verify", "HEAD")
        if _git("status", "--porcelain", "--untracked-files=normal"):
            raise BenchmarkError(
                "commit the source before benchmarking so both runs compile one exact revision"
            )
        _owned_real_directory(output_parent, "release benchmark output parent")
        stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        directory = output_parent / f"{stamp}-{head[:12]}-{os.getpid()}"
        directory.mkdir(mode=0o700)
        work = directory / "work"
        work.mkdir(mode=0o700)
        production_target = work / "production-target"
        caches = tuple(production_target / COMPONENT_TARGET / component for component in COMPONENTS)
        command = [
            os.fspath(ROOT / "scripts/release-builds.py"),
            "--production-target-dir",
            os.fspath(production_target),
            "--production-build-id",
            head,
        ]
        environment = os.environ.copy()
        _precheck_dependencies(
            environment,
            directory / "representative-dependency-security.log",
            production_target,
            attempt_descriptors,
        )
        if any(cache.exists() for cache in caches):
            raise BenchmarkError(
                "a component release cache existed before the cold benchmark"
            )
        runs: list[dict[str, object]] = []
        for label in ("build-cache-cold", "build-cache-warm"):
            _precheck_dependencies(
                environment,
                directory / f"{label}-dependency-security.log",
                production_target,
                attempt_descriptors,
            )
            print(f"Starting the {label} release build benchmark.", flush=True)
            run = _run_once(
                label,
                command,
                environment,
                directory / f"{label}.log",
                caches,
                attempt_descriptors,
            )
            runs.append(run)
            print(
                f"The {label} release build took {run['duration_seconds']:.3f}s.",
                flush=True,
            )
            if run["returncode"] != 0:
                raise BenchmarkError(
                    f"the {label} release build failed with status {run['returncode']}; "
                    f"inspect {directory / str(run['log'])}"
                )
        if runs[0]["build_cache_state_before"] != "cold" or runs[1][
            "build_cache_state_before"
        ] != "warm":
            raise BenchmarkError(
                "the benchmark did not observe the required cold-then-warm Cargo build-cache sequence"
            )
        if _git("rev-parse", "--verify", "HEAD") != head or _git(
            "status", "--porcelain", "--untracked-files=normal"
        ):
            raise BenchmarkError("the exact benchmark source changed while the runs executed")
        cold = float(runs[0]["duration_seconds"])
        warm = float(runs[1]["duration_seconds"])
        summary = {
            "schema": 2,
            "revision": head,
            "runs": runs,
            "warm_seconds_saved": cold - warm,
            "warm_to_cold_ratio": warm / cold if cold else None,
            "cache_protocol": {
                "component_caches_cold_then_warm": True,
                "variant_output_paths_remain_exact_and_distinct": True,
                "dependency_security_prechecked_outside_timed_interval": True,
                "shared_registry_cache_not_cleared": True,
                "kernel_page_cache_not_cleared": True,
                "source_unchanged": True,
            },
        }
        _write_json(directory / "summary.json", summary)
        _write_text(
            directory / "summary.txt",
            "\n".join(
                [
                    "SeedDesk isolated release-cache benchmark",
                    f"revision: {head}",
                    f"build-cache-cold: {cold:.3f}s",
                    f"build-cache-warm: {warm:.3f}s",
                    f"warm seconds saved: {cold - warm:.3f}s",
                    f"warm/cold ratio: {warm / cold:.3f}",
                    "Cold means every runtime component's production Cargo target",
                    "began absent. The exact dependency-security precheck ran",
                    "before each timed interval.",
                    "The Cargo registry and kernel page cache were deliberately left",
                    "uncontrolled.",
                    "",
                ]
            ),
        )
        print(f"Retained benchmark: {directory}")
        return 0
    except KeyboardInterrupt:
        print("Release build benchmark was interrupted.", file=sys.stderr)
        return 130
    except (BenchmarkError, OSError, subprocess.SubprocessError) as error:
        print(f"Release build benchmark failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
