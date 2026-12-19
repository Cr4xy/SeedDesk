from __future__ import annotations

import errno
import json
import os
from pathlib import Path
import stat
import sys
import time


MAXIMUM_RECORD_BYTES = 32768
MAXIMUM_PATH_BYTES = 2048
MAXIMUM_LEVELS = 32
NANOSECONDS = 1_000_000_000


def bounded_read(path, maximum):
    with path.open("rb") as stream:
        value = stream.read(maximum + 1)
    if len(value) > maximum:
        raise ValueError("read_bound")
    return value


def birth(process):
    fields = bounded_read(process / "stat", 8192).rsplit(b")", 1)[1].split()
    return int(fields[19])


def clock_sample():
    before = time.time_ns()
    boot = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
    return {"realtime_before_ns": before, "boottime_ns": boot,
            "realtime_after_ns": time.time_ns()}


def metadata(value, lower, upper):
    changed = max(value.st_mtime_ns, value.st_ctime_ns)
    return {"device": value.st_dev, "inode": value.st_ino,
            "type": stat.S_IFMT(value.st_mode), "mtime_ns": value.st_mtime_ns,
            "ctime_ns": value.st_ctime_ns, "last_changed_ns": changed,
            "before_lower_bound": changed < lower, "before_upper_bound": changed < upper}


def inspect_path(path, lower, upper):
    value = {}
    try:
        value["entry"] = metadata(path.lstat(), lower, upper)
    except OSError as error:
        value["lstat_errno"] = error.errno
        return value
    try:
        value["target"] = metadata(path.stat(), lower, upper)
    except OSError as error:
        value["follow_stat_errno"] = error.errno
    return value


def observe(pid, uid):
    record = {"schema": 1, "service": "wireplumber.service", "main_pid": pid,
              "expected_uid": uid, "complete": False, "clock_before": clock_sample()}
    process = Path("/proc") / str(pid)
    step = "process_identity"
    try:
        record["uid"] = process.stat().st_uid
        if pid <= 1 or record["uid"] != uid:
            raise ValueError("service_identity")
        record["start_ticks"] = birth(process)
        installed = Path("/usr/bin/wireplumber").stat()
        running = (process / "exe").stat()
        record["installed_executable_matches"] = (
            installed.st_dev, installed.st_ino) == (running.st_dev, running.st_ino)
        if not record["installed_executable_matches"]:
            raise ValueError("service_executable")
        record["executable"] = {"device": running.st_dev, "inode": running.st_ino}

        # Decode only the two values which select this one refused search root.
        step = "data_selection"
        selected = {}
        for pair in bounded_read(process / "environ", 65536).split(b"\0"):
            key, separator, value = pair.partition(b"=")
            if separator and key in (b"HOME", b"XDG_DATA_HOME"):
                name = key.decode("ascii")
                if name in selected or len(value) > MAXIMUM_PATH_BYTES:
                    raise ValueError("environment_bound_or_duplicate")
                selected[name] = value.decode("utf-8")
        record["selection"] = {name: {"present": name in selected,
                                      **({"value": selected[name]} if name in selected else {})}
                               for name in ("HOME", "XDG_DATA_HOME")}
        if "HOME" not in selected or not Path(selected["HOME"]).is_absolute():
            raise ValueError("home_unavailable_or_relative")
        data = (Path(selected["XDG_DATA_HOME"]) if "XDG_DATA_HOME" in selected
                else Path(selected["HOME"]) / ".local/share")
        if not data.is_absolute():
            raise ValueError("data_home_relative")
        candidate = data / "wireplumber"
        if len(str(candidate).encode()) > MAXIMUM_PATH_BYTES:
            raise ValueError("candidate_bound")
        record["data_home"] = str(data)
        record["search_root"] = str(candidate)
        record["selection_source"] = ("XDG_DATA_HOME" if "XDG_DATA_HOME" in selected
                                      else "HOME_default")
        step = "startup_inputs"
        boot_lines = bounded_read(Path("/proc/stat"), 1048576).splitlines()
        boot = int(next(line[6:] for line in boot_lines if line.startswith(b"btime ")))
        ticks = os.sysconf("SC_CLK_TCK")
        if ticks <= 0:
            raise ValueError("tick_rate")
        lower = boot * NANOSECONDS + record["start_ticks"] * NANOSECONDS // ticks
        tick_ceiling = (NANOSECONDS + ticks - 1) // ticks
        upper = lower + NANOSECONDS + tick_ceiling
        record["startup_bound"] = {
            "btime_seconds": boot, "ticks_per_second": ticks,
            "tick_quantization_ceiling_ns": tick_ceiling,
            "integer_lower_ns": lower, "integer_upper_ns": upper,
            "method": "btime_plus_tick_floor; diagnostic_only; core_uses_from_secs_f64",
            "uncertainty": "btime_whole_second_plus_one_start_tick; diagnostic_ceiling_not_measured_birth",
            "clock_assumptions": "unchanged_realtime_offset_between_boot_start_and_sample",
            "interpretation": "false_lower_is_not_after_actual_birth"}

        # These fixed descendants distinguish the documented PermissionStore
        # first-table directory creation from other data-root changes. Read no
        # directory listing, file content or unrelated environment value.
        step = "fixed_descendants"
        base = process / "root" / str(data).lstrip("/")
        record["descendants"] = {
            name: inspect_path(base / name, lower, upper)
            for name in ("flatpak", "flatpak/db", "wireplumber")}

        # Match the guard's lstat walk through the same kernel process root.
        # Unlike the guard this observer never grants/refuses Camera access.
        step = "ancestor_walk"
        path = process / "root" / str(candidate).lstrip("/")
        levels = record["levels"] = []
        for level in range(MAXIMUM_LEVELS):
            row = {"level": level}
            levels.append(row)
            try:
                entry = path.lstat()
            except OSError as error:
                row["lstat_errno"] = error.errno
                if error.errno != errno.ENOENT:
                    return record
            else:
                row["entry"] = metadata(entry, lower, upper)
                # The guard stops immediately if the search root exists.
                record["search_root_present"] = level == 0
                record["selected_level"] = level
                record["selected_ancestor"] = str(path.relative_to(process / "root"))
                try:
                    row["target"] = metadata(path.stat(), lower, upper)
                except OSError as error:
                    row["follow_stat_errno"] = error.errno
                    return record
                record["complete"] = True
                return record
            parent = path.parent
            if parent == path:
                record["unavailable"] = "no_ancestor"
                return record
            path = parent
        record["unavailable"] = "ancestor_bound"
    except (OSError, ValueError, IndexError, StopIteration) as error:
        record["unavailable"] = type(error).__name__
        record["unavailable_step"] = step
        if isinstance(error, OSError):
            record["errno"] = error.errno
    finally:
        try:
            record["start_ticks_after"] = birth(process)
            record["same_process"] = record.get("start_ticks") == record["start_ticks_after"]
            current = (process / "exe").stat()
            record["same_executable"] = record.get("executable") == {
                "device": current.st_dev, "inode": current.st_ino}
            record["same_uid"] = process.stat().st_uid == uid
        except (OSError, ValueError, IndexError) as error:
            record["birth_after_unavailable"] = type(error).__name__
            record["same_process"] = False
        if not all(record.get(key) is True for key in ("same_process", "same_executable", "same_uid")):
            record["complete"] = False
        record["clock_after"] = clock_sample()
    return record


def restart_readiness(record, observer_start_ticks):
    """Order a restart past the guard's startup bound using the observer's integer birth tick minus
    1 full tick (for float quantization) instead of a wall-time sleep. Fixture prep only, never
    Camera auth; later directory mutations still fail the guard.
    """
    if (record.get("complete") is not True
            or any(record.get(key) is not True
                   for key in ("same_process", "same_executable", "same_uid"))
            or record.get("search_root_present") is not False):
        raise ValueError("incomplete_or_custom_service_history")
    startup = record["startup_bound"]
    ticks = startup["ticks_per_second"]
    boot = startup["btime_seconds"]
    if (type(ticks) is not int or ticks <= 0 or type(boot) is not int or boot < 0
            or type(observer_start_ticks) is not int or observer_start_ticks <= 1):
        raise ValueError("restart_clock_inputs")
    row = record["levels"][record["selected_level"]]
    changed = max(row["entry"]["last_changed_ns"], row["target"]["last_changed_ns"])
    lower = boot * NANOSECONDS + (observer_start_ticks - 1) * NANOSECONDS // ticks
    return {"ready": changed < lower, "last_changed_ns": changed,
            "future_start_lower_ns": lower}


if __name__ == "__main__":
    restart = sys.argv[1] == "--before-restart"
    arguments = sys.argv[2:] if restart else sys.argv[1:]
    result = observe(int(arguments[0]), int(arguments[1]))
    if restart:
        result = restart_readiness(result, birth(Path("/proc/self")))
    encoded = json.dumps(result, separators=(",", ":"))
    if len(encoded.encode()) > MAXIMUM_RECORD_BYTES:
        encoded = json.dumps({"schema": 1, "complete": False, "unavailable": "record_bound"})
    print(encoded)
