from __future__ import annotations

from contextlib import ExitStack, contextmanager, redirect_stderr
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

TOOLS_DIR = Path(__file__).resolve().parent
_SCRIPTS_DIR = str(TOOLS_DIR.parents[1] / "scripts")
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

import atomic_file  # noqa: E402
import footprint  # noqa: E402
import footprint_collect  # noqa: E402
import fresh_install  # noqa: E402
import guest_profiles  # noqa: E402
import host_tools  # noqa: E402
import runtime_probe  # noqa: E402

BOOT_ID = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
BACKEND_BY_PROFILE = {"mint": "dpkg", "ubuntu": "dpkg", "arch": "pacman", "fedora": "rpm"}


def stock_read(path):
    if str(path) == "/proc/sys/kernel/random/boot_id":
        return BOOT_ID + "\n"
    return "1 5 cron.daily true\n" if str(path) == "/etc/anacrontab" else "1\n"


def snapshot(label: str, *, profile: str | None = None, backend: str | None = None) -> dict:
    resolved = backend if backend is not None else BACKEND_BY_PROFILE.get(profile or "mint", "dpkg")
    filters = footprint.noise_filters(resolved)
    data = {
        "schema": footprint.SCHEMA_VERSION, "label": label, "complete": True, "errors": [],
        "coverage": footprint.coverage(resolved, profile or "mint"),
        "autoremove_candidates": {}, "anacron_jobs": [], "boot_id": BOOT_ID,
        "filters": footprint.filter_report([0] * len(filters), resolved),
        **{section: {} for section in footprint.sections(resolved)},
    }
    if profile is not None:
        data["guest_profile"] = profile
    return data


def file_record(**changes) -> dict:
    return {"type": "file", "mode": "0644", "uid": 0, "gid": 0, "size": 3,
            "sha256": "original", "hash_hint": [1, 2, 3, 4, 5], **changes}


def dir_record(**changes) -> dict:
    return file_record(**{"type": "directory", "mode": "0755", "sha256": None, **changes})


def symlink_record(target: str, **changes) -> dict:
    return file_record(**{"type": "symlink", "target": target, **changes})


def content_record(data: bytes | str, **changes) -> dict:
    raw = data.encode() if isinstance(data, str) else data
    record = file_record(size=len(raw), sha256=hashlib.sha256(raw).hexdigest())
    if isinstance(data, str):
        record["content_evidence"] = data
    record.update(changes)
    return record


def empty_calendar(created: str, **changes) -> dict:
    """The empty calendar or task list Evolution writes for a new account, as a stock Ubuntu guest holds it."""
    return content_record(
        "BEGIN:VCALENDAR\r\nCALSCALE:GREGORIAN\r\nPRODID:-//Ximian//NONSGML Evolution Calendar//EN\r\nVERSION:2.0\r\n"
        f"X-EVOLUTION-DATA-REVISION:{created}(1)\r\nEND:VCALENDAR\r\n", **{"uid": 1000, "gid": 1000, **changes})


def seeddesk_profiles():
    """Guests whose run mode installs SeedDesk; the others refuse it before admission."""
    return [profile for profile in guest_profiles.PROFILES.values() if profile.seeddesk_unsupported is None]


def control_evidence_snapshots(filename: str, *, profile: str, backend: str = "dpkg", control: int | None = None) -> list[dict]:
    recorded = json.loads((TOOLS_DIR / filename).read_text())
    snapshots = _expand_control_evidence(recorded, control)
    filters = footprint.noise_filters(backend)
    for data in snapshots:
        data.update(schema=footprint.SCHEMA_VERSION, coverage=footprint.coverage(backend, profile),
                    filters=footprint.filter_report([0] * len(filters), backend),
                    autoremove_candidates={}, anacron_jobs=[], errors=[])
        for section in footprint.sections(backend):
            data.setdefault(section, {})
    return snapshots


def write_tree(root: Path, entries: dict[str, bytes | str | tuple[bytes | str, int]]) -> Path:
    for relative, value in entries.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        content, mode = value if isinstance(value, tuple) else (value, None)
        (atomic_file.write_bytes if isinstance(content, bytes) else atomic_file.write_text)(path, content)
        if mode is not None:
            path.chmod(mode)
    return root


def write_stubs(directory: Path, scripts: dict[str, str]) -> Path:
    return write_tree(directory, {name: (content, 0o755) for name, content in scripts.items()})


def write_json(path: Path, data, *, indent: int | None = None) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, json.dumps(data, indent=indent) + ("\n" if indent is not None else ""))
    return path


def make_guest(artifacts: Path, *, mock: bool = True, **attrs):
    machine = SimpleNamespace(artifacts=artifacts)
    return Mock(machine=machine, **attrs) if mock else SimpleNamespace(machine=machine, **attrs)


def make_proc_entry(proc: Path, pid: int, *, comm: str = "proc", state: str = "R", ppid: int = 1,
                    utime: int = 0, stime: int = 0, start_ticks: int = 100, read_bytes: int | None = None,
                    write_bytes: int | None = None, wchan: str | None = None, cmdline: bytes | None = None,
                    status: str | None = None, environ: bytes | None = None, exe_target: Path | str | None = None,
                    fd_links: dict[str, Path | str] | None = None) -> Path:
    entry = proc / str(pid)
    entry.mkdir(parents=True, exist_ok=True)
    fields = [state, str(ppid), *(["0"] * 9), str(utime), str(stime), *(["0"] * 6), str(start_ticks), "0", "0"]
    atomic_file.write_text(entry / "stat", f"{pid} ({comm}) " + " ".join(fields) + "\n")
    if read_bytes is not None or write_bytes is not None:
        atomic_file.write_text(entry / "io", f"read_bytes: {read_bytes or 0}\nwrite_bytes: {write_bytes or 0}\n")
    for name, value in (("wchan", wchan), ("status", status)):
        if value is not None:
            atomic_file.write_text(entry / name, value)
    if cmdline is not None:
        atomic_file.write_bytes(entry / "cmdline", cmdline)  # command line: exempt synthetic test fixture file written in temporary directory
    if environ is not None:
        atomic_file.write_bytes(entry / "environ", environ)
    if exe_target is not None:
        (entry / "exe").symlink_to(exe_target)
    if fd_links:
        (entry / "fd").mkdir(exist_ok=True)
        for fd_name, target in fd_links.items():
            (entry / "fd" / fd_name).symlink_to(target)
    return entry


def make_git_repo(path: Path, commits: list[dict[str, str]], *, branch: str = "main") -> list[str]:
    path.mkdir(parents=True, exist_ok=True)
    env = {**os.environ, "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@invalid",
           "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@invalid"}
    subprocess.run(["git", "-C", str(path), "init", "-q", "-b", branch], check=True, env=env)
    revisions = []
    for index, files in enumerate(commits, start=1):
        write_tree(path, files)
        subprocess.run(["git", "-C", str(path), "add", "-A"], check=True, env=env)
        subprocess.run(["git", "-C", str(path), "commit", "-q", "-m", f"commit {index}"], check=True, env=env)
        revisions.append(subprocess.check_output(["git", "-C", str(path), "rev-parse", "HEAD"], text=True, env=env).strip())
    return revisions


def make_kept_run(artifacts: Path, working: Path, profile, *, mode: str = "develop",
                  verdict: str = "passed", extra: dict | None = None) -> dict:
    files = {"guest.qcow2": "fixture", ".run.lock": "fixture"}
    if profile.uefi:
        files["guest.qcow2.vars.fd"] = "fixture"
    write_tree(working, files)
    record = {"schema_version": 1, "mode": mode, "profile": profile.name, "image": profile.base_name,
              "installer_audio": profile.installer_audio, "keep": True, "verdict": verdict,
              "working_directory": str(working), **(extra or {})}
    write_json(artifacts / "summary.json", record)
    return record


def make_sds_cache_parts(root: Path, *, cache_name: str = "shared") -> tuple[Path, Path, Path, Path, dict[str, str]]:
    cache, parts_root = root / cache_name, root / "cache-parts"
    disk_a, disk_b = parts_root / "aaaa1111aaaa1111", parts_root / "bbbb2222bbbb2222"
    (disk_b / "working").mkdir(parents=True, exist_ok=True)
    env = {"SDSCHEDULER_CACHE_DIR": str(cache), "SDSCHEDULER_CACHE_PARTS_DIR": str(parts_root),
           "SDSCHEDULER_CACHE_DISK_DIR": str(disk_b)}
    return cache, parts_root, disk_a, disk_b, env


@contextmanager
def admitted_sds(state: str = "passed", *, run_id: int = 1, env: dict[str, str] | None = None,
                 clear_env: bool = True, admitted_side_effect=None, follow_side_effect=None, **outcome_kwargs):
    outcome = fresh_install.execution.sds.WaitOutcome(run_id, state, **outcome_kwargs)
    run_kw = {"side_effect": admitted_side_effect} if admitted_side_effect is not None else {"return_value": {"id": run_id}}
    follow_kw = {"side_effect": follow_side_effect} if follow_side_effect is not None else {"return_value": outcome}
    with ExitStack() as stack:
        if clear_env or env is not None:
            stack.enter_context(patch.dict(os.environ, env or {}, clear=clear_env))
        admitted = stack.enter_context(patch.object(fresh_install.execution.sds, "run_adhoc", **run_kw))
        followed = stack.enter_context(patch.object(fresh_install.execution.sds, "follow_wait", **follow_kw))
        yield admitted, followed


@contextmanager
def collector_snapshot_env(collector: footprint_collect.Collector, *, command=None, read_text=stock_read,
                           uid: int = 1234, extra=()):
    command_kw = {"side_effect": command} if callable(command) else {"return_value": "" if command is None else command}
    with ExitStack() as stack:
        walked = stack.enter_context(patch.object(collector, "walk"))
        stack.enter_context(patch.object(Path, "iterdir", return_value=iter(())))
        commands = stack.enter_context(patch.object(collector, "command", **command_kw))
        stack.enter_context(patch.object(collector, "sysctls", return_value={}))
        stack.enter_context(patch.object(Path, "read_text", read_text))
        stack.enter_context(patch.object(footprint_collect.pwd, "getpwnam", return_value=SimpleNamespace(pw_uid=uid)))
        for cm in extra:
            stack.enter_context(cm)
        yield walked, commands


@contextmanager
def base_install_env(root: Path, *, key_bytes: bytes = b"ssh-ed25519 fixture\n",
                     base_name: str = fresh_install.BASE_NAME, extract=None, machine_factory=None,
                     serve_port: int = 12345, extra=()):
    key, building = root / "key", root / (base_name + ".building")
    atomic_file.write_bytes(key.with_suffix(".pub"), key_bytes)
    extract = extract or (lambda iso, boot, members: atomic_file.write_text(
        boot / "grub.cfg", "linux /casper/vmlinuz boot=casper quiet splash --\n"))
    with ExitStack() as stack:
        for attr, kw in (("require_host", {}), ("ensure_iso", {"return_value": root / "iso"}),
                         ("ensure_key", {"return_value": key}), ("artifacts_for", {"return_value": root}),
                         ("extract", {"side_effect": extract})):
            stack.enter_context(patch.object(fresh_install, attr, **kw))
        if machine_factory is not None:
            stack.enter_context(patch.object(fresh_install, "Machine", side_effect=machine_factory))
        stack.enter_context(patch.object(fresh_install.subprocess, "run", side_effect=lambda *a, **kw: building.touch()))
        serve = stack.enter_context(patch.object(fresh_install, "serving"))
        serve.return_value.__enter__.return_value = serve_port
        printed = stack.enter_context(patch.object(fresh_install, "log"))
        for cm in extra:
            stack.enter_context(cm)
        yield SimpleNamespace(key=key, building=building, serve=serve, log=printed)


@contextmanager
def admitted_main_env(*, env: dict[str, str] | None = None, run_side_effect=None, run_return=0, base_return=0,
                      disk_preflight_side_effect=None, patch_run: bool = True, patch_base: bool = False, extra=()):
    preflight_kw = {"return_value": [], **({"side_effect": disk_preflight_side_effect} if disk_preflight_side_effect is not None else {})}
    with ExitStack() as stack:
        stack.enter_context(patch.dict(os.environ, env or {}, clear=True))
        stack.enter_context(patch.object(fresh_install.execution, "require_admission"))
        stack.enter_context(patch.object(fresh_install.execution, "disk_preflight", **preflight_kw))
        run_kw = {"side_effect": run_side_effect} if run_side_effect is not None else {"return_value": run_return}
        run_mock = stack.enter_context(patch.object(fresh_install, "run", **run_kw)) if patch_run else None
        base_mock = stack.enter_context(patch.object(fresh_install, "base", return_value=base_return)) if patch_base else None
        for cm in extra:
            stack.enter_context(cm)
        yield SimpleNamespace(run=run_mock, base=base_mock)


@contextmanager
def runtime_locations_env(resolve, *, uid: int | None = 1000, is_file=None, lstat=None, env=None, extra=()):
    layout = Mock()
    if callable(resolve):
        layout.resolve.side_effect = resolve
    elif isinstance(resolve, dict):
        layout.resolve.side_effect = resolve.__getitem__
    else:
        layout.resolve.return_value = str(resolve)
    product = SimpleNamespace(RuntimeLocations=Mock())
    product.RuntimeLocations.for_uid.return_value = layout
    with ExitStack() as stack:
        if uid is not None:
            stack.enter_context(patch.object(runtime_probe.pwd, "getpwnam", return_value=SimpleNamespace(pw_uid=uid)))
        stack.enter_context(patch.object(runtime_probe.importlib.util, "spec_from_file_location", return_value=SimpleNamespace(loader=Mock())))
        stack.enter_context(patch.object(runtime_probe.importlib.util, "module_from_spec", return_value=product))
        for attr, val, auto in (("is_file", is_file, True), ("lstat", lstat, False)):
            if val is not None:
                kw = {"side_effect": val, **({"autospec": True} if auto else {})} if callable(val) else {"return_value": val}
                stack.enter_context(patch.object(Path, attr, **kw))
        if env is not None:
            stack.enter_context(patch.dict(os.environ, env))
        for cm in extra:
            stack.enter_context(cm)
        yield product, layout


@contextmanager
def host_trusted_file_env(tool: Path, stat_fn, *, read_text=None, access: bool = True):
    with ExitStack() as stack:
        stack.enter_context(patch.object(Path, "resolve", return_value=tool))
        stack.enter_context(patch.object(Path, "stat", stat_fn))
        if read_text is not None:
            stack.enter_context(patch.object(Path, "read_text", read_text))
        stack.enter_context(patch.object(host_tools.os, "access", return_value=access))
        yield


@contextmanager
def capture_parsed_args():
    parsed = []
    original = fresh_install.argparse.ArgumentParser.parse_args

    def capture(parser, arguments=None, *args, **kwargs):
        value = original(parser, arguments, *args, **kwargs)
        parsed.append(value)
        return value

    with patch.object(fresh_install.argparse.ArgumentParser, "parse_args", capture):
        yield parsed


class FreshInstallTestCase(unittest.TestCase):

    def temp_dir(self) -> Path:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        return Path(temporary.name)

    def patch_object(self, target, attribute: str, *args, **kwargs):
        return self.enterContext(patch.object(target, attribute, *args, **kwargs))

    def patch_dict(self, in_dict, values=(), clear: bool = False, **kwargs):
        return self.enterContext(patch.dict(in_dict, values, clear=clear, **kwargs))

    def patch(self, target: str, *args, **kwargs):
        return self.enterContext(patch(target, *args, **kwargs))

    def assertMainRefused(self, argv: list[str], pattern: str, *, env: dict[str, str] | None = None) -> str:
        stderr = io.StringIO()
        with ExitStack() as stack:
            if env is not None:
                stack.enter_context(patch.dict(os.environ, env, clear=True))
            stack.enter_context(redirect_stderr(stderr))
            with self.assertRaises(SystemExit) as exited:
                fresh_install.main(argv)
        self.assertEqual(exited.exception.code, 2)
        self.assertRegex(stderr.getvalue(), pattern)
        return stderr.getvalue()

    def assertMainRefusedAdhoc(self, argv: list[str], *, env: dict[str, str] | None = None,
                               pattern: str | None = None) -> None:
        with ExitStack() as stack:
            if env is not None:
                stack.enter_context(patch.dict(os.environ, env, clear=True))
            admitted = stack.enter_context(patch.object(fresh_install.execution.sds, "run_adhoc"))
            stderr = io.StringIO()
            stack.enter_context(redirect_stderr(stderr))
            with self.assertRaises(SystemExit) as refused:
                fresh_install.main(argv)
            self.assertEqual(refused.exception.code, 2)
            if pattern is not None:
                self.assertRegex(stderr.getvalue(), pattern)
            admitted.assert_not_called()


class FootprintTestCase(FreshInstallTestCase):

    default_profile: str | None = None
    default_backend: str | None = None

    def snapshot(self, label: str, *, profile: str | None = None, backend: str | None = None) -> dict:
        return snapshot(label, profile=self.default_profile if profile is None else profile,
                        backend=self.default_backend if backend is None else backend)

    def pair(self, label: str = "after-uninstall", *, before_label: str = "before-dependencies",
             profile: str | None = None, backend: str | None = None, stock_account: bool = True) -> tuple[dict, dict]:
        before = self.snapshot(before_label, profile=profile, backend=backend)
        after = self.snapshot(label, profile=profile, backend=backend)
        if stock_account:
            for data in (before, after):
                data["users"]["seedtest"] = {"uid": 1000, "gid": 1000}
                data["groups"]["lp"] = {"gid": 7, "members": []}
        return before, after

    def set_both(self, before: dict, after: dict, section: str, key: str, value: dict) -> None:
        before[section][key] = copy.deepcopy(value)
        after[section][key] = copy.deepcopy(value)

    def result(self, before: dict, after: dict) -> dict:
        return footprint.classify_uninstall(footprint.compare(before, after))

    def install_result(self, before: dict, after: dict, harness_packages=frozenset()) -> dict:
        return footprint.classify_install(before, after, harness_packages)

    def unexpected_keys(self, before: dict, after: dict) -> set[str]:
        return {entry["key"] for entry in self.result(before, after)["unexpected"]}

    def assertPasses(self, before: dict, after: dict) -> dict:
        classified = self.result(before, after)
        self.assertEqual(classified["verdict"], "passed", classified["unexpected"])
        return classified

    def assertFails(self, before: dict, after: dict) -> dict:
        classified = self.result(before, after)
        self.assertEqual(classified["verdict"], "failed")
        return classified

    def _assert_keys_match(self, unexpected: list[dict], expected) -> None:
        if isinstance(expected, (list, tuple)):
            self.assertEqual([entry["key"] for entry in unexpected], list(expected))
        else:
            self.assertEqual({entry["key"] for entry in unexpected}, set(expected))

    def assertUnexpectedKeys(self, before: dict, after: dict, expected) -> dict:
        classified = self.result(before, after)
        self._assert_keys_match(classified["unexpected"], expected)
        return classified

    def assertUnexpectedCount(self, before: dict, after: dict, count: int) -> dict:
        classified = self.result(before, after)
        self.assertEqual(len(classified["unexpected"]), count, classified["unexpected"])
        return classified

    def assertInstallClean(self, before: dict, after: dict, harness_packages=frozenset()) -> dict:
        classified = self.install_result(before, after, harness_packages)
        self.assertEqual(classified["unexpected"], [])
        return classified

    def assertInstallUnexpectedKeys(self, before: dict, after: dict, expected, harness_packages=frozenset()) -> dict:
        classified = self.install_result(before, after, harness_packages)
        self._assert_keys_match(classified["unexpected"], expected)
        return classified


def _expand_control_evidence(recorded: dict, control: int | None) -> list[dict]:
    entry = recorded["controls"][control] if control is not None else recorded
    current = copy.deepcopy(entry["base"])
    snapshots = [current]
    for stage in entry["stages"]:
        current = copy.deepcopy(current)
        for field in ("label", "boot_id", "captured_at"):
            if field in stage:
                current[field] = stage[field]
        for section, items in stage.get("set", {}).items():
            if isinstance(items, dict) and isinstance(current.get(section), dict):
                current[section].update(copy.deepcopy(items))
            else:
                current[section] = copy.deepcopy(items)
        for section, keys in stage.get("del", {}).items():
            for key in keys:
                current.get(section, {}).pop(key, None)
        snapshots.append(current)
    return snapshots
