"""One read-only, bounded observation; invoked only inside the disposable guest."""
import json
import pathlib
import subprocess
import sys
import time

limit = 256 * 1024
result = {"collection_started_monotonic_ns": time.monotonic_ns()}
try:
    with (pathlib.Path(sys.argv[1]) / "current.json").open("rb") as source:
        record = source.read(limit + 1)
    if len(record) > limit:
        raise ValueError("performance record exceeds limit")
    result["performance"] = json.loads(record)
except (OSError, ValueError) as error:
    result["performance_error"] = type(error).__name__
# This anchor brackets the read above. Unix timestamps in records have one-second
# resolution. Host round-trip bounds and that quantization remain in the report.
result["guest_realtime_ms"] = time.time_ns() // 1_000_000
result["guest_monotonic_ms"] = time.monotonic_ns() // 1_000_000
try:
    # Bound stdout while the child runs, and reap it on every path.
    with subprocess.Popen(
        ["timeout", "1s", "/opt/seeddesk/seeddeskctl", "observe-desktop"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ) as child:
        try:
            data = child.stdout.read(limit + 1)
            if len(data) > limit:
                raise ValueError("observation exceeds limit")
            if child.wait(timeout=2) != 0:
                raise ValueError("observation unavailable")
            result["canonical"] = json.loads(data)
        finally:
            if child.poll() is None:
                child.kill()
            child.wait()
except (OSError, ValueError, subprocess.TimeoutExpired) as error:
    result["canonical_error"] = type(error).__name__
result["collection_completed_monotonic_ns"] = time.monotonic_ns()
print(json.dumps(result, separators=(",", ":")))
