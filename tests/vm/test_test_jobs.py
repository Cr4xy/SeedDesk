"""
Test Jobs model tests over temp Git repos/proof stores via OfflineSDScheduler (build-sdscheduler).
Isolated from the real store and host state via SDSCHEDULER_RUSTUP_FOR_TESTS, dpkg-query first on
PATH, and a harness probe.
"""

from __future__ import annotations

import contextlib
import copy
from dataclasses import dataclass, replace
import io
import json
import os
from pathlib import Path
import pwd
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
if os.fspath(ROOT / "tests" / "vm") not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
import gate_plan  # noqa: E402
import sdscheduler_client as sds  # noqa: E402
import test_job_model  # noqa: E402
import atomic_file  # noqa: E402
from pool_host_stand_in import (  # noqa: E402
    FIXTURE_HOST_MATCHES, OfflineSDScheduler, StandInSDScheduler, fixture_host_requirements, fixture_run)
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    capture_streams,
    clean_environ,
    commit_all,
    git as _git,
    patch_attrs,
    read_json,
    replace_job,
    temp_dir,
    write_file,
    write_files,
    write_host_repositories,
    write_script,
)


JOBS = [
    {"id": "fmt-core", "kind": "format", "command": "true", "description": "Formats core."},
    {"id": "osv-core", "kind": "check", "command": "true", "skip_hashing": True,
     "description": "Checks core's lockfile against public advisories."},
    {"id": "build-core", "kind": "build", "command": "true", "skip_hashing": True,
     "description": "Compiles core's test executables."},
    {"id": "tests-core", "kind": "tests", "command": "true", "depends_on": ["build-core"],
     "description": "Runs core's tests."},
    {"id": "tests-extra", "kind": "tests", "command": "true", "depends_on": ["build-core"],
     "description": "Runs extra tests."},
    {"id": "vm-core", "kind": "vm", "command": "true", "depends_on": ["build-core"],
     "description": "Boots core in a guest."},
]


#: The rules of a fixture host profile that SDScheduler selects on any host SeedDesk supports.
HOST_MATCHES = FIXTURE_HOST_MATCHES
requirements = fixture_host_requirements


# Every fixture tree declares its host requirements: SDScheduler keys no job of a tree without them.
CONFIG_MAPPING = {"host-requirements.json": {"jobs": []}}


def definitions(jobs=None, *, groups=None, hub_files=None) -> dict:
    return {
        "groups": {"everything": [job["id"] for job in (jobs or JOBS)]} if groups is None else groups,
        "hub_files": ["Cargo.lock"] if hub_files is None else hub_files,
        "jobs": JOBS if jobs is None else jobs,
    }


MAPPINGS = {
    "tjm.json": {
        "Cargo.lock": {"jobs": ["osv-core", "@everything"]},
        "README.md": {"jobs": []},
    },
    "config/tjm.json": CONFIG_MAPPING,
    "core/tjm.json": {
        "lib.rs": {"jobs": ["fmt-core", "tests-core", "vm-core"]},
        "extra.rs": {"jobs": ["tests-extra"], "flake": True},
    },
}

FILES = {
    "config/host-requirements.json": requirements(),
    "Cargo.lock": "lock v1\n",
    "README.md": "readme\n",
    "core/lib.rs": "fn core() {}\n",
    "core/extra.rs": "fn extra() {}\n",
}


class Repository(FixtureRepo):

    def __init__(self, directory: Path):
        super().__init__(directory, user_name="Test Jobs")

    def populate(self, *, jobs=None, mappings=None, files=None, **kwargs) -> str:
        self.write(test_job_model.DEFINITIONS_FILE, definitions(jobs, **kwargs))
        self.write_files(MAPPINGS if mappings is None else mappings)
        self.write_files(FILES if files is None else files)
        return self.commit("initial")


RUSTUP = """#!/bin/sh
call="$*|${RUSTUP_HOME-}|${RUSTUP_AUTO_INSTALL-}|$PWD"
printf '%s\\n' "$call" >> @LOG@  # atomic-write: exempt an append-only record the test reads afterwards
if [ "$1" = run ] && [ -f @ANSWERS@/"$2" ]; then exec cat @ANSWERS@/"$2"; fi
if [ "$1" = toolchain ]; then exec ls @ANSWERS@; fi
exit 1
"""
# The package database as dpkg-query states it: the packages the test installed, each `ii`; or, with no
# database at all, a failure dpkg-query reports as its own.
DPKG_QUERY = """#!/bin/sh
printf '%s\\n' "$*" >> @LOG@  # atomic-write: exempt an append-only record the test reads afterwards
[ -f @PACKAGES@ ] || exit 2
exec cat @PACKAGES@
"""
# The checkout's harness probe (`scripts/sdscheduler_env_probe.py`), stating the provisioned guest image the test
# names; SDScheduler runs it from the checkout it plans whenever a VM job is defined.
IMAGE_PROBE = """import json
import sys

json.load(sys.stdin)
with open(@IMAGE@, encoding="utf-8") as stream:
    image = stream.read().strip()
print(json.dumps({"vm_image": image, "job_contexts": {}, "host_conditions": {}}))
"""


RUSTUP_FOR_TESTS = "SDSCHEDULER_RUSTUP_FOR_TESTS"


class HostTools:
    """
    Test-controlled host view for SDScheduler offline commands: SDSCHEDULER_RUSTUP_FOR_TESTS
    (neither tree nor PATH selects rustup),
    dpkg-query first on PATH, and the checkout's image probe, mutable per plan.
    """

    def __init__(self, directory: Path):
        self.bin = directory / "bin"
        self.answers = directory / "rustc"
        self.rustup_log = directory / "rustup.log"
        self.dpkg_log = directory / "dpkg-query.log"
        self.package_list = directory / "packages.tsv"
        self.vm_cache = directory / "vm-cache"
        self.image_file = self.vm_cache / "vm-image"
        self.bin.mkdir(parents=True)
        self.answers.mkdir()
        self.vm_cache.mkdir()
        self.rustup = self.bin / "rustup"
        self.executable(self.rustup, RUSTUP.replace("@LOG@", shlex.quote(os.fspath(self.rustup_log)))
                        .replace("@ANSWERS@", shlex.quote(os.fspath(self.answers))))
        self.executable(self.bin / "dpkg-query", DPKG_QUERY.replace("@LOG@", shlex.quote(os.fspath(self.dpkg_log)))
                        .replace("@PACKAGES@", shlex.quote(os.fspath(self.package_list))))

    @staticmethod
    def executable(path: Path, text: str) -> None:
        write_script(path, text)

    def compiler(self, release: str, identity: str | None) -> None:
        """What `rustc -vV` of `release` answers; None: this host does not have it."""

        path = self.answers / release
        if identity is None:
            path.unlink(missing_ok=True)
        else:
            atomic_file.write_text(path, identity + "\n", encoding="utf-8")

    def rustup_calls(self) -> list[list[str]]:

        if not self.rustup_log.exists():
            return []
        return [line.split("|") for line in self.rustup_log.read_text(encoding="utf-8").splitlines()]

    def install(self, packages: dict[str, str | None] | None) -> None:
        """The packages installed, by version (None: not installed); None: no package database to read."""

        if packages is None:
            self.package_list.unlink(missing_ok=True)
            return
        atomic_file.write_text(self.package_list, "".join(
            f"{name}\t{version}\tii \n" for name, version in sorted(packages.items()) if version is not None))

    def package_queries(self) -> list[str]:
        return self.dpkg_log.read_text(encoding="utf-8").splitlines() if self.dpkg_log.exists() else []

    def environment(self) -> dict[str, str]:

        return {**os.environ, "PATH": f"{self.bin}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}",
                RUSTUP_FOR_TESTS: os.fspath(self.rustup)}

    def image(self, identity: str) -> None:
        atomic_file.write_text(self.image_file, identity + "\n", encoding="utf-8")

    def image_probe(self) -> str:

        return IMAGE_PROBE.replace("@IMAGE@", repr(os.fspath(self.image_file)))


# What a fixture commits so that its VM jobs are keyed on the image the stand-in probe states.
PROBE_FILE = "scripts/sdscheduler_env_probe.py"
PROBE_MAPPINGS = {"scripts/tjm.json": {"sdscheduler_env_probe.py": {"jobs": []}}}


@dataclass(frozen=True)
class Keyed:

    keys: dict[str, str | None]
    environments: dict[str, dict]


class RepositoryTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.repository = Repository(temp_dir(self))
        self.store = temp_dir(self) / "proofs"
        self.host: dict[str, str] | None = None
        self.vm_cache: Path | None = None
        self.rustup: Path | None = None

    def tools(self) -> HostTools:
        tools = HostTools(temp_dir(self))
        self.vm_cache = tools.vm_cache
        self.rustup = tools.rustup
        return tools

    def problems(self, tree=None) -> list[str]:
        tree = tree or test_job_model.WorkingTree(self.repository.root)
        return test_job_model.validate(test_job_model.read_snapshot(tree))

    def scheduler(self, *arguments: str, document: object | None = None) -> dict:

        prefix = ("--vm-cache", os.fspath(self.vm_cache)) if self.vm_cache is not None else ()
        environment = self.host
        if self.rustup is not None:
            environment = {**(os.environ if environment is None else environment), RUSTUP_FOR_TESTS: os.fspath(self.rustup)}
        return OfflineSDScheduler(self.store).run(*prefix, *arguments, document=document, environment=environment)

    def keyed(self, commit: str) -> Keyed:

        directory = tempfile.TemporaryDirectory()
        checkout = Path(directory.name) / "checkout"
        self.repository.git("worktree", "add", "-q", "--detach", os.fspath(checkout), commit)
        try:
            reply = self.scheduler("plan", os.fspath(checkout), "--all", "--environments")
        finally:
            self.repository.git("worktree", "remove", "--force", os.fspath(checkout))
            directory.cleanup()
        return Keyed({entry["id"]: entry["key"] for entry in reply["pending"]},
                     {entry["id"]: entry.get("environment") for entry in reply["pending"]})

    def plan(self, head: str, base: str | None, *, failed=()) -> gate_plan.PendingPlan:
        """SDScheduler's pending jobs of the checkout's HEAD against `base` (None: a canonical checkout)."""

        self.assertEqual(self.repository.git("rev-parse", "HEAD"), head, "SDScheduler plans what the checkout holds")
        arguments = ["plan", os.fspath(self.repository.root), *(["--base", base] if base else [])]
        if failed:
            arguments += ["--failed", ",".join(failed)]
        snapshot = test_job_model.read_snapshot(test_job_model.CommitTree(self.repository.root, head))
        return gate_plan.pending_plan(self.scheduler(*arguments), snapshot)

    def prove(self, commit: str, *jobs: str, keyed: Keyed | None = None) -> None:
        """Record, as SDScheduler records a pass, a proof of each job's key at `commit` (or `keyed`): a line of its
        `proofs.txt`, whichever gate's pass it was."""

        keyed = keyed or self.keyed(commit)
        for job in jobs:
            self.scheduler("proofs", "record-job", document={"key": keyed.keys[job]})

    @staticmethod
    def copy_mappings(base=MAPPINGS) -> dict:
        return copy.deepcopy(base)

    @staticmethod
    def copy_jobs(base=JOBS) -> list[dict]:
        return [dict(job) for job in base]

    def pending_ids(self, head: str, base: str | None, *, failed=()) -> list[str]:
        return self.ids(self.plan(head, base, failed=failed))

    @staticmethod
    def ids(plan) -> list[str]:
        return [item.job.id for item in plan.pending]

    @staticmethod
    def reasons(plan, job: str) -> list[str]:
        return [reason.describe() for item in plan.pending if item.job.id == job for reason in item.reasons]

    @staticmethod
    def changed(before: Keyed, after: Keyed) -> set[str]:

        return {job for job in before.keys if before.keys[job] != after.keys.get(job)}


class ValidationTests(RepositoryTestCase):
    def test_job_memory_limit_is_validated_keyed_and_preserved_by_the_runner(self):
        from test_job_runner import job_document, job_from_document
        jobs = replace_job(JOBS, "build-core", memory_mib=512)
        self.repository.populate(jobs=jobs)
        self.assertEqual(self.problems(), [])
        snapshot = test_job_model.read_snapshot(test_job_model.WorkingTree(self.repository.root))
        job = snapshot.definitions.by_id["build-core"]
        self.assertEqual(job.memory_mib, 512)
        self.assertEqual(job_from_document(job_document(job)), replace(job, index=0))
        self.assertNotEqual(job.identity(), replace(job, memory_mib=None).identity())
        self.assertNotIn("memory_mib", job_document(replace(job, memory_mib=None)))
        self.assertEqual(test_job_model.job_memory_ceiling(job.memory_mib), 512 * 1024 ** 2)
        for invalid in (0, -1, True, 1.5, "512", 16385, None):
            with self.subTest(invalid=invalid):
                self.repository.write(
                    "TestJobDefinitions.json",
                    {"jobs": replace_job(JOBS, "build-core", memory_mib=invalid), "groups": {}, "hub_files": []},
                )
                self.assertTrue(any("memory_mib" in value for value in self.problems()))

    HISTORY_HEADER = "timestamp_ms,cpu_avg_cores,ram_peak_bytes,ram_avg_bytes,disk_peak_bytes,duration_seconds,exit_status,dirty\n"

    def write_history_csv(self, directory: Path, name: str, *rows: str) -> None:
        write_file(directory / name, self.HISTORY_HEADER + "".join(row + "\n" for row in rows))

    def test_fallback_resource_estimates_are_validated_excluded_from_keys_and_refreshed_from_history(self):
        import update_job_resource_estimates as updater

        mib = 1024 * 1024
        base_head = self.repository.populate(jobs=copy.deepcopy(JOBS))
        base_doc = self.repository.read_json("TestJobDefinitions.json")
        base_keys = self.keyed(base_head).keys

        jobs_with_est = replace_job(
            replace_job(JOBS, "build-core", estimated_ram_mib=640, estimated_disk_mib=32),
            "tests-core", estimated_ram_mib=256, estimated_disk_mib=0,
        )
        self.repository.write("TestJobDefinitions.json", {**base_doc, "jobs": jobs_with_est})
        self.assertEqual(self.problems(), [])
        est_keys = self.keyed(self.repository.commit("add fallback estimates")).keys
        # Updating fallback RAM/disk estimates must never change any job key or invalidate proofs.
        self.assertEqual(est_keys, base_keys)

        for field, bad_values in (
            ("estimated_ram_mib", (0, -1, True, 1.5, "256", 1_048_577, None)),
            ("estimated_disk_mib", (-1, True, 1.5, "10", 1_048_577, None)),
        ):
            for invalid in bad_values:
                with self.subTest(field=field, invalid=invalid):
                    bad_jobs = replace_job(JOBS, "build-core", **{field: invalid})
                    self.repository.write("TestJobDefinitions.json", {**base_doc, "jobs": bad_jobs})
                    self.assertTrue(any(field in value for value in self.problems()))

        root_doc = {
            **base_doc,
            "jobs": copy.deepcopy(JOBS),
            "app_job_template": [{
                "id": "tests-app-{app}{suffix}", "kind": "tests", "each": "tests",
                "command": "true", "description": "App tests.", "groups": [],
            }],
        }
        self.repository.write("TestJobDefinitions.json", root_doc)
        history_dir = temp_dir(self) / "sds-history"
        local_dir, remote_dir = history_dir / "local", history_dir / "server`builder@10.0.0.2`"
        # Clean run (300 MiB RAM, 10 MiB disk) must completely override huge dirty run (9000 MiB).
        self.write_history_csv(
            local_dir, "build-core.csv",
            f"1,2.0,{300 * mib},{200 * mib},{10 * mib},5.0,0,",
            f"2,2.0,{9000 * mib},{4000 * mib},{500 * mib},5.0,0,dirty",
        )
        # Cross-runner peak (450 MiB RAM, 0 B disk) wins over local clean run.
        self.write_history_csv(remote_dir, "build-core.csv", f"3,2.0,{450 * mib},{200 * mib},0,4.0,0,")
        # Dirty-only job falls back to dirty measurement.
        self.write_history_csv(local_dir, "tests-core.csv", f"4,1.5,{128 * mib + 1},{64 * mib},{3 * mib},2.0,0,dirty")
        # App template matches multiple app jobs and takes the max across them.
        self.write_history_csv(local_dir, "tests-app-calc.csv", f"5,1.0,{200 * mib},{100 * mib},{2 * mib},1.0,0,")
        self.write_history_csv(remote_dir, "tests-app-editor-ui.csv", f"6,1.0,{750 * mib},{300 * mib},{14 * mib},2.0,0,")

        args = ["--root", os.fspath(self.repository.root), "--history-dir", os.fspath(history_dir)]
        self.assertEqual(updater.main([*args, "--check"]), 1)
        self.assertEqual(updater.main(args), 0)
        self.assertEqual(updater.main([*args, "--check"]), 0)
        updated = self.repository.read_json("TestJobDefinitions.json")
        by_id = {entry["id"]: entry for entry in updated["jobs"]}
        self.assertEqual((by_id["build-core"]["estimated_ram_mib"], by_id["build-core"]["estimated_disk_mib"]), (450, 10))
        self.assertEqual((by_id["tests-core"]["estimated_ram_mib"], by_id["tests-core"]["estimated_disk_mib"]), (129, 3))
        self.assertNotIn("estimated_ram_mib", by_id["fmt-core"])
        self.assertEqual((updated["app_job_template"][0]["estimated_ram_mib"],
                          updated["app_job_template"][0]["estimated_disk_mib"]), (750, 14))

    def test_estimate_refresh_ignores_memory_peaks_above_the_job_ceiling(self):
        # A run measures RAM and swap together; one that swapped far past its job's memory ceiling must not set
        # the job's fallback estimate, whether the refresh reads the history files or an SDScheduler that still
        # holds such a run in its estimate.
        import update_job_resource_estimates as updater

        mib = 1024 * 1024
        self.repository.populate(jobs=replace_job(JOBS, "tests-core", memory_mib=1024))
        history_dir = temp_dir(self) / "sds-history"
        local_dir = history_dir / "local"
        # Above the standing 16 GiB ceiling: two zero-filled rows of a picture claiming 0xff000010 pixels' width.
        self.write_history_csv(
            local_dir, "build-core.csv",
            f"1,1.0,{1079 * mib},{500 * mib},{4 * mib},30.0,0,",
            f"2,1.0,{2221 * mib},{600 * mib},{5 * mib},31.0,0,",
            f"3,1.0,25670000000,{9000 * mib},{6 * mib},900.0,0,",
        )
        # Above the job's own declared 1024 MiB ceiling.
        self.write_history_csv(
            local_dir, "tests-core.csv",
            f"4,1.0,{900 * mib},{400 * mib},0,2.0,0,",
            f"5,1.0,{1500 * mib},{400 * mib},0,2.0,0,",
        )
        ceiling = updater.job_memory_ceilings(self.repository.root)
        self.assertEqual(ceiling("build-core"), 16 * 1024 * mib)
        self.assertEqual(ceiling("tests-core"), 1024 * mib)
        self.assertEqual(ceiling("not-defined"), 16 * 1024 * mib)

        with capture_streams() as (_out, errors):
            estimates = updater.read_history_peaks(history_dir, ceiling)
        # The impossible run's disk still counts; only its memory is passed over.
        self.assertEqual(estimates["build-core"], (2221, 6))
        self.assertEqual(estimates["tests-core"], (900, 0))
        self.assertIn("Ignoring build-core's memory peak of 25670000000 bytes in local/build-core.csv", errors.getvalue())
        self.assertIn(f"Ignoring tests-core's memory peak of {1500 * mib} bytes", errors.getvalue())

        # An SDScheduler started before it passed over such runs answers with the impossible peak: the refresh
        # reads the history files instead.
        stale = {"build-core": (24481, 6), "tests-core": (1500, 0)}
        with patch_attrs(updater, read_ipc_history_peaks=lambda *a, **kw: stale,
                         default_history_dir=lambda *a, **kw: history_dir), capture_streams() as (_out, notice):
            self.assertEqual(updater.main(["--root", os.fspath(self.repository.root)]), 0)
        self.assertIn("reading the history files instead", notice.getvalue())
        by_id = {entry["id"]: entry for entry in self.repository.read_json("TestJobDefinitions.json")["jobs"]}
        self.assertEqual((by_id["build-core"]["estimated_ram_mib"], by_id["tests-core"]["estimated_ram_mib"]),
                         (2221, 900))

    def test_a_complete_tree_has_no_problems_committed_or_in_the_working_tree(self) -> None:
        head = self.repository.populate()
        self.assertEqual(self.problems(), [])
        self.assertEqual(self.problems(test_job_model.CommitTree(self.repository.root, head)), [])

    def test_every_tracked_file_needs_an_entry_beside_it(self) -> None:
        self.repository.populate()
        self.repository.write("core/new.rs", "fn new() {}\n")
        self.repository.write("docs/guide.txt", "guide\n")
        problems = self.problems()
        self.assertIn("core/new.rs has no entry in core/tjm.json", problems)
        self.assertIn("docs/guide.txt has no entry: docs/tjm.json does not exist", problems)

    def test_every_problem_names_the_file_it_concerns(self) -> None:
        mappings = self.copy_mappings()
        mappings["core/tjm.json"]["lib.rs"]["jobs"] = ["fmt-core", "tests-core", "vm-core", "no-such-job"]
        mappings["core/tjm.json"]["gone.rs"] = {"jobs": []}
        unnamed = {"id": "tests-unnamed", "kind": "tests", "command": "true", "description": "Named by no file."}
        self.repository.populate(mappings=mappings, jobs=[*JOBS, unnamed],
                                 groups={"everything": [job["id"] for job in JOBS]})
        self.repository.write_files({"docs/guide.txt": "guide\n", "broken/tjm.json": "{", "broken/file.txt": "text\n"})
        paths = {problem: problem.path for problem in self.problems()}
        self.assertEqual(paths, {
            "broken/file.txt has no entry in broken/tjm.json": "broken/file.txt",
            next(problem for problem in paths if problem.startswith("broken/tjm.json is not valid JSON")):
                "broken/tjm.json",
            "docs/guide.txt has no entry: docs/tjm.json does not exist": "docs/guide.txt",
            "core/tjm.json entry 'gone.rs' names a file that does not exist": "core/gone.rs",
            "core/tjm.json entry 'lib.rs' names job 'no-such-job', which TestJobDefinitions.json does not define":
                "core/lib.rs",
            "job 'tests-unnamed' is named by no file; name it directly in the entries of the files it builds or "
            "tests, or its key would never change and one pass would prove it forever": test_job_model.DEFINITIONS_FILE,
        })
        self.assertTrue(test_job_model.lies_under("core/lib.rs", "core"))
        self.assertFalse(test_job_model.lies_under("core/lib.rs", "cor"))
        self.assertTrue(test_job_model.lies_under("core/lib.rs", ""))

    def test_ignored_files_need_no_entry_and_deleted_files_leave_with_theirs(self) -> None:
        self.repository.populate()
        self.repository.write_files({
            ".gitignore": "*.log\n",
            "tjm.json": {**MAPPINGS["tjm.json"], ".gitignore": {"jobs": []}},
            "core/build.log": "output\n",
        })
        self.assertEqual(self.problems(), [])
        self.repository.delete("core/extra.rs")
        problems = self.problems()
        self.assertIn("core/tjm.json entry 'extra.rs' names a file that does not exist", problems)
        self.assertFalse(any(problem.startswith("core/extra.rs has no entry") for problem in problems))

    def test_an_entry_may_only_name_defined_jobs_and_groups(self) -> None:
        mappings = self.copy_mappings()
        mappings["core/tjm.json"]["lib.rs"]["jobs"] = ["tests-core", "no-such-job", "@missing"]
        self.repository.populate(mappings=mappings)
        problems = self.problems()
        self.assertIn(
            "core/tjm.json entry 'lib.rs' names job 'no-such-job', which TestJobDefinitions.json "
            "does not define", problems)
        self.assertIn(
            "core/tjm.json entry 'lib.rs' names group '@missing', which TestJobDefinitions.json "
            "does not define", problems)

    def test_only_a_hub_file_may_name_a_group(self) -> None:
        mappings = self.copy_mappings()
        mappings["core/tjm.json"]["lib.rs"]["jobs"] = ["@everything"]
        self.repository.populate(mappings=mappings)
        self.assertIn(
            "core/tjm.json entry 'lib.rs' names group '@everything', but only files listed in "
            "hub_files may name a group", self.problems())

    def test_a_hub_directory_lets_every_file_below_it_name_a_group(self) -> None:
        mappings = self.copy_mappings()
        # The file keeps naming its own jobs directly: a group adds reach, and
        # never stands in for the direct name that makes a job's sources count.
        mappings["core/tjm.json"]["lib.rs"]["jobs"] = ["fmt-core", "tests-core", "vm-core", "@everything"]
        mappings["corex/tjm.json"] = {"main.rs": {"jobs": ["@everything"]}}
        files = {**FILES, "corex/main.rs": "fn main() {}\n"}
        self.repository.populate(mappings=mappings, files=files, hub_files=["Cargo.lock", "core/"])
        # A directory hub reaches below itself and never into a sibling that
        # merely shares its name as a prefix.
        self.assertEqual(self.problems(), [
            "corex/tjm.json entry 'main.rs' names group '@everything', but only files listed in "
            "hub_files may name a group"])
        snapshot = test_job_model.read_snapshot(test_job_model.WorkingTree(self.repository.root))
        reached = test_job_model.files_by_job(snapshot)
        for job in JOBS:
            self.assertIn("everything", reached[job["id"]]["core/lib.rs"], job["id"])
            self.assertNotIn("corex/main.rs", reached[job["id"]], job["id"])

    def test_a_hub_directory_must_hold_a_tracked_file(self) -> None:
        self.repository.populate(hub_files=["Cargo.lock", "missing/", "core/"])
        self.assertEqual(self.problems(), [
            "TestJobDefinitions.json lists hub directory 'missing/', which holds no tracked file"])
        self.repository.populate(hub_files=["Cargo.lock", "../core/"])
        self.assertIn(
            "TestJobDefinitions.json lists hub file '../core/', which is not a repository-relative path",
            self.problems())

    def test_a_hub_file_must_be_tracked(self) -> None:
        self.repository.populate(hub_files=["Cargo.lock", "missing.toml"])
        self.assertIn(
            "TestJobDefinitions.json lists hub file 'missing.toml', which is not a tracked file",
            self.problems())

    def test_dependencies_point_only_to_earlier_jobs_and_ids_never_repeat(self) -> None:
        jobs = [*replace_job(JOBS, "build-core", depends_on=["tests-core"]), dict(JOBS[0])]
        self.repository.populate(jobs=jobs, groups={})
        problems = self.problems()
        self.assertIn(
            "TestJobDefinitions.json job 'build-core' depends on 'tests-core', which is not a job "
            "listed before it", problems)
        self.assertIn("TestJobDefinitions.json job 'fmt-core' repeats a job id", problems)

    def app_tree(self, app_jobs, *, app_groups=None, root_extra=None) -> None:

        self.repository.populate()
        root = definitions()
        root["app_job_slots"] = {"fmt-app-": "fmt-core", "tests-app-": "tests-core"}
        root["groups"] = {**root["groups"], "app-payloads": []}
        root["jobs"] = [*root["jobs"], *(root_extra or [])]
        self.repository.write(test_job_model.DEFINITIONS_FILE, root)
        document = {"jobs": app_jobs}
        if app_groups is not None:
            document["groups"] = app_groups
        self.repository.write("apps/demo/TestJobDefinitions.json", document)
        self.repository.write("apps/demo/main.rs", "fn main() {}\n")
        self.repository.write("apps/demo/tjm.json", {"main.rs": {"jobs": [job["id"] for job in app_jobs]}})

    DEMO_JOBS = [
        {"id": "fmt-app-demo", "kind": "format", "command": "true", "description": "Formats demo."},
        {"id": "tests-app-demo", "kind": "tests", "command": "true", "depends_on": ["build-core"],
         "description": "Runs demo's tests."},
        {"id": "tests-app-demo-more", "kind": "tests", "command": "true", "depends_on": ["tests-app-demo"],
         "description": "Runs demo's other tests."},
    ]

    def test_an_apps_own_jobs_stand_in_the_slot_the_root_names(self) -> None:
        payload = {"id": "tests-core-payload", "kind": "tests", "command": "true",
                   "depends_on": ["@app-payloads"], "description": "Uses every app's payload."}
        self.app_tree(
            self.DEMO_JOBS,
            app_groups={"everything": ["fmt-app-demo"], "app-payloads": ["tests-app-demo"]},
            root_extra=[payload],
        )
        self.repository.write("tjm.json", {**MAPPINGS["tjm.json"], "README.md": {"jobs": ["tests-core-payload"]}})
        self.assertEqual(self.problems(), [])
        snapshot = test_job_model.read_snapshot(test_job_model.WorkingTree(self.repository.root))
        definitions = snapshot.definitions
        self.assertEqual(
            [job.id for job in definitions.jobs],
            ["fmt-core", "fmt-app-demo", "osv-core", "build-core", "tests-core", "tests-app-demo",
             "tests-app-demo-more", "tests-extra", "vm-core", "tests-core-payload"],
        )
        self.assertEqual(definitions.source("tests-app-demo"), "apps/demo/TestJobDefinitions.json")
        self.assertEqual(definitions.source("tests-core"), test_job_model.DEFINITIONS_FILE)
        self.assertIn("fmt-app-demo", definitions.groups["everything"])
        self.assertEqual(definitions.by_id["tests-core-payload"].depends_on, ("tests-app-demo",),
                         "a group dependency stands for the jobs that joined the group")
        self.assertTrue(test_job_model.is_configuration("apps/demo/TestJobDefinitions.json"),
                        "an app's definitions are named by no entry, like the root's")

    def test_the_root_names_which_of_its_jobs_an_app_may_name(self) -> None:
        self.app_tree(self.DEMO_JOBS)
        root = json.loads((self.repository.root / test_job_model.DEFINITIONS_FILE).read_text())
        root["app_facing_jobs"] = ["tests-core"]
        self.repository.write(test_job_model.DEFINITIONS_FILE, root)
        self.assertEqual(self.problems(), [])
        snapshot = test_job_model.read_snapshot(test_job_model.WorkingTree(self.repository.root))
        self.assertEqual(snapshot.definitions.app_facing_jobs, ("tests-core",))

        # Only a root job, each once: an app's own jobs need no listing.
        root["app_facing_jobs"] = ["tests-core", "tests-core", "fmt-app-demo", "gone"]
        self.repository.write(test_job_model.DEFINITIONS_FILE, root)
        problems = self.problems()
        for expected in (
            "TestJobDefinitions.json lists app-facing job 'tests-core' twice",
            "TestJobDefinitions.json lists app-facing job 'fmt-app-demo', which apps/demo/TestJobDefinitions.json "
            "declares; an app names its own jobs anyway",
            "TestJobDefinitions.json lists app-facing job 'gone', which is not a defined job",
        ):
            self.assertIn(expected, problems)
        root["app_facing_jobs"] = "tests-core"
        self.repository.write(test_job_model.DEFINITIONS_FILE, root)
        self.assertIn("TestJobDefinitions.json: 'app_facing_jobs' must be a list of root job ids", self.problems())
        self.repository.write("apps/demo/TestJobDefinitions.json",
                              {"jobs": self.DEMO_JOBS, "app_facing_jobs": ["fmt-app-demo"]})
        self.assertIn("apps/demo/TestJobDefinitions.json has a field 'app_facing_jobs' only TestJobDefinitions.json "
                      "at the top of the tree may declare", self.problems())

    def test_an_app_declares_only_its_own_jobs_and_joins_only_root_groups(self) -> None:
        foreign = {"id": "tests-app-other", "kind": "tests", "command": "true", "description": "Not demo's."}
        root_like = {"id": "tests-core-mine", "kind": "tests", "command": "true", "description": "Not an app job."}
        late = {"id": "fmt-app-demo-late", "kind": "format", "command": "true", "depends_on": ["tests-core"],
                "description": "Depends on a job after its slot."}
        self.app_tree([*self.DEMO_JOBS, foreign, root_like, late], app_groups={"nowhere": ["fmt-app-demo"]})
        here = "apps/demo/TestJobDefinitions.json"
        problems = {problem: problem.path for problem in self.problems()}
        for expected in (
            f"{here} job 'tests-app-other' is named outside this app's families",
            f"{here} job 'tests-core-mine' is named outside this app's families",
            f"{here} joins group 'nowhere', which TestJobDefinitions.json does not define",
            f"{here} job 'fmt-app-demo-late' depends on 'tests-core', which is not a job listed before it",
        ):
            found = [problem for problem in problems if problem.startswith(expected)]
            self.assertEqual(len(found), 1, f"{expected!r} in {sorted(problems)}")
            self.assertEqual(problems[found[0]], here)
        self.repository.write(here, {"jobs": self.DEMO_JOBS, "hub_files": ["x"]})
        self.assertIn(
            f"{here} has a field 'hub_files' only TestJobDefinitions.json at the top of the tree may declare",
            self.problems())

    STANDARD_TEMPLATE = [
        {"each": "formatted", "id": "fmt-app-{app}{suffix}", "kind": "format", "command": "fmt {directory} {package}",
         "description": "Formats {package}.", "groups": ["everything"]},
        {"each": "tests", "id": "tests-app-{app}{suffix}", "kind": "tests", "command": "run {package} {target}",
         "depends_on": ["build-core"], "description": "Runs {target}.", "groups": ["everything", "app-payloads"]},
    ]
    STANDARD_DECLARATION = {
        "uses": [],
        "formatted": [{"suffix": "", "package": "demo"}],
        "unit": ["--all-targets"],
        "tests": [{"suffix": "", "package": "demo", "target": "bin:demo"},
                  {"suffix": "-more", "package": "demo", "target": "test:more"}],
    }

    def standard_tree(self, declaration, *, template=STANDARD_TEMPLATE) -> None:
        self.app_tree(self.DEMO_JOBS)
        root = self.repository.read_json(test_job_model.DEFINITIONS_FILE)
        if template is not None:
            root["app_job_template"] = template
        self.repository.write_files({
            test_job_model.DEFINITIONS_FILE: root,
            "apps/demo/TestJobDefinitions.json": {"standard_jobs": declaration},
        })

    @staticmethod
    def _template_fixture() -> dict:
        return read_json(ROOT / "scripts/app_job_template_fixture.json")

    def test_the_shared_fixture_is_what_a_standard_declaration_stands_for(self) -> None:
        # The Mutator's reader answers the same fixture (test_jobs/app_template/tests.rs).
        fixture = self._template_fixture()
        problems: list = []
        self.assertEqual(
            test_job_model.expanded_app_document(fixture["path"], fixture["app"], fixture["root"], problems),
            fixture["expected"])
        self.assertEqual(problems, [])

    def test_need_identifier_conformance_cases_are_shared_with_the_rust_reader(self) -> None:
        fixture = self._template_fixture()
        for field in ("host_needs", "test_host_needs"):
            for case in fixture["need_identifier_cases"]:
                with self.subTest(field=field, value=case["value"]):
                    app = copy.deepcopy(fixture["app"])
                    app["standard_jobs"][field] = case["value"]
                    problems = []
                    test_job_model.expanded_app_document(fixture["path"], app, fixture["root"], problems)
                    self.assertEqual(not problems, case["accepted"])

    def test_standard_native_build_and_test_runtime_needs_reach_their_own_jobs(self) -> None:
        fixture = self._template_fixture()
        problems: list = []
        answer = test_job_model.expanded_app_document(
            fixture["path"], fixture["app"], fixture["root"], problems)
        self.assertEqual(problems, [])
        jobs = {job["id"]: job for job in answer["jobs"]}
        for name in ("tests-app-demo-bin", "tests-app-demo-probe"):
            self.assertEqual(jobs[name]["host_needs"], ["test-python-dbus", "test-python-gobject"])
        for name in ("build-rust-app-demo", "build-app-demo", "check-production-app-demo", "clippy-app-demo"):
            self.assertEqual(jobs[name]["host_needs"], ["locale-library", "native-library-discovery"])
        self.assertNotIn("host_needs", jobs["tests-app-demo-extra"])
        self.assertNotIn("host_needs", jobs["fmt-app-demo"])
        del fixture["app"]["standard_jobs"]["test_host_needs"]
        answer = test_job_model.expanded_app_document(fixture["path"], fixture["app"], fixture["root"], problems)
        for job in answer["jobs"]:
            if job["id"] in ("tests-app-demo-bin", "tests-app-demo-probe"):
                self.assertNotIn("host_needs", job)
        del fixture["app"]["standard_jobs"]["host_needs"]
        answer = test_job_model.expanded_app_document(fixture["path"], fixture["app"], fixture["root"], problems)
        self.assertEqual(problems, [])
        for job in answer["jobs"]:
            self.assertNotIn("host_needs", job)

    def test_repository_apps_keep_their_input_check_but_join_no_builtin_payload_group(self) -> None:
        fixture = self._template_fixture()
        problems = []
        answer = test_job_model.expanded_app_document(
            "app-repositories/example/demo/TestJobDefinitions.json", fixture["app"], fixture["root"], problems)
        self.assertEqual(problems, [])
        self.assertNotIn("builtin-app-payloads", answer["groups"])
        jobs = {job["id"]: job for job in answer["jobs"]}
        self.assertTrue(jobs["build-app-demo"]["built_when_needed"])
        self.assertEqual(jobs["check-production-app-demo"]["checks_inputs_of"], "build-app-demo")

    def test_an_app_may_declare_its_standard_jobs_instead_of_writing_them(self) -> None:
        self.standard_tree(self.STANDARD_DECLARATION)
        self.assertEqual(self.problems(), [])
        definitions = test_job_model.read_snapshot(test_job_model.WorkingTree(self.repository.root)).definitions
        self.assertEqual(
            [job.id for job in definitions.jobs],
            ["fmt-core", "fmt-app-demo", "osv-core", "build-core", "tests-core", "tests-app-demo",
             "tests-app-demo-more", "tests-extra", "vm-core"],
        )
        self.assertEqual(definitions.by_id["fmt-app-demo"].command, "fmt apps/demo demo",
                         "the app's directory comes from where its definitions lie")
        self.assertEqual(definitions.by_id["tests-app-demo-more"].command, "run demo test:more")
        self.assertEqual(definitions.source("tests-app-demo"), "apps/demo/TestJobDefinitions.json")
        self.assertEqual(definitions.groups["app-payloads"], ("tests-app-demo", "tests-app-demo-more"))

    def test_a_standard_declaration_needs_the_template_and_every_part_well_formed(self) -> None:
        here = "apps/demo/TestJobDefinitions.json"
        self.standard_tree(self.STANDARD_DECLARATION, template=None)
        self.assertIn(f"{here} declares 'standard_jobs', but TestJobDefinitions.json has no 'app_job_template' "
                      "to make them from", self.problems())
        for broken, complaint in (
            *[({**self.STANDARD_DECLARATION, "host_needs": needs},
               "'host_needs' must list checked-build host needs, each once")
              for needs in (["locale", "locale"], ["-locale"], ["locale-"],
                            ["locale--library"], ["Locale"], [1])],
            *[({**self.STANDARD_DECLARATION, "test_host_needs": needs},
               "'test_host_needs' must list test runtime host needs, each once")
              for needs in (["locale", "locale"], ["-locale"], ["locale-"],
                            ["locale--library"], ["Locale"], [1], "locale")],
            ({**self.STANDARD_DECLARATION, "extra": []}, "has an unknown part 'extra'"),
            ({**self.STANDARD_DECLARATION, "unit": ["--all-targets; rm -rf /"]},
             "'unit' must list the app's `cargo test` invocations, each plain words"),
            ({**self.STANDARD_DECLARATION, "uses": ["shared"], "unit": ["-p shared"]},
             "'unit' must hold an invocation the app's own test build compiles; each one names a shared crate "
             "the app uses alone, which that crate's own build compiles"),
            ({**self.STANDARD_DECLARATION, "tests": [{"suffix": "", "package": "demo", "target": "binary:demo"}]},
             "'tests' must list, each under its own job-id 'suffix', a test target's 'package' and 'target'"),
            ({**self.STANDARD_DECLARATION, "formatted": [{"suffix": "", "package": "demo"},
                                                        {"suffix": "", "package": "other"}]},
             "'formatted' must list, each under its own job-id 'suffix', the Cargo 'package' whose formatting a "
             "job checks"),
        ):
            with self.subTest(complaint=complaint):
                self.standard_tree(broken)
                self.assertIn(f"{here} 'standard_jobs' {complaint}", self.problems())

    def test_a_hashed_job_needs_a_direct_name_and_a_skip_hashing_job_none(self) -> None:
        mappings = self.copy_mappings()
        mappings["core/tjm.json"]["extra.rs"]["jobs"] = []
        self.repository.populate(mappings=mappings)
        # Cargo.lock's `@everything` still reaches it; that is no name of its own.
        self.assertEqual([problem for problem in self.problems() if "'tests-extra'" in problem], [
            "job 'tests-extra' is named only through a group; name it directly in the entries of the files "
            "it builds or tests, or a change to them would never make it pending"])
        mappings["tjm.json"]["Cargo.lock"]["jobs"] = ["osv-core"]
        self.repository.write("tjm.json", mappings["tjm.json"])
        problems = self.problems()
        self.assertEqual(problems, [
            "job 'tests-extra' is named by no file; name it directly in the entries of the files it builds or "
            "tests, or its key would never change and one pass would prove it forever"])
        self.assertEqual(problems[0].path, test_job_model.DEFINITIONS_FILE)

    def test_a_build_job_must_skip_hashing(self) -> None:
        jobs = self.copy_jobs()
        del jobs[2]["skip_hashing"]
        self.repository.populate(jobs=jobs)
        self.assertIn(
            "TestJobDefinitions.json job 'build-core' is a build job; its outputs are local, so it "
            "must declare skip_hashing: true", self.problems())

    def test_a_private_scratch_is_a_tests_jobs_positive_size_in_mib(self) -> None:
        jobs = replace_job(JOBS, "tests-core", private_scratch_mib=202, private_scratch_size_mib=8192)
        self.repository.populate(jobs=jobs)
        self.assertEqual(self.problems(), [])

        jobs = replace_job(replace_job(replace_job(jobs, "tests-core", private_scratch_mib=0),
                                       "tests-extra", private_scratch_size_mib=8192),
                           "build-core", private_scratch_mib=1)
        self.repository.populate(jobs=jobs)
        problems = self.problems()
        self.assertIn("TestJobDefinitions.json job 'tests-core': 'private_scratch_mib' must be a positive whole "
                      "number of MiB", problems)
        self.assertIn("TestJobDefinitions.json job 'tests-extra': 'private_scratch_size_mib' sizes a scratch in "
                      "memory, which only 'private_scratch_mib' gives", problems)
        self.assertIn("TestJobDefinitions.json job 'build-core': only a tests job keeps its scratch in memory "
                      "('private_scratch_mib')", problems)

    def test_no_mapping_names_a_configuration_file(self) -> None:
        mappings = self.copy_mappings()
        mappings["tjm.json"]["TestJobDefinitions.json"] = {"jobs": []}
        mappings["core/tjm.json"]["tjm.json"] = {"jobs": []}
        self.repository.populate(mappings=mappings)
        problems = self.problems()
        self.assertIn(
            "tjm.json entry 'TestJobDefinitions.json' names a Test Jobs configuration file, which "
            "no mapping may name", problems)
        self.assertIn(
            "core/tjm.json entry 'tjm.json' names a Test Jobs configuration file, which no mapping "
            "may name", problems)

    def test_malformed_documents_are_named_precisely(self) -> None:
        self.repository.populate()
        self.repository.write("core/tjm.json", "{not json")
        self.repository.write(test_job_model.DEFINITIONS_FILE, {
            **definitions(), "extra": 1,
            "jobs": [*JOBS, {"id": "Bad Id", "kind": "tests", "command": "true", "description": "x"},
                     {"id": "odd", "kind": "sometimes", "command": "", "description": ""}],
        })
        problems = self.problems()
        self.assertIn("TestJobDefinitions.json has an unknown top-level field 'extra'", problems)
        self.assertTrue(any(problem.startswith("core/tjm.json is not valid JSON") for problem in problems))
        self.assertTrue(any("has an invalid id" in problem for problem in problems))
        self.assertTrue(any("job 'odd' has kind 'sometimes'" in problem for problem in problems))
        self.assertTrue(any("job 'odd' needs a non-empty command" in problem for problem in problems))
        self.assertTrue(any("job 'odd' needs a non-empty description" in problem for problem in problems))

    def test_an_untracked_mapping_is_validated_before_it_is_committed(self) -> None:
        self.repository.populate()
        self.repository.write("docs/guide.txt", "guide\n")
        self.repository.write("docs/tjm.json", {"guide.txt": {"jobs": []}})
        self.assertEqual(self.problems(), [])


RUSTC = "rustc 1.97.1 (8bab26f4f 2026-07-14)\ncommit-hash: 8bab26f4f"
# The same host before a compiler update, which still retires verdicts.
EARLIER_RUSTC = "rustc earlier\ncommit-hash: 0000000"


class KeyTests(RepositoryTestCase):
    def environment_tree(self, tools: HostTools, *, profile: str = "fixture") -> str:

        mappings = json.loads(json.dumps(MAPPINGS))
        mappings.update(PROBE_MAPPINGS)
        return self.repository.populate(mappings=mappings, files={
            **FILES, "config/host-requirements.json": requirements(profile), PROBE_FILE: tools.image_probe()})

    def test_a_committed_mode_change_retires_only_the_mapped_jobs(self) -> None:
        first = self.repository.populate()
        before = self.keyed(first)
        path = self.repository.root / 'core/lib.rs'
        path.chmod(0o755)
        second = self.repository.commit()
        after = self.keyed(second)
        before_tree = test_job_model.CommitTree(self.repository.root, first)
        after_tree = test_job_model.CommitTree(self.repository.root, second)
        self.assertEqual(before_tree.files(), after_tree.files())
        self.assertEqual(before_tree.input_identities()['core/lib.rs'][0], '100644')
        self.assertEqual(after_tree.input_identities()['core/lib.rs'][0], '100755')
        # The jobs core/lib.rs names; a dependency contributes its definition, never its inputs.
        mapped = {"fmt-core", "tests-core", "vm-core"}
        self.assertEqual(self.changed(before, after), mapped)
        plan = self.plan(second, first)
        for identifier in mapped:
            self.assertEqual(self.reasons(plan, identifier), ["core/lib.rs executable permission changed"], identifier)
        self.assertTrue(all(value is None for value in test_job_model.WorkingTree(
            self.repository.root).input_identities().values()))
        self.assertEqual(test_job_model.EmptyTree().input_identities(), {})

    def test_composite_inputs_forward_the_repositorys_own_modes(self) -> None:
        head = self.repository.populate()
        own = test_job_model.CommitTree(self.repository.root, head)
        repository = test_job_model.HostRepository('fixture-repository', self.repository.root)
        composed = test_job_model.CompositeTree(test_job_model.EmptyTree(), [(repository, own)])
        path = repository.path + '/core/lib.rs'
        self.assertEqual(composed.input_identities()[path], own.input_identities()['core/lib.rs'])
        (self.repository.root / 'core/lib.rs').chmod(0o755)
        moved = test_job_model.CommitTree(self.repository.root, self.repository.commit())
        after = test_job_model.CompositeTree(test_job_model.EmptyTree(), [(repository, moved)])
        self.assertEqual(composed.files(), after.files())
        self.assertNotEqual(composed.input_identities()[path], after.input_identities()[path])

    def test_xserver_resources_enter_only_the_xserver_builds_environment(self) -> None:
        # The X server's build bakes this host's font and encodings directories into its outputs, so the exact
        # identity of those outputs covers them; no verdict, and no other build, does.
        jobs = [{**job, "id": "build-xserver"} if job["id"] == "build-core" else
                {**job, "depends_on": ["build-xserver"]} if job.get("depends_on") else job for job in JOBS]
        head = self.repository.populate(jobs=jobs)
        environments = self.keyed(head).environments
        self.assertEqual(set(environments["build-xserver"]["xserver_resources"]), {"fonts", "encodings"})
        self.assertEqual([job for job, document in environments.items() if "xserver_resources" in document],
                         ["build-xserver"])

    def test_a_key_covers_the_files_that_name_the_job_and_nothing_else(self) -> None:
        first = self.repository.populate()
        before = self.keyed(first)
        self.repository.write("core/lib.rs", "fn core() { changed(); }\n")
        second = self.repository.commit()
        after = self.keyed(second)
        for job in ("fmt-core", "tests-core", "vm-core"):
            self.assertNotEqual(before.keys[job], after.keys[job], job)
        for job in ("tests-extra", "osv-core", "build-core"):
            self.assertEqual(before.keys[job], after.keys[job], job)

    def test_a_group_carries_a_hub_files_blob_into_every_member(self) -> None:
        first = self.repository.populate()
        before = self.keyed(first)
        self.repository.write("Cargo.lock", "lock v2\n")
        head = self.repository.commit()
        after = self.keyed(head)
        for job in JOBS:
            self.assertNotEqual(before.keys[job["id"]], after.keys[job["id"]], job["id"])
        self.assertIn("Cargo.lock changed (through @everything)", self.reasons(self.plan(head, first), "tests-core"))

    def test_a_dependency_contributes_its_definition_never_its_inputs(self) -> None:
        jobs = [dict(job) for job in JOBS]
        mappings = json.loads(json.dumps(MAPPINGS))
        mappings["core/tjm.json"]["extra.rs"]["jobs"] = ["tests-extra", "build-core"]
        first = self.repository.populate(jobs=jobs, mappings=mappings)
        before = self.keyed(first)
        self.repository.write("core/extra.rs", "fn extra() { more(); }\n")
        after = self.keyed(self.repository.commit())
        self.assertNotEqual(before.keys["build-core"], after.keys["build-core"])
        self.assertEqual(before.keys["tests-core"], after.keys["tests-core"])
        jobs[2] = {**jobs[2], "command": "make build"}
        self.repository.write(test_job_model.DEFINITIONS_FILE, definitions(jobs))
        rebuilt = self.keyed(self.repository.commit())
        for consumer in ("tests-core", "tests-extra", "vm-core"):
            self.assertNotEqual(after.keys[consumer], rebuilt.keys[consumer], consumer)
        self.assertEqual(after.keys["fmt-core"], rebuilt.keys["fmt-core"])

    def test_a_description_is_prose_and_never_changes_a_key(self) -> None:
        first = self.repository.populate()
        before = self.keyed(first)
        jobs = [dict(job) for job in JOBS]
        jobs[3] = {**jobs[3], "description": "Runs core's tests, in other words."}
        self.repository.write(test_job_model.DEFINITIONS_FILE, definitions(jobs))
        after = self.keyed(self.repository.commit())
        self.assertEqual(before.keys, after.keys)

    def test_the_profile_and_compiler_enter_verdict_keys_and_the_vm_image_only_vm_keys(self) -> None:
        tools = self.tools()
        tools.compiler("stable", RUSTC)
        tools.image("f" * 64)
        head = self.environment_tree(tools)
        before = self.keyed(head)
        self.assertEqual(before.environments["vm-core"]["vm_image"], "f" * 64)
        self.assertEqual({document["rustc"] for document in before.environments.values()}, {RUSTC})
        # The same tree on a host this test's requirements give another profile: the requirements are no job's
        # input, so only the profile a verdict covers changes, and an exact output key covers none.
        self.repository.write("config/host-requirements.json", requirements("other-profile"))
        other = self.keyed(self.repository.commit())
        self.assertEqual(self.changed(before, other), {job["id"] for job in JOBS if job["kind"] != "build"})
        tools.compiler("stable", "rustc 1.98.0 (0000000 2026-09-01)\ncommit-hash: 0000000")
        self.assertEqual(self.changed(before, self.keyed(head)), set(before.keys))
        tools.compiler("stable", RUSTC)
        tools.image("e" * 64)
        self.assertEqual(self.changed(before, self.keyed(head)), {"vm-core"})

    def test_keying_some_jobs_gives_their_keys_and_their_environments_alone(self) -> None:
        first = self.repository.populate()
        every = self.keyed(first)
        others = [job["id"] for job in JOBS if job["kind"] != "vm"]
        named = self.scheduler("plan", os.fspath(self.repository.root), "--ignore-proofs",
                               "--key-jobs", ",".join(others))
        self.assertEqual(named["named_keys"], {job: every.keys[job] for job in others})
        self.assertEqual(named["named_environments"], {job: every.environments[job] for job in others})
        # A tree read in place of HEAD, as a trial merge's is, keys as a checkout of it does.
        self.repository.write("core/lib.rs", "fn core() { changed(); }\n")
        self.repository.commit()
        in_place = self.scheduler("plan", os.fspath(self.repository.root), "--ignore-proofs", "--key-jobs",
                                  ",".join(others), "--head-tree", self.repository.git("rev-parse", f"{first}^{{tree}}"))
        self.assertEqual(in_place["named_keys"], named["named_keys"])

    def test_the_vm_image_identity_is_the_harness_portable_proof_identity(self) -> None:
        import sdscheduler_env_probe
        from vm_acceptance import configuration, provisioning
        from vm_acceptance.ubuntu_guest import UBUNTU_24_04

        public_key = "ssh-ed25519 seeddesk-guest-recipe-fixture"
        with tempfile.TemporaryDirectory() as temporary:
            cache = Path(temporary)
            identities, images = [], []
            for key_pair in (public_key, "ssh-ed25519 another-pair"):
                atomic_file.write_text(cache / "harness_ed25519.pub", key_pair + " comment\n")
                output = io.StringIO()
                with mock.patch.object(configuration, "CACHE", cache), \
                     mock.patch.object(provisioning, "selected_guest_recipe", return_value=UBUNTU_24_04), \
                     mock.patch.object(sys, "path", list(sys.path)), contextlib.redirect_stdout(output):
                    exec(sdscheduler_env_probe.VM_IMAGE_PROBE, {})
                identity = output.getvalue().strip()
                self.assertEqual(identity, UBUNTU_24_04.proof_identity()[0])
                result = subprocess.CompletedProcess([], 0, output.getvalue(), "")
                with mock.patch.object(sdscheduler_env_probe.subprocess, "run", return_value=result):
                    images.append(sdscheduler_env_probe.vm_image_identity(ROOT))
                identities.append(UBUNTU_24_04.cache_identity(key_pair)[0])
            # Each cache's own key pair makes its own cached image, and the one image a VM key covers.
            self.assertNotEqual(identities[0], identities[1])
            self.assertEqual(images, [identity, identity])

    def _probe_checkout(self, provisioning_source: str) -> tuple[Path, Path]:
        base = temp_dir(self)
        checkout, own = base / "checkout", base / "checkout/tests/vm/cache"
        own.mkdir(parents=True)
        write_files(checkout / "tests/vm/vm_acceptance", {
            "__init__.py": "",
            "configuration.py": f"from pathlib import Path\nCACHE = Path({os.fspath(own)!r})\n",
            "core.py": "class HostUnavailable(BaseException):\n    pass\n",
            "provisioning.py": provisioning_source,
        })
        return checkout, own

    def test_vm_proofs_need_no_ssh_key_and_ignore_the_caches_key_pair(self) -> None:
        # A server need not have provisioned an image or generated any key.
        # Once its cache has one, the same portable identity still holds.
        import sdscheduler_env_probe

        checkout, own = self._probe_checkout(
            "from types import SimpleNamespace\n"
            "def selected_guest_recipe():\n"
            "    return SimpleNamespace(name='fixture', proof_identity=lambda: ('portable-image', None))\n"
        )
        self.assertEqual(sdscheduler_env_probe.vm_image_identity(checkout), "portable-image")
        write_file(own / "harness_ed25519.pub", "ssh-ed25519 OWN\n")
        self.assertEqual(sdscheduler_env_probe.vm_image_identity(checkout), "portable-image")

    def test_vm_image_identity_reads_scheduler_vm_cache_override(self) -> None:
        # SDScheduler keeps VM planning inputs in its own vm_cache and binds that directory onto
        # tests/vm/cache inside jobs, so the out-of-sandbox probe must read that same cache.
        import sdscheduler_env_probe

        checkout, own = self._probe_checkout(
            "from types import SimpleNamespace\n"
            "from . import configuration\n"
            "from .core import HostUnavailable\n"
            "def _identity():\n"
            "    marker = configuration.CACHE / 'prepared.txt'\n"
            "    if not marker.is_file():\n"
            "        raise HostUnavailable(f'missing {marker}')\n"
            "    return (marker.read_text(encoding='utf-8').strip(), None)\n"
            "def selected_guest_recipe():\n"
            "    return SimpleNamespace(name='fixture', proof_identity=_identity)\n"
        )
        shared_cache = checkout.parent / "sdscheduler-vm-cache"
        write_file(shared_cache / "prepared.txt", "shared-cache-identity\n")
        self.assertEqual(
            sdscheduler_env_probe.vm_image_identity(checkout),
            {"guest_unavailable": f"missing {own / 'prepared.txt'}"},
        )
        self.assertEqual(
            sdscheduler_env_probe.vm_image_identity(checkout, vm_cache=os.fspath(shared_cache)),
            "shared-cache-identity",
        )


# One host profile, which every host SeedDesk supports matches, mapping neutral needs to this
# fixture's packages: one with an alternative, one that does not apply to
# this distribution, and one the profile records as a gap.
REQUIREMENTS = {
    "schema": 3,
    "needs": [
        {"id": "script-runtime", "tier": "install", "for": "the scripts"},
        {"id": "input-library", "tier": "install", "for": "the input devices"},
        {"id": "seat-library", "tier": "install", "for": "the seat"},
        {"id": "pixel-library", "tier": "install", "for": "the X server links it"},
        {"id": "audio-server", "tier": "development", "for": "the audio tests"},
        {"id": "namespace-policy", "tier": "install", "for": "user namespaces"},
        {"id": "print-server", "tier": "development", "for": "the printing tests"},
    ],
    "profiles": [{
        "id": "fixture",
        "backend": "dpkg",
        "unlock_pam_policy": "config/pam/fixture",
        "family": HOST_MATCHES,
        "releases": [{"id": "fixture", "validated": True, "matches": HOST_MATCHES}],
        "packages": {
            "script-runtime": {"name": "python3"},
            "input-library": {"name": "libinput-dev"},
            "seat-library": {"name": "libseat-dev"},
            "pixel-library": {"name": "libpixman-1-dev"},
            "audio-server": {"name": "pulseaudio", "alternatives": ["pipewire-pulse"]},
            "namespace-policy": {"not_applicable": "this fixture has no such restriction"},
            "print-server": {"gap": "no safe package exists"},
        },
        "test_environment": ["python3"],
    }],
}

# Fixture jobs paired with host_needs: build links input and seat libraries, tests use input
# library,
# extra tests use pixman (X server), and fmt, osv, and vm declare none.
NEED_JOBS = [
    {**job, "host_needs": needs} if needs else dict(job)
    for job, needs in zip(JOBS, ([], [], ["input-library", "seat-library"], ["input-library"],
                                 ["pixel-library"], []))
]
NEED_FILES = {**FILES, "config/host-requirements.json": json.dumps(REQUIREMENTS, indent=1) + "\n"}
NATIVE_PACKAGES = {"python3": "3.12.3-0ubuntu2.1", "libinput-dev": "1.25.0-1ubuntu3.7",
                   "libpixman-1-dev": "0.42.2-1build1", "libseat-dev": "0.8.0-1", "pipewire-pulse": "1.0.5-1ubuntu1",
                   "pulseaudio": None}
UNAVAILABLE_HOST_NEED = "declared by that tree, recorded as unavailable by this checkout's profile"
UNDECLARED_HOST_NEED = "declared by that tree, unknown to this checkout's profile"


def upgraded(name: str) -> dict[str, str | None]:

    return {package: f"{version.split('-')[0]}.1-1" if package == name and version else version
            for package, version in NATIVE_PACKAGES.items()}


def without_need(need: str, renamed: str | None = None) -> dict:

    profile = dict(REQUIREMENTS["profiles"][0])
    packages = dict(profile["packages"])
    mapped = packages.pop(need)
    needs = []
    for entry in REQUIREMENTS["needs"]:
        if entry["id"] != need:
            needs.append(entry)
        elif renamed is not None:
            needs.append({**entry, "id": renamed})
            packages[renamed] = mapped
    return {**REQUIREMENTS, "needs": needs, "profiles": [{**profile, "packages": packages}]}


class HostNeedTests(RepositoryTestCase):
    """A job's `host_needs` key it on the native packages it builds or runs
    against, and on nothing any other job's key covers. The package database
    SDScheduler reads is the stand-in `dpkg-query` this test installs."""

    def setUp(self) -> None:
        super().setUp()
        self.host_tools = self.tools()
        self.host_tools.install(NATIVE_PACKAGES)
        self.host_tools.compiler("stable", RUSTC)
        self.host = self.host_tools.environment()

    def populate(self, jobs=None, requirements=REQUIREMENTS) -> str:
        files = {**NEED_FILES, "config/host-requirements.json": json.dumps(requirements, indent=1) + "\n"}
        return self.repository.populate(jobs=NEED_JOBS if jobs is None else jobs, mappings=MAPPINGS,
                                        files=files)

    def keyed_with(self, commit: str, packages: dict[str, str | None]) -> Keyed:
        self.host_tools.install(packages)
        try:
            return self.keyed(commit)
        finally:
            self.host_tools.install(NATIVE_PACKAGES)

    def test_a_package_upgrade_changes_exactly_the_keys_of_the_jobs_whose_needs_name_it(self) -> None:
        head = self.populate()
        self.assertEqual(self.problems(), [])
        before = self.keyed(head)
        for package, consumers in (("libinput-dev", {"build-core", "tests-core"}),
                                   ("libseat-dev", {"build-core"}),
                                   ("libpixman-1-dev", {"tests-extra"})):
            self.assertEqual(self.changed(before, self.keyed_with(head, upgraded(package))), consumers, package)
        # An upgrade of a package no job's needs name changes no key.
        self.assertEqual(self.keyed_with(head, upgraded("pipewire-pulse")).keys, before.keys)
        # The test environment's packages are a build's exact inputs, never a verdict's.
        self.assertEqual(self.changed(before, self.keyed_with(head, upgraded("python3"))), {"build-core"})

    def test_a_build_revision_change_does_not_reach_verdicts_through_dependencies_or_input_checks(self):
        jobs = [*replace_job(NEED_JOBS, "build-core", built_when_needed=True),
                {"id": "check-production", "kind": "check", "command": "true",
                 "description": "Compiles the production inputs.",
                 "checks_inputs_of": "build-core", "host_needs": ["input-library", "seat-library"]}]
        commit = self.repository.populate(jobs=jobs, groups={"everything": [job["id"] for job in jobs
                                                                          if job["id"] != "check-production"]},
                                          mappings=MAPPINGS, files=NEED_FILES)
        snapshot = test_job_model.read_snapshot(test_job_model.CommitTree(self.repository.root, commit))
        self.assertFalse(snapshot.problems, snapshot.problems)
        old = self.keyed(commit)
        # A distribution's rebuild of the same release: a build's exact output identity covers it, a verdict
        # covers the upstream release alone.
        new = self.keyed_with(commit, {name: version + ".1" if version else None
                                       for name, version in NATIVE_PACKAGES.items()})
        self.assertEqual(self.changed(old, new), {"build-core"})
        self.assertEqual(old.environments["tests-core"]["host_packages"], {"libinput-dev": "1.25.0"})
        self.assertEqual(new.environments["tests-core"]["host_packages"], {"libinput-dev": "1.25.0"})

    def test_a_job_without_host_needs_covers_only_profile_compiler_and_guest(self) -> None:
        environments = self.keyed(self.populate()).environments
        compiler = environments["tests-core"]["rustc"]
        for job in ("fmt-core", "osv-core", "vm-core"):
            self.assertEqual(environments[job], {"host_profile": "fixture", "host_packages": {}, "rustc": compiler},
                             job)
        # A build's exact outputs cover the exact packages it builds with, the test environment's among them,
        # and no profile.
        self.assertEqual(environments["build-core"], {"host_packages": {
            "libinput-dev": "1.25.0-1ubuntu3.7", "libseat-dev": "0.8.0-1", "python3": "3.12.3-0ubuntu2.1"},
            "rustc": compiler})

    def test_declaring_host_needs_reaches_the_jobs_key_and_never_its_dependents(self) -> None:
        undeclared = self.keyed(self.populate(jobs=[{key: value for key, value in job.items() if key != "host_needs"}
                                                    for job in NEED_JOBS]))
        declared = self.keyed(self.populate())
        self.assertEqual(self.changed(undeclared, declared), {"build-core", "tests-core", "tests-extra"})

    def test_every_alternative_is_keyed_and_a_missing_package_stays_in_the_key(self) -> None:
        head = self.populate(jobs=replace_job(NEED_JOBS, "tests-core", host_needs=["audio-server", "namespace-policy"]))
        keyed = self.keyed(head)
        self.assertEqual(keyed.environments["tests-core"]["host_packages"],
                         {"pulseaudio": None, "pipewire-pulse": "1.0.5"})
        swapped = self.keyed_with(head, {**NATIVE_PACKAGES, "pulseaudio": "16.1-1", "pipewire-pulse": None})
        self.assertEqual(swapped.environments["tests-core"]["host_packages"],
                         {"pulseaudio": "16.1", "pipewire-pulse": None})
        self.assertEqual(self.changed(keyed, swapped), {"tests-core"})
        # A need that does not apply to this distribution names no package.
        alone = self.keyed(self.populate(jobs=replace_job(NEED_JOBS, "tests-core", host_needs=["namespace-policy"])))
        self.assertEqual(alone.environments["tests-core"], keyed.environments["fmt-core"])

    def test_a_need_the_host_cannot_resolve_keys_a_placeholder_and_never_stands_proven(self) -> None:
        # Without a complete runtime identity the job still runs, selected by its inputs, but no earlier
        # verdict stands in for it: its key is new on every plan.
        for label, needs, placeholder in (("a gap", ["print-server"], {"print-server": UNAVAILABLE_HOST_NEED}),
                                          ("an undeclared need", ["compiler-cache"],
                                           {"compiler-cache": UNDECLARED_HOST_NEED})):
            with self.subTest(label):
                head = self.populate(jobs=replace_job(NEED_JOBS, "tests-core", host_needs=["input-library", *needs]))
                keyed = self.keyed(head)
                self.assertEqual(keyed.environments["tests-core"]["unresolved_host_needs"], placeholder)
                self.assertEqual(keyed.environments["tests-core"]["host_packages"], {"libinput-dev": "1.25.0"})
                self.assertNotEqual(self.keyed(head).keys["tests-core"], keyed.keys["tests-core"])
                self.assertEqual(self.keyed(head).keys["tests-extra"], keyed.keys["tests-extra"],
                                 "every other job keys as it would")
                self.prove(head, "tests-core", "tests-extra", keyed=keyed)
                pending = self.pending_ids(head, None)
                self.assertIn("tests-core", pending)
                self.assertNotIn("tests-extra", pending)
        # On a host no profile matches, no job's identity is complete.
        elsewhere = [{"id": "no-such-distribution"}]
        head = self.populate(requirements={**REQUIREMENTS, "profiles": [
            {**REQUIREMENTS["profiles"][0], "family": elsewhere,
             "releases": [{"id": "fixture", "validated": True, "matches": elsewhere}]}]})
        self.assertEqual(self.changed(self.keyed(head), self.keyed(head)), {job["id"] for job in JOBS})
        # A package database that cannot be read refuses the plan rather than keying without it.
        self.host_tools.install(None)
        with self.assertRaises(sds.SchedulerError):
            self.keyed(self.populate())

    def test_the_probe_reads_every_needed_package_of_both_trees_at_once(self) -> None:
        # A base whose job still declares a need the checkout's jobs dropped
        # is keyed on that need's packages, read with the checkout's own.
        base = self.populate(jobs=replace_job(NEED_JOBS, "tests-extra", host_needs=["audio-server"]))
        plan = self.plan(self.populate(), base)
        # One query, of every package either tree's needs or the test environment name (its format, a
        # multi-line argument, spans the record's first lines).
        self.assertEqual([query.split(" -- ", 1)[1] for query in self.host_tools.package_queries() if " -- " in query],
                         ["libinput-dev libpixman-1-dev libseat-dev pipewire-pulse pulseaudio python3"])
        self.assertEqual(self.ids(plan), ["build-core", "tests-extra"])
        self.assertEqual(self.reasons(plan, "tests-extra"),
                         ["the host needs its key covers changed: +pixel-library, -audio-server"])

    def test_a_job_that_gains_a_host_need_is_pending_alone_and_says_why(self) -> None:
        jobs = [({k: v for k, v in job.items() if k != "host_needs"} if job["id"] == "tests-core" else dict(job))
                for job in NEED_JOBS]
        base = self.populate(jobs=jobs)
        head = self.populate()
        plan = self.plan(head, base)
        self.assertEqual(self.ids(plan), ["build-core", "tests-core"])
        self.assertEqual(self.reasons(plan, "tests-core"), ["the host needs its key covers changed: +input-library"])

    def test_a_base_still_naming_a_need_head_removed_keys_and_its_job_is_pending(self) -> None:
        base = self.populate()
        jobs = [({k: v for k, v in job.items() if k != "host_needs"} if job["id"] == "tests-extra" else dict(job))
                for job in NEED_JOBS]
        head = self.populate(jobs=jobs, requirements=without_need("pixel-library"))
        self.assertEqual(self.problems(), [])
        # Both trees are keyed on the checkout's profile, which no longer declares the base's need.
        plan = self.plan(head, base)
        # The guest's key covers the requirements too: this fixture has no harness probe to state its image.
        self.assertEqual(self.ids(plan), ["build-core", "tests-extra", "vm-core"])
        self.assertEqual({item.job.id: [reason.describe() for reason in item.reasons] for item in plan.pending
                          if item.job.id != "vm-core"},
                         {"build-core": ["pulled in by tests-extra", "pulled in by vm-core"],
                          "tests-extra": ["the host needs its key covers changed: -pixel-library"]})

    def test_a_need_renamed_in_jobs_and_profile_keys_the_base_and_its_jobs_are_pending(self) -> None:
        base = self.populate()
        jobs = [{**job, "host_needs": ["input-devices" if need == "input-library" else need
                                       for need in job["host_needs"]]} if "host_needs" in job else dict(job)
                for job in NEED_JOBS]
        head = self.populate(jobs=jobs, requirements=without_need("input-library", renamed="input-devices"))
        self.assertEqual(self.problems(), [])
        plan = self.plan(head, base)
        # The guest's key covers the requirements too: this fixture has no harness probe to state its image.
        self.assertEqual(self.ids(plan), ["build-core", "tests-core", "vm-core"])
        self.assertEqual(self.reasons(plan, "tests-core"),
                         ["the host needs its key covers changed: +input-devices, -input-library"])

    def test_host_needs_name_need_ids_the_host_requirements_declare(self) -> None:
        cases = {
            "an undeclared need": (["compiler-cache"], "does not declare"),
            "not a list": ("input-library", "must be a list of the need ids"),
            "a repeated need": (["input-library", "input-library"], "names a host need twice"),
        }
        for label, (needs, problem) in cases.items():
            with self.subTest(label):
                self.populate(jobs=replace_job(NEED_JOBS, "tests-core", host_needs=needs))
                self.assertTrue(any(problem in text for text in self.problems()), self.problems())
        self.repository.populate(jobs=NEED_JOBS)
        self.repository.delete("config/host-requirements.json")
        self.repository.delete("config/tjm.json")
        tree = test_job_model.CommitTree(self.repository.root, self.repository.commit())
        self.assertTrue(any("names host needs, but the tree has no config/host-requirements.json" in text
                            for text in self.problems(tree)), self.problems(tree))

    def test_the_real_trees_host_needs_resolve_on_every_profile(self) -> None:
        import host_requirements

        definitions_, problems = test_job_model.parse_tree_definitions(ROOT)
        self.assertEqual(problems, [])
        declaring = [job for job in definitions_.jobs if job.host_needs]
        self.assertTrue(declaring)
        needs = sorted({need for job in declaring for need in job.host_needs})
        for profile_id, profile in host_requirements.load_profiles(ROOT).items():
            with self.subTest(profile_id):
                # What SDScheduler keys a need with: its package and the alternatives, none where the need does
                # not apply to this distribution, a placeholder that never stands proven where it is a gap.
                mapping = {package.need_id: None if package.gap is not None else
                           () if package.not_applicable is not None else (package.name, *package.alternatives)
                           for package in profile.packages if package.need_id is not None}
                # Every need resolves to packages or an explicit not-applicable
                # declaration; missing mappings and declared gaps still fail.
                self.assertEqual([need for need in needs if mapping.get(need) is None], [], profile_id)
                self.assertEqual(
                    {need for need in needs if not mapping[need]},
                    {package.need_id for package in profile.packages
                     if package.need_id in needs and package.not_applicable is not None},
                    profile_id,
                )


class PendingTests(RepositoryTestCase):
    def test_a_canonical_checkout_runs_every_unproven_job_and_every_check_of_the_outside_world(self) -> None:
        head = self.repository.populate()
        plan = self.plan(head, None)
        self.assertEqual(self.ids(plan), [job["id"] for job in JOBS])
        self.assertEqual(self.reasons(plan, "build-core"), [
            "no base (canonical checkout): no proof for this key", "pulled in by tests-core",
            "pulled in by tests-extra", "pulled in by vm-core"])
        self.prove(head, "fmt-core", "build-core", "tests-core", "tests-extra", "vm-core")
        plan = self.plan(head, None)
        self.assertEqual(self.ids(plan), ["osv-core"])
        self.assertEqual(self.reasons(plan, "osv-core"), [
            "no base (canonical checkout): it checks what changes outside the repository "
            "(advisories, this host), so it runs every time"])
        self.assertEqual([reason.document()["kind"] for item in plan.pending for reason in item.reasons],
                         ["canonical"], "the check history knows the kind; only its words are new")
        self.assertEqual(plan.proven, ())

    def test_a_proven_build_runs_only_for_a_pending_job_that_reads_its_outputs(self) -> None:
        # Its outputs stay where it ran, so a reader always needs a run of it;
        # its proof only says that these inputs already passed it.
        head = self.repository.populate()
        self.prove(head, "fmt-core", "build-core", "tests-core", "vm-core")
        plan = self.plan(head, None)
        self.assertEqual(self.ids(plan), ["osv-core", "build-core", "tests-extra"])
        self.assertEqual(self.reasons(plan, "build-core"), ["pulled in by tests-extra"])
        self.prove(head, "tests-extra")
        self.assertEqual(self.ids(self.plan(head, None)), ["osv-core"])

    def test_a_build_checks_inputs_only_it_reads_until_its_key_has_a_proof(self) -> None:
        # A file only the build reads (a test list, a patch it applies) is
        # checked by the build alone, with a base or without one.
        mappings = json.loads(json.dumps(MAPPINGS))
        mappings["core/tjm.json"]["list.toml"] = {"jobs": ["build-core"]}
        base = self.repository.populate(mappings=mappings, files={**FILES, "core/list.toml": "[list]\n"})
        self.prove(base, "fmt-core", "build-core", "tests-core", "tests-extra", "vm-core")
        self.repository.write("core/list.toml", "[list]\nchanged = true\n")
        head = self.repository.commit()
        for comparison in (base, None):
            plan = self.plan(head, comparison)
            self.assertEqual([job for job in self.ids(plan) if job != "osv-core"], ["build-core"])
            self.assertEqual(self.reasons(plan, "build-core")[:1],
                             ["core/list.toml changed" if comparison else
                              "no base (canonical checkout): no proof for this key"])
        self.prove(head, "build-core")
        plan = self.plan(head, base)
        self.assertEqual(self.ids(plan), [])
        self.assertEqual(plan.proven, ("build-core",))
        self.assertEqual(self.ids(self.plan(head, None)), ["osv-core"])

    def test_a_changed_file_makes_the_jobs_it_names_pending_and_pulls_their_builds(self) -> None:
        base = self.repository.populate()
        plan = self.plan(self.repository.commit_file("core/extra.rs", "fn extra() { changed(); }\n"), base)
        self.assertEqual(self.ids(plan), ["build-core", "tests-extra"])
        self.assertEqual(self.reasons(plan, "tests-extra"), ["core/extra.rs changed"])
        self.assertEqual(self.reasons(plan, "build-core"), ["pulled in by tests-extra"])

    def test_the_jobs_that_pulled_one_in_are_named_in_the_list_order(self) -> None:
        base = self.repository.populate()
        plan = self.plan(self.repository.commit_file("core/lib.rs", "fn core() { changed(); }\n"), base)
        self.assertEqual(self.ids(plan), ["fmt-core", "build-core", "tests-core", "vm-core"])
        self.assertEqual(self.reasons(plan, "build-core"), ["pulled in by tests-core", "pulled in by vm-core"])

    def test_a_proof_from_any_gate_keeps_a_changed_job_from_running(self) -> None:
        base = self.repository.populate()
        head = self.repository.commit_file("core/extra.rs", "fn extra() { changed(); }\n")
        self.prove(head, "tests-extra")
        plan = self.plan(head, base)
        self.assertEqual(self.ids(plan), [])
        self.assertEqual(plan.proven, ("tests-extra",))

    def test_inputs_proven_under_another_environment_are_pending_until_it_returns(self) -> None:
        tools = self.tools()
        tools.compiler("stable", EARLIER_RUSTC)
        tools.image("f" * 64)
        mappings = {**self.copy_mappings(), **PROBE_MAPPINGS}
        base = self.repository.populate(mappings=mappings, files={**FILES, PROBE_FILE: tools.image_probe()})
        self.repository.write_files({"core/lib.rs": "fn core() { changed(); }\n",
                                     "core/extra.rs": "fn extra() { changed(); }\n"})
        head = self.repository.commit()
        self.prove(head, "tests-extra", "vm-core")
        tools.compiler("stable", RUSTC)
        plan = self.plan(head, base)
        self.assertIn("tests-extra", self.ids(plan), "a proof holds only for the environment it ran in")
        self.assertEqual(self.reasons(plan, "tests-extra"), ["core/extra.rs changed"])
        tools.compiler("stable", EARLIER_RUSTC)
        self.assertEqual(self.plan(head, base).proven, ("tests-extra", "vm-core"))

    def test_a_skip_hashing_job_runs_whenever_its_key_changed(self) -> None:
        base = self.repository.populate()
        head = self.repository.commit_file("Cargo.lock", "lock v2\n")
        self.prove(head, "osv-core")
        plan = self.plan(head, base)
        self.assertIn("osv-core", self.ids(plan))
        self.assertIn("Cargo.lock changed (through @everything)", self.reasons(plan, "tests-core"))

    def test_an_unchanged_tree_has_nothing_pending(self) -> None:
        base = self.repository.populate()
        head = self.repository.commit_file("README.md", "only documentation\n")
        self.assertEqual(self.pending_ids(head, base), [])

    def test_a_deleted_file_reruns_what_it_fed(self) -> None:
        base = self.repository.populate()
        self.repository.delete("core/extra.rs")
        mappings = self.copy_mappings()
        del mappings["core/tjm.json"]["extra.rs"]
        mappings["core/tjm.json"]["lib.rs"]["jobs"].append("tests-extra")
        plan = self.plan(self.repository.commit_file("core/tjm.json", mappings["core/tjm.json"]), base)
        self.assertIn("core/extra.rs was deleted", self.reasons(plan, "tests-extra"))
        self.assertIn("core/lib.rs now names it", self.reasons(plan, "tests-extra"))

    def test_a_new_job_and_a_changed_definition_are_pending_a_reworded_one_is_not(self) -> None:
        base = self.repository.populate()
        jobs = [*replace_job(replace_job(JOBS, "fmt-core", command="cargo fmt --check"),
                             "tests-core", description="Runs every test of core."),
                {"id": "tests-new", "kind": "tests", "command": "true", "description": "New."}]
        mappings = self.copy_mappings()
        mappings["core/tjm.json"]["lib.rs"]["jobs"].append("tests-new")
        self.repository.write_files({test_job_model.DEFINITIONS_FILE: definitions(jobs),
                                     "core/tjm.json": mappings["core/tjm.json"]})
        plan = self.plan(self.repository.commit(), base)
        self.assertEqual(self.ids(plan), ["fmt-core", "tests-new"])
        self.assertEqual(self.reasons(plan, "fmt-core"), ["its definition changed"])
        self.assertEqual(self.reasons(plan, "tests-new"), ["new job: the base defines no job of this name"])

    def test_a_dependency_with_a_proof_is_not_pulled_in(self) -> None:
        jobs = self.copy_jobs()
        jobs.insert(4, {"id": "check-core", "kind": "check", "command": "true", "description": "Checks core."})
        jobs[5] = {**jobs[5], "depends_on": ["build-core", "check-core"]}
        mappings = self.copy_mappings()
        mappings["core/tjm.json"]["lib.rs"]["jobs"].append("check-core")
        base = self.repository.populate(jobs=jobs, mappings=mappings)
        head = self.repository.commit_file("core/extra.rs", "fn extra() { changed(); }\n")
        self.assertEqual(self.pending_ids(head, base), ["build-core", "check-core", "tests-extra"])
        self.prove(head, "check-core")
        self.assertEqual(self.pending_ids(head, base), ["build-core", "tests-extra"])

    def test_failed_jobs_run_first_with_what_they_depend_on(self) -> None:
        head = self.repository.populate()
        pending = [job["id"] for job in JOBS]
        definitions_ = test_job_model.read_snapshot(
            test_job_model.CommitTree(self.repository.root, head)).definitions
        self.assertEqual(gate_plan.run_order(definitions_, pending, ["vm-core"]),
                         ["build-core", "vm-core", "fmt-core", "osv-core", "tests-core", "tests-extra"])
        self.assertEqual(gate_plan.run_order(definitions_, pending, ["unknown", "fmt-core"]),
                         pending)
        self.assertEqual(gate_plan.run_order(definitions_, ["tests-core"], ["vm-core"]),
                         ["tests-core"])
        plan = self.plan(head, None, failed=["tests-extra"])
        self.assertEqual(self.ids(plan)[:2], ["build-core", "tests-extra"])


BUILT_WHEN_NEEDED_JOBS = [
    {"id": "fmt-core", "kind": "format", "command": "true", "description": "Formats core."},
    {"id": "build-runtime-core", "kind": "build", "command": "true", "skip_hashing": True,
     "built_when_needed": True, "description": "Builds core's release executables."},
    {"id": "check-production-core", "kind": "check", "command": "true",
     "checks_inputs_of": "build-runtime-core", "description": "Compiles core's production configuration."},
    {"id": "vm-runtime", "kind": "vm", "command": "true", "depends_on": ["build-runtime-core"],
     "description": "Boots core's release executables in a guest."},
]
BUILT_WHEN_NEEDED_MAPPINGS = {
    "config/tjm.json": CONFIG_MAPPING,
    "tjm.json": {
        "Cargo.lock": {"jobs": ["@everything"]},
        "check.py": {"jobs": ["check-production-core"]},
    },
    "core/tjm.json": {
        "lib.rs": {"jobs": ["fmt-core", "build-runtime-core"]},
        "guest.py": {"jobs": ["vm-runtime"]},
    },
}
BUILT_WHEN_NEEDED_FILES = {
    "config/host-requirements.json": requirements(),
    "Cargo.lock": "lock v1\n",
    "check.py": "print('check')\n",
    "core/lib.rs": "fn core() {}\n",
    "core/guest.py": "print('guest')\n",
}


class BuiltWhenNeededTests(RepositoryTestCase):
    """A build whose outputs are its purpose runs only where they are needed,
    and the check of its inputs stands in for it as their compile check."""

    def populate(self, jobs=None, mappings=None) -> str:
        jobs = BUILT_WHEN_NEEDED_JOBS if jobs is None else jobs
        return self.repository.populate(
            jobs=jobs, mappings=BUILT_WHEN_NEEDED_MAPPINGS if mappings is None else mappings,
            files=BUILT_WHEN_NEEDED_FILES,
            groups={"everything": [job["id"] for job in jobs if "checks_inputs_of" not in job]})

    def test_a_change_to_its_inputs_runs_the_check_and_not_the_build(self) -> None:
        base = self.populate()
        self.assertEqual(self.problems(), [])
        self.repository.write("core/lib.rs", "fn core() { changed(); }\n")
        head = self.repository.commit()
        plan = self.plan(head, base)
        self.assertEqual(self.ids(plan), ["fmt-core", "check-production-core"])
        self.assertEqual(self.reasons(plan, "check-production-core"), ["core/lib.rs changed"])
        self.assertNotEqual(self.keyed(head).keys["build-runtime-core"], self.keyed(base).keys["build-runtime-core"],
                            "its key still covers its inputs, which keeps the outputs kept under it exact")

    def test_a_job_that_needs_its_outputs_pulls_it_in(self) -> None:
        base = self.populate()
        self.repository.write("core/guest.py", "print('changed')\n")
        head = self.repository.commit()
        plan = self.plan(head, base)
        self.assertEqual(self.ids(plan), ["build-runtime-core", "vm-runtime"])
        self.assertEqual(self.reasons(plan, "build-runtime-core"), ["pulled in by vm-runtime"])

    def test_a_canonical_checkout_builds_it_only_for_a_job_that_needs_it(self) -> None:
        head = self.populate()
        self.assertIn("build-runtime-core", self.ids(self.plan(head, None)))
        self.prove(head, "vm-runtime")
        self.assertNotIn("build-runtime-core", self.ids(self.plan(head, None)),
                         "only the hand-over a canonical gate asks for builds it then")

    def test_the_check_is_named_by_the_builds_files_and_by_its_own(self) -> None:
        base = self.populate()
        for path, reason in (("core/lib.rs", "core/lib.rs changed"),
                             ("Cargo.lock", "Cargo.lock changed (through @everything)")):
            with self.subTest(path):
                self.repository.write(path, f"changed {path}\n")
                head = self.repository.commit()
                plan = self.plan(head, base)
                self.assertEqual(self.reasons(plan, "check-production-core"), [reason])
                base = head
        self.repository.write("check.py", "print('changed')\n")
        head = self.repository.commit()
        self.assertEqual(self.ids(self.plan(head, base)), ["check-production-core"])

    def test_being_built_when_needed_changes_no_definition_key(self) -> None:
        head = self.populate()
        keys = self.keyed(head).keys
        jobs = [{key: value for key, value in job.items() if key != "built_when_needed"}
                for job in BUILT_WHEN_NEEDED_JOBS[:2]] + [dict(job) for job in BUILT_WHEN_NEEDED_JOBS[3:]]
        mappings = json.loads(json.dumps(BUILT_WHEN_NEEDED_MAPPINGS))
        del mappings["tjm.json"]["check.py"]
        self.repository.write(test_job_model.DEFINITIONS_FILE, definitions(
            jobs, groups={"everything": [job["id"] for job in jobs]}))
        self.repository.write("tjm.json", mappings["tjm.json"])
        # The build's inputs are the same: its key, which a guest's key reads its definition through, stands.
        plain = self.keyed(self.repository.commit()).keys
        self.assertEqual(plain["build-runtime-core"], keys["build-runtime-core"])
        self.assertEqual(plain["vm-runtime"], keys["vm-runtime"],
                         "saying when a build runs must not retire the proof of every guest that boots it")

    def test_the_definitions_hold_each_property_to_its_meaning(self) -> None:
        def problems_for(jobs, mappings=None) -> list[str]:
            self.populate(jobs=jobs, mappings=mappings)
            return [str(problem) for problem in self.problems()]

        here = test_job_model.DEFINITIONS_FILE
        without_check_mapping = copy.deepcopy(BUILT_WHEN_NEEDED_MAPPINGS)
        del without_check_mapping["tjm.json"]["check.py"]
        cases = (
            (replace_job(BUILT_WHEN_NEEDED_JOBS, "fmt-core", built_when_needed=True), None,
             f"{here} job 'fmt-core' is a format job; only a build job, whose outputs are its purpose, "
             "may be built_when_needed"),
            ([j for j in BUILT_WHEN_NEEDED_JOBS if j["id"] != "check-production-core"], without_check_mapping,
             f"{here} job 'build-runtime-core' is built_when_needed, but no job checks its inputs "
             "(checks_inputs_of); a change to them would compile nothing until a VM job or a hand-over "
             "needed its outputs"),
            (replace_job(BUILT_WHEN_NEEDED_JOBS, "check-production-core", checks_inputs_of="fmt-core"), None,
             f"{here} job 'check-production-core' checks the inputs of 'fmt-core', which is not "
             "built_when_needed; a job that runs whenever its own inputs change is their check already, "
             "and only a share of a split tests job may stand on another tests job's inputs"),
            (replace_job(BUILT_WHEN_NEEDED_JOBS, "check-production-core", checks_inputs_of="vm-runtime"), None,
             f"{here} job 'check-production-core' checks the inputs of 'vm-runtime', which is not a job "
             "listed before it"),
            (replace_job(BUILT_WHEN_NEEDED_JOBS, "check-production-core", skip_hashing=True), None,
             f"{here} job 'check-production-core' checks the inputs of another job, so it keeps proofs: "
             "it may be neither a build job nor skip_hashing"),
        )
        for jobs, mappings, expected in cases:
            with self.subTest(expected=expected[:60]):
                self.assertIn(expected, problems_for(jobs, mappings))
        self.repository.write(test_job_model.DEFINITIONS_FILE, definitions(
            BUILT_WHEN_NEEDED_JOBS, groups={"everything": [job["id"] for job in BUILT_WHEN_NEEDED_JOBS]}))
        self.repository.commit()
        self.assertIn(f"{here} group 'everything' names 'check-production-core', which checks the inputs of "
                      "'build-runtime-core' and so is named wherever that job is",
                      [str(problem) for problem in self.problems()])
        self.assertEqual([problem for problem in problems_for(BUILT_WHEN_NEEDED_JOBS, without_check_mapping)
                          if "check-production-core" in problem], [],
                         "a check needs no name of its own: the files naming what it checks reach it")


SPLIT_JOBS = [
    {"id": "py-servers", "kind": "tests", "command": "true", "description": "Runs the servers' tests."},
    {"id": "py-servers-execution", "kind": "tests", "command": "true", "checks_inputs_of": "py-servers",
     "description": "Runs the servers' execution tests."},
    {"id": "fmt-core", "kind": "format", "command": "true", "description": "Formats core."},
]
SPLIT_MAPPINGS = {
    "config/tjm.json": CONFIG_MAPPING,
    "tjm.json": {
        "Cargo.lock": {"jobs": ["@everything"]},
        "servers.py": {"jobs": ["py-servers"]},
        "test_servers.py": {"jobs": ["py-servers"], "flake": True},
        "test_execution.py": {"jobs": ["py-servers-execution"], "flake": True},
        "lib.rs": {"jobs": ["fmt-core"]},
    },
}
SPLIT_FILES = {
    "config/host-requirements.json": requirements(),
    "Cargo.lock": "lock v1\n",
    "servers.py": "print('servers')\n",
    "test_servers.py": "print('servers test')\n",
    "test_execution.py": "print('execution test')\n",
    "lib.rs": "fn core() {}\n",
}


class SplitTestsJobTests(RepositoryTestCase):
    """A tests job split into shares runs each share wherever the job would
    run, while a test file starts only the share that runs it."""

    def populate(self, jobs=None) -> str:
        jobs = SPLIT_JOBS if jobs is None else jobs
        return self.repository.populate(
            jobs=jobs, mappings=SPLIT_MAPPINGS, files=SPLIT_FILES,
            groups={"everything": [job["id"] for job in jobs if "checks_inputs_of" not in job]})

    def pending_after(self, path: str) -> list[str]:
        base = self.populate()
        self.assertEqual(self.problems(), [])
        self.repository.write(path, "print('changed')\n")
        return [item.job.id for item in self.plan(self.repository.commit(), base).pending]

    def test_a_file_that_starts_the_job_starts_every_share(self) -> None:
        self.assertEqual(self.pending_after("servers.py"), ["py-servers", "py-servers-execution"])

    def test_a_group_reaches_the_shares_through_the_job(self) -> None:
        self.assertEqual(self.pending_after("Cargo.lock"), ["py-servers", "py-servers-execution", "fmt-core"])

    def test_a_test_file_starts_only_the_share_that_runs_it(self) -> None:
        self.assertEqual(self.pending_after("test_execution.py"), ["py-servers-execution"])
        self.assertEqual(self.pending_after("test_servers.py"), ["py-servers", "py-servers-execution"])

    def test_only_a_tests_job_shares_a_tests_job_and_never_a_share(self) -> None:
        here = test_job_model.DEFINITIONS_FILE
        refusal = ("which is not built_when_needed; a job that runs whenever its own inputs change is their check "
                   "already, and only a share of a split tests job may stand on another tests job's inputs")
        cases = (
            ("a check of a tests job", [SPLIT_JOBS[0], dict(SPLIT_JOBS[1], kind="check"), SPLIT_JOBS[2]],
             f"{here} job 'py-servers-execution' checks the inputs of 'py-servers', {refusal}"),
            ("a tests job on a format job", [SPLIT_JOBS[2], SPLIT_JOBS[0],
                                              dict(SPLIT_JOBS[1], checks_inputs_of="fmt-core")],
             f"{here} job 'py-servers-execution' checks the inputs of 'fmt-core', {refusal}"),
            ("a share of a share", [*SPLIT_JOBS, {"id": "py-servers-third", "kind": "tests", "command": "true",
                                                  "checks_inputs_of": "py-servers-execution",
                                                  "description": "Runs a third share."}],
             f"{here} job 'py-servers-third' checks the inputs of 'py-servers-execution', {refusal}"),
        )
        for name, jobs, expected in cases:
            with self.subTest(name):
                self.populate(jobs=jobs)
                self.assertIn(expected, [str(problem) for problem in self.problems()])

    def test_a_split_declares_the_job_the_scheduler_charges_its_shares_from(self) -> None:
        # The scheduler charges a share that never ran from the first job listed that runs a share of the same module
        # in as many shares; a split declared otherwise in the definitions alone
        # must be refused by the tree check every gate runs first (review 6, CH.Q).
        here = test_job_model.DEFINITIONS_FILE
        def share(job, part, module="test_servers", **fields):
            return dict(job, command=f"python3 -B scripts/checkpoint_unittest.py --pattern {module}.py --share {module}:{part}",
                        **fields)
        servers, execution, fmt = SPLIT_JOBS
        plain_execution = {key: value for key, value in execution.items() if key != "checks_inputs_of"}
        other = {"id": "py-other", "kind": "tests", "command": "true", "description": "Runs other tests."}
        later = (f"{here} job 'py-servers-execution' runs a share of test_servers in 2 and must check the inputs of "
                 "'py-servers', the first job listed that runs one, which the scheduler charges it from until it has run "
                 "(it names {})")
        cases = (
            ("a later share that checks no job's inputs", [share(servers, "1/2"), share(plain_execution, "2/2"), fmt],
             later.format("None")),
            ("a later share that checks another job's inputs",
             [other, share(servers, "1/2"), share(execution, "2/2", checks_inputs_of="py-other"), fmt],
             later.format("'py-other'")),
            ("a first share that checks another job's inputs",
             [other, share(servers, "1/2", checks_inputs_of="py-other"), share(execution, "2/2"), fmt],
             f"{here} job 'py-servers' is the first job listed that runs a share of test_servers in 2, so the others "
             "are split from it and it may check the inputs of no other job (it names 'py-other')"),
        )
        rule = ("runs a share of", "the first job listed that runs a share")
        for name, jobs, expected in cases:
            with self.subTest(name):
                self.populate(jobs=jobs)
                self.assertIn(expected, [str(problem) for problem in self.problems()])
        # Wrong variant: the split declared as the scheduler reads it passes, beside a split of another count and of
        # another module, each the first of its own.
        self.populate(jobs=[share(servers, "1/2"), share(execution, "2/2"), fmt,
                            share(dict(other, id="py-thirds"), "1/3"), share(dict(other, id="py-elsewhere"), "1/2", "test_other")])
        self.assertEqual([str(problem) for problem in self.problems() if any(words in str(problem) for words in rule)], [])


def pin(release: str) -> str:
    return f'[toolchain]\nchannel = "{release}"\nprofile = "minimal"\n'


class PinnedCompilerTests(RepositoryTestCase):
    """Each tree is keyed with the compiler its own `rust-toolchain.toml`
    pins, so moving the pin is what makes jobs pending, and nothing else
    about the host's toolchains is."""

    # What `rustup run <toolchain> rustc -vV` answers on this fixture host:
    # `stable` is the same compiler as the exact release 1.97.1, and 1.98.0
    # is not installed.
    COMPILERS = {
        "stable": "rustc 1.97.1\ncommit-hash: 8bab26f4f",
        "1.97.1": "rustc 1.97.1\ncommit-hash: 8bab26f4f",
        "1.99.0": "rustc 1.99.0\ncommit-hash: b940084d7",
    }

    def setUp(self) -> None:
        super().setUp()
        self.host_tools = self.tools()
        for release, identity in self.COMPILERS.items():
            self.host_tools.compiler(release, identity)

    def populate(self, release: str | None) -> str:
        files = dict(FILES)
        mappings = json.loads(json.dumps(MAPPINGS))
        mappings["tjm.json"]["rust-toolchain.toml"] = {"jobs": []}
        if release is not None:
            files["rust-toolchain.toml"] = pin(release)
        return self.repository.populate(files=files, mappings=mappings)

    def repin(self, text: str) -> str:
        self.repository.write("rust-toolchain.toml", text)
        return self.repository.commit()

    def test_pinning_the_compiler_a_tree_already_built_with_makes_nothing_pending(self) -> None:
        base = self.populate(None)
        head = self.repin(pin("1.97.1"))
        self.assertEqual(self.ids(self.plan(head, base)), [])

    def test_moving_the_pin_makes_every_job_pending_and_says_why(self) -> None:
        base = self.populate("1.97.1")
        head = self.repin(pin("1.99.0"))
        plan = self.plan(head, base)
        self.assertEqual(self.ids(plan), [job["id"] for job in JOBS])
        self.assertEqual(self.reasons(plan, "tests-core"),
                         ["the Rust release it is built and run with changed: 1.97.1 to 1.99.0"])

    def test_a_proof_made_with_the_new_compiler_still_stands(self) -> None:
        base = self.populate("1.97.1")
        head = self.repin(pin("1.99.0"))
        self.prove(head, "tests-core")
        self.assertIn("tests-core", self.plan(head, base).proven)

    def test_a_base_pinned_to_a_release_this_host_lacks_differs_from_every_installed_one(self) -> None:
        base = self.populate("1.98.0")
        head = self.repin(pin("1.97.1"))
        plan = self.plan(head, base)
        self.assertEqual(len(plan.pending), len(JOBS))
        self.assertEqual(self.reasons(plan, "tests-core"),
                         ["the Rust release it is built and run with changed: 1.98.0 to 1.97.1"])

    def test_a_base_with_an_unreadable_pin_refuses_the_plan(self) -> None:
        # A pin that names no exact release (`stable`) is no compiler SDScheduler can key a tree with, the base's
        # as well as the checkout's own; the plan says so rather than guessing a compiler for it.
        self.populate(None)
        broken = self.repin('[toolchain]\nchannel = "stable"\n')
        head = self.repin(pin("1.97.1"))
        with self.assertRaisesRegex(sds.SchedulerError, "Expected a pinned Rust release in rust-toolchain.toml"):
            self.plan(head, broken)

    def test_the_checkout_probe_reads_its_own_pin_and_refuses_one_it_cannot_use(self) -> None:
        head = self.populate("1.99.0")
        self.assertEqual({document["rustc"] for document in self.keyed(head).environments.values()},
                         {self.COMPILERS["1.99.0"]})
        head = self.repin('[toolchain]\nchannel = "nightly"\n')
        with self.assertRaisesRegex(sds.SchedulerError, "Expected a pinned Rust release"):
            self.keyed(head)
        head = self.repin(pin("1.98.0"))
        with self.assertRaisesRegex(sds.SchedulerError, "Could not read the Rust compiler identity for 1.98.0"
                                    r".* scripts/cargo\.sh install-toolchain in the SeedDesk checkout"):
            self.keyed(head)

    def test_the_compiler_identity_must_name_its_commit(self) -> None:
        head = self.populate("1.97.1")
        self.host_tools.compiler("1.97.1", "rustc 1.97.1\nbinary: rustc")
        with self.assertRaisesRegex(sds.SchedulerError, "Could not read the Rust compiler identity for 1.97.1"):
            self.keyed(head)
        self.host_tools.compiler("1.97.1", self.COMPILERS["1.97.1"])
        self.keyed(head)
        # The identity is read from `/`, never from the checkout, whose own settings could pick another compiler.
        self.assertEqual({(call[0], call[3]) for call in self.host_tools.rustup_calls()}, {("run 1.97.1 rustc -vV", "/")})

    def test_the_compiler_identity_and_job_keys_do_not_depend_on_the_selector(self) -> None:
        # SDScheduler runs only the system's rustup from its own compiled list: a
        # tree's `config/rustup-selector.json` chooses nothing it runs, and enters
        # no key.
        direct = self.keyed(self.populate("1.97.1"))
        planted_directory = temp_dir(self)
        marker = planted_directory / "ran"
        planted = planted_directory / "rustup"
        HostTools.executable(planted, f"#!/bin/sh\n: > {shlex.quote(os.fspath(marker))}\nexit 1\n")
        self.repository.write("config/rustup-selector.json", json.dumps(
            {"schema": 1, "candidates": [{"path": os.fspath(planted)}]}) + "\n")
        self.repository.write_files({"config/tjm.json": {**CONFIG_MAPPING, "rustup-selector.json": {"jobs": []}}})
        with_selector = self.keyed(self.repository.commit())
        self.assertFalse(marker.exists())
        self.assertEqual(with_selector.keys, direct.keys)
        self.assertEqual(self.host_tools.rustup_calls()[-1][0], "run 1.97.1 rustc -vV")

    def test_the_compiler_identity_ignores_a_sandbox_home(self) -> None:
        # An ordinary chat build sandbox covers HOME and binds only the
        # toolchain back; the probe must read the account's own toolchain
        # state when no protected manager store is declared.
        head = self.populate("1.97.1")
        self.host = {**{name: value for name, value in os.environ.items()
                        if name not in ("RUSTUP_HOME", "SEEDDESK_MERGE_TOOLCHAIN_ROOT")}, "HOME": "/sandbox/home"}
        self.keyed(head)
        account = pwd.getpwuid(os.getuid()).pw_dir
        self.assertEqual({call[1] for call in self.host_tools.rustup_calls()}, {f"{account}/.rustup"})

    def test_the_compiler_identity_keeps_the_protected_manager_store(self) -> None:
        head = self.populate("1.97.1")
        self.host = {**os.environ, "HOME": "/sandbox/home",
                     "SEEDDESK_MERGE_TOOLCHAIN_ROOT": "/protected/manager/compiler"}
        self.keyed(head)
        self.assertEqual({tuple(call[1:3]) for call in self.host_tools.rustup_calls()},
                         {("/protected/manager/compiler/rustup", "0")})
        # A protected compiler that is missing never sends the probe to another store.
        self.host_tools.rustup_log.unlink()
        self.host_tools.compiler("1.97.1", None)
        with self.assertRaises(sds.SchedulerError):
            self.keyed(head)
        self.assertEqual(self.host_tools.rustup_calls(), [
            ["run 1.97.1 rustc -vV", "/protected/manager/compiler/rustup", "0", "/"]])


class BaseTests(RepositoryTestCase):
    def test_a_checkout_that_declares_no_base_is_canonical(self) -> None:
        self.repository.populate()
        self.assertIsNone(gate_plan.resolve_base(self.repository.root, {}))

    def test_a_merge_manager_gate_compares_with_its_exact_base(self) -> None:
        base = self.repository.populate()
        self.repository.write("README.md", "next\n")
        self.repository.commit()
        environment = {gate_plan.GATE_BASE_ENVIRONMENT: base}
        self.assertEqual(gate_plan.resolve_base(self.repository.root, environment), base)
        with self.assertRaises(gate_plan.PendingError):
            gate_plan.resolve_base(self.repository.root, {
                **environment, gate_plan.RECORDED_BASE_ENVIRONMENT: base})

    def test_a_chat_compares_with_its_merge_base_with_the_base_branch(self) -> None:
        recorded = self.repository.populate()
        self.repository.git("checkout", "-q", "-b", "chat")
        self.repository.write("README.md", "chat work\n")
        self.repository.commit()
        self.repository.git("checkout", "-q", "main")
        self.repository.write("core/lib.rs", "fn core() { canonical(); }\n")
        canonical = self.repository.commit()
        self.repository.git("checkout", "-q", "chat")
        self.repository.git("merge", "-q", "--no-edit", "main")
        environment = {
            gate_plan.WORKTREE_ENVIRONMENT: os.fspath(self.repository.root),
            gate_plan.RECORDED_BASE_ENVIRONMENT: recorded,
            gate_plan.BASE_BRANCH_ENVIRONMENT: "main",
        }
        self.assertEqual(gate_plan.resolve_base(self.repository.root, environment), canonical)
        self.repository.git("branch", "-q", "-D", "main")
        self.assertEqual(gate_plan.resolve_base(self.repository.root, environment), recorded)

    def test_a_crisscross_history_compares_with_the_meeting_point_that_keeps_the_recorded_base(self) -> None:
        self.repository.populate()
        self.repository.write("README.md", "recorded\n")
        recorded = self.repository.commit("recorded")
        # A side line forked below the recorded base, newer than it, merged
        # into both the chat and its base branch: plain merge-base names it
        # although it lacks the recorded base the history kept.
        self.repository.git("checkout", "-q", "-b", "beside", "HEAD~1")
        self.repository.write("core/extra.rs", "fn extra() { beside(); }\n")
        self.repository.git("add", "-A")
        subprocess.run(
            ["git", "-C", os.fspath(self.repository.root), "commit", "-q", "-m", "beside"],
            check=True, capture_output=True,
            env={**os.environ, "GIT_AUTHOR_DATE": "2099-01-01T00:00:00+0000",
                 "GIT_COMMITTER_DATE": "2099-01-01T00:00:00+0000"},
        )
        beside = self.repository.git("rev-parse", "HEAD")
        self.repository.git("checkout", "-q", "-b", "chat", recorded)
        self.repository.write("core/lib.rs", "fn core() { chat(); }\n")
        self.repository.commit("chat work")
        self.repository.git("merge", "-q", "--no-edit", "beside")
        self.repository.git("checkout", "-q", "main")
        self.repository.git("merge", "-q", "--no-edit", "--no-ff", "beside")
        self.repository.git("checkout", "-q", "chat")
        self.assertEqual(self.repository.git("merge-base", "HEAD", "main"), beside)
        environment = {
            gate_plan.WORKTREE_ENVIRONMENT: os.fspath(self.repository.root),
            gate_plan.RECORDED_BASE_ENVIRONMENT: recorded,
            gate_plan.BASE_BRANCH_ENVIRONMENT: "main",
        }
        self.assertEqual(gate_plan.resolve_base(self.repository.root, environment), recorded)
        # A base branch that lost the recorded base, or never shared any
        # history with the chat, is still refused.
        orphan = self.repository.git("commit-tree", f"{recorded}^{{tree}}", "-m", "unrelated")
        self.repository.git("branch", "unrelated", orphan)
        for branch in ("beside", "unrelated"):
            with self.assertRaisesRegex(gate_plan.PendingError,
                                        f"current {branch} history no longer descends"):
                gate_plan.resolve_base(self.repository.root, {
                    **environment, gate_plan.BASE_BRANCH_ENVIRONMENT: branch})

    def test_a_chat_whose_recorded_base_was_rewritten_away_compares_with_its_base_branch(self) -> None:
        self.repository.populate()
        # The recorded base names a commit this repository never held: what
        # a chat prepared before a rewrite of the canonical history records.
        gone = "1" * 40
        self.repository.git("checkout", "-q", "-b", "chat")
        self.repository.write("README.md", "chat work\n")
        self.repository.commit()
        self.repository.git("checkout", "-q", "main")
        self.repository.write("core/lib.rs", "fn core() { canonical(); }\n")
        canonical = self.repository.commit()
        self.repository.git("checkout", "-q", "chat")
        self.repository.git("merge", "-q", "--no-edit", "main")
        environment = {
            gate_plan.WORKTREE_ENVIRONMENT: os.fspath(self.repository.root),
            gate_plan.RECORDED_BASE_ENVIRONMENT: gone,
            gate_plan.BASE_BRANCH_ENVIRONMENT: "main",
        }
        self.assertEqual(gate_plan.resolve_base(self.repository.root, environment), canonical)
        # With the base branch gone as well nothing is left to compare with,
        # and the refusal names the base rather than failing inside Git.
        self.repository.git("branch", "-q", "-D", "main")
        with self.assertRaisesRegex(gate_plan.PendingError, "recorded Mutator base '1+' names no commit"):
            gate_plan.resolve_base(self.repository.root, environment)

    def test_a_chat_declaration_that_cannot_be_honoured_is_refused(self) -> None:
        self.repository.populate()
        with self.assertRaises(gate_plan.PendingError):
            gate_plan.resolve_base(self.repository.root, {
                gate_plan.WORKTREE_ENVIRONMENT: os.fspath(self.repository.root)})
        with self.assertRaises(gate_plan.PendingError):
            gate_plan.resolve_base(self.repository.root, {
                gate_plan.WORKTREE_ENVIRONMENT: "/somewhere/else",
                gate_plan.RECORDED_BASE_ENVIRONMENT: "0" * 40})
        with self.assertRaisesRegex(gate_plan.PendingError, "recorded Mutator base '0+' names no commit"):
            gate_plan.resolve_base(self.repository.root, {
                gate_plan.WORKTREE_ENVIRONMENT: os.fspath(self.repository.root),
                gate_plan.RECORDED_BASE_ENVIRONMENT: "0" * 40})

    def linked_worktree(self, *options: str, commit: str | None = None) -> Path:
        linked = temp_dir(self) / "linked"
        self.repository.git("worktree", "add", "-q", *options, os.fspath(linked), *([commit] if commit else []))
        return linked

    @staticmethod
    def git_in(checkout: Path, *arguments: str) -> str:
        return _git(checkout, *arguments)

    def commit_in(self, checkout: Path, path: str, content: str) -> str:
        write_file(checkout / path, content)
        return commit_all(checkout, f"change {path}", allow_empty=False)

    def test_a_linked_worktree_compares_with_its_merge_base_with_the_primary_checkouts_branch(self) -> None:
        """A builder's linked worktree declares nothing: its gate compares
        HEAD with where it meets the branch the primary checkout stands on,
        found anew each time, as a chat's gate meets its base branch."""
        forked = self.repository.populate()
        linked = self.linked_worktree("-b", "work")
        self.commit_in(linked, "README.md", "work\n")
        self.assertEqual(gate_plan.resolve_base(linked, {}), forked)
        # Canonical moves on; the worktree's base stays where they meet.
        self.repository.write("core/lib.rs", "fn core() { canonical(); }\n")
        canonical = self.repository.commit()
        self.assertEqual(gate_plan.resolve_base(linked, {}), forked)
        self.git_in(linked, "merge", "-q", "--no-edit", "main")
        self.assertEqual(gate_plan.resolve_base(linked, {}), canonical)
        self.assertIsNone(gate_plan.resolve_base(self.repository.root, {}))

    def test_a_linked_worktree_follows_whatever_the_primary_checkout_stands_on(self) -> None:
        """No branch name is written down anywhere: the primary checkout's
        own HEAD says what canonical is, a branch or a detached commit."""
        forked = self.repository.populate()
        self.repository.git("checkout", "-q", "-b", "renamed")
        self.repository.write("core/lib.rs", "fn core() { renamed(); }\n")
        renamed = self.repository.commit()
        linked = self.linked_worktree("-b", "work", commit=forked)
        self.commit_in(linked, "README.md", "work\n")
        self.git_in(linked, "merge", "-q", "--no-edit", "renamed")
        self.assertEqual(gate_plan.resolve_base(linked, {}), renamed)
        self.repository.git("checkout", "-q", "--detach", forked)
        self.assertEqual(gate_plan.resolve_base(linked, {}), forked)

    def test_a_linked_worktree_with_nothing_of_its_own_gates_as_canonical_does(self) -> None:
        """A worktree standing on canonical's history (a pin of a canonical
        commit, a fresh worktree before its first commit) adds nothing to
        compare: like canonical, it has no base."""
        older = self.repository.populate()
        self.repository.write("README.md", "newer\n")
        self.repository.commit()
        for options, commit in ((("--detach",), None), (("--detach",), older), (("-b", "fresh"), None)):
            with self.subTest(options=options, commit=commit):
                self.assertIsNone(gate_plan.resolve_base(self.linked_worktree(*options, commit=commit), {}))

    def test_a_linked_worktree_sharing_no_history_with_canonical_is_refused(self) -> None:
        self.repository.populate()
        linked = self.linked_worktree("--detach")
        orphan = self.git_in(linked, "commit-tree", "HEAD^{tree}", "-m", "unrelated")
        self.git_in(linked, "checkout", "-q", "--detach", orphan)
        with self.assertRaisesRegex(gate_plan.PendingError, "shares no history with main"):
            gate_plan.resolve_base(linked, {})

    def test_a_declared_or_isolated_linked_worktree_infers_no_base(self) -> None:
        """Every caller that declares itself keeps its own rule: a chat its
        recorded base, the merge manager its exact base, and an isolated
        validation that declared neither is never handed a guessed one."""
        forked = self.repository.populate()
        linked = self.linked_worktree("-b", "work")
        head = self.commit_in(linked, "README.md", "work\n")
        self.assertIsNone(gate_plan.resolve_base(
            linked, {gate_plan.ISOLATED_VALIDATION_ENVIRONMENT: "1"}))
        self.assertEqual(gate_plan.resolve_base(
            linked, {gate_plan.GATE_BASE_ENVIRONMENT: forked}), forked)
        self.assertEqual(gate_plan.resolve_base(linked, {
            gate_plan.WORKTREE_ENVIRONMENT: os.fspath(linked),
            gate_plan.RECORDED_BASE_ENVIRONMENT: head}), head)


# What `make tree-check` also holds the jobs to: the VM registry its probe
# reads, and the two runners its rules read job commands for.
REGISTRY_STUB = """from enum import Enum
from types import SimpleNamespace


class Kind(Enum):
    ACCEPTANCE = "acceptance"


VM_SCENARIO_GRAPHS = {
    "desktop": SimpleNamespace(cases=(SimpleNamespace(case_id="core", kind=Kind.ACCEPTANCE, depends_on=()),)),
}
"""
# The runtime a VM job boots: one job builds every component, composes the
# release runtime and lays the fault executables over it.
COMMAND_JOBS = [
    {**job, "command": './scripts/release-builds.py --component root --component desktop --component renderer '
                       '--component mutator --component merge-manager --production-target-dir t '
                       '&& python3 -B scripts/xwayland_server.py '
                       "build --cache-directory c --output o && python3 -B scripts/runtime_components.py compose "
                       "&& python3 -B scripts/runtime_components.py compose-fault"}
    if job["id"] == "build-core"
    else {**job, "command": "./scripts/run-vm-layer.sh --mode desktop --case core"} if job["id"] == "vm-core"
    else job
    for job in JOBS
]
COMMAND_MAPPINGS = {
    **MAPPINGS,
    "tests/vm/vm_acceptance/tjm.json": {"__init__.py": {"jobs": []}, "registry.py": {"jobs": ["vm-core"]}},
}
COMMAND_FILES = {**FILES, "tests/vm/vm_acceptance/__init__.py": "", "tests/vm/vm_acceptance/registry.py": REGISTRY_STUB}


class CommandTests(RepositoryTestCase):
    """"check" runs as its own process; "pending" runs in-process via StandInSDScheduler over this
    test's own proof store and pool state, isolated from any enclosing gate declaration.
    """

    def setUp(self) -> None:
        super().setUp()
        directory = temp_dir(self)
        # The pending estimate reads the Test Worker Pool's measurements: from
        # a pool of this test's own, never the host's.
        self.environment = clean_environ(
            drop_prefixes=("SEEDDESK_", "SDSCHEDULER_"),
            extra={
                gate_plan.STORE_ENVIRONMENT: os.fspath(self.store),
                "SEEDDESK_VALIDATION_GATE_LOCK": os.fspath(directory / "pool.lock"),
                "SDSCHEDULER_STATE_DIR": os.fspath(directory / "sdscheduler-state"),
            },
        )
        # The keys a test reads itself are planned in the environment the command's own planning sees.
        self.host = self.environment

    def populate(self) -> str:

        return self.repository.populate(jobs=COMMAND_JOBS, mappings=COMMAND_MAPPINGS, files=COMMAND_FILES)

    def command(self, *arguments: str, **environment: str) -> subprocess.CompletedProcess:
        # `check` plans nothing and reaches no pool; its own admission grant keeps it so.
        return fixture_run(
            [sys.executable, "-B", os.fspath(ROOT / "scripts" / "test_jobs.py"), "--root", os.fspath(self.repository.root),
             *arguments],
            env={**self.environment, **environment}, capture_output=True, text=True, timeout=120, check=False,
        )

    def pending(self, *arguments: str, stdin: str | None = None, scheduler: StandInSDScheduler | None = None,
                **environment: str) -> subprocess.CompletedProcess:

        import test_jobs

        scheduler = scheduler or StandInSDScheduler()
        output, error = io.StringIO(), io.StringIO()
        standard_input = io.TextIOWrapper(io.BytesIO((stdin or "").encode("utf-8")), encoding="utf-8")
        argv = ["--root", os.fspath(self.repository.root), "pending", *arguments]
        with scheduler.install(), mock.patch.dict(os.environ, {**self.environment, **environment}, clear=True), \
                mock.patch.object(sys, "stdin", standard_input), contextlib.redirect_stdout(output), \
                contextlib.redirect_stderr(error):
            status = test_jobs.main(argv)
        return subprocess.CompletedProcess(argv, status, output.getvalue(), error.getvalue())

    def test_check_passes_a_complete_tree_and_names_every_problem(self) -> None:
        self.populate()
        passed = self.command("check")
        self.assertEqual(passed.returncode, 0, passed.stdout + passed.stderr)
        self.assertIn("6 jobs and the entries of 7 files are complete and consistent, and the jobs cover "
                      "every test the tree declares", passed.stdout)
        self.repository.write("core/new.rs", "fn new() {}\n")
        failed = self.command("check")
        self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
        self.assertIn("  - core/new.rs has no entry in core/tjm.json", failed.stdout)

    def test_check_refuses_a_build_named_for_an_app_no_manifest_declares(self) -> None:
        ghost = {"id": "build-app-ghost", "kind": "build", "command": "true", "skip_hashing": True, "description": "Builds ghost."}
        self.repository.populate(jobs=[*COMMAND_JOBS, ghost], mappings=COMMAND_MAPPINGS, files=COMMAND_FILES)
        message = "job 'build-app-ghost' is named as the payload build of app 'ghost'"
        failed = self.command("check", "--all")
        self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
        self.assertIn(message, failed.stdout)
        self.repository.write("apps/ghost/seeddesk-app.toml", 'id = "ghost"\n')
        self.assertNotIn(message, self.command("check", "--all").stdout)

    def test_check_refuses_a_write_that_publishes_its_file_in_place_anywhere_in_the_tree(self) -> None:
        # No job's mapping is involved: every gate runs this check first.
        self.populate()
        self.repository.write("core/fixture.py", 'open(path, "w").write(text)\n'  # atomic-write: exempt the in-place write this test expects the gate to refuse
                              'open(log, "a")\n'
                              'open(fifo, "w")  # atomic-write: exempt a FIFO\n')
        self.repository.write("core/stand_in.rs",
                              'const SCRIPT: &str = "#!/bin/sh\\nprintf \'%s\' \\"$1\\" > started\\n";\n'
                              'const SAFE: &str = "printf x > \\"$1.new\\" && mv -- \\"$1.new\\" \\"$1\\"";\n'
                              'const CHILD: &str = "import os; open(os.environ[\\"OUT\\"], \'w\').write(\'1\')";\n')
        failed = self.command("check", "--all")
        self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
        self.assertIn("  - core/fixture.py:1: open(..., 'w') — a Python write creates its file before filling it: "
                      "write it through scripts/atomic_file.py", failed.stdout)
        self.assertIn("  - core/stand_in.rs:1: > started (in `printf %s $1`) — a shell line creates its file before "
                      "filling it: write a sibling name and rename it over the target", failed.stdout)
        self.assertIn("  - core/stand_in.rs:3: open(..., 'w') (in a Python program) — a Python write creates its file "
                      "before filling it, in a program a literal carries too", failed.stdout)
        self.assertNotIn("core/fixture.py:2", failed.stdout)
        self.assertNotIn("core/fixture.py:3", failed.stdout)
        self.assertNotIn("core/stand_in.rs:2", failed.stdout)

    def test_check_holds_the_jobs_to_what_the_tree_declares(self) -> None:
        self.populate()
        self.repository.write("tests/vm/vm_acceptance/registry.py", REGISTRY_STUB.replace(
            'case_id="core"', 'case_id="other"'))
        failed = self.command("check")
        self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
        self.assertIn("  - job 'vm-core' selects VM case desktop/core, which the registry does not declare",
                      failed.stdout)
        self.assertIn("  - acceptance VM case desktop/other is selected by no VM job", failed.stdout)

    def test_check_lists_every_problem_only_when_asked(self) -> None:
        self.populate()
        for index in range(205):
            self.repository.write(f"many/file-{index:03}.txt", "x\n")
        truncated = self.command("check")
        self.assertEqual(truncated.returncode, 1, truncated.stderr)
        self.assertIn("Tree check: 205 problem(s) in the working tree:", truncated.stdout)
        self.assertEqual(truncated.stdout.count("\n  - many/"), 200)
        self.assertIn("  - ... and 5 more; scripts/test_jobs.py check --all lists every one", truncated.stdout)
        every = self.command("check", "--all")
        self.assertEqual(every.returncode, 1, every.stderr)
        self.assertEqual(every.stdout.count("\n  - many/"), 205)
        self.assertNotIn("more;", every.stdout)
        # A reader that stops early, as `| head` does, ends the report quietly.
        reader, writer = os.pipe()
        os.close(reader)
        try:
            closed = fixture_run(
                [sys.executable, "-B", os.fspath(ROOT / "scripts" / "test_jobs.py"),
                 "--root", os.fspath(self.repository.root), "check", "--all"],
                env=self.environment, stdout=writer, stderr=subprocess.PIPE, text=True, timeout=120, check=False,
            )
        finally:
            os.close(writer)
        self.assertEqual((closed.returncode, closed.stderr), (141, ""))

    def test_check_handles_a_closed_reader_only_discovered_when_flushing(self) -> None:
        self.populate()
        # Use a small successful report and an explicit buffer, independent of
        # Python's default buffering and version. A separate inherited receipt
        # proves check returned before the first flush discovers the closed pipe.
        program = '''import io, os, sys
sys.path.insert(0, sys.argv[1])
import test_jobs
original_stdout = sys.stdout
sys.stdout = io.TextIOWrapper(io.BufferedWriter(
    io.FileIO(original_stdout.fileno(), "wb", closefd=False), buffer_size=4096),
    encoding="utf-8", line_buffering=False, write_through=True)
original_check = test_jobs.check
def checked(*args, **kwargs):
    status = original_check(*args, **kwargs)
    os.write(int(sys.argv[3]), b"report returned")
    return status
test_jobs.check = checked
raise SystemExit(test_jobs.main(["--root", sys.argv[2], "check"]))
'''
        reader, writer = os.pipe()
        os.close(reader)
        try:
            with tempfile.TemporaryFile() as receipt:
                closed = subprocess.run(
                    [sys.executable, "-I", "-B", "-c", program, os.fspath(ROOT / "scripts"),
                     os.fspath(self.repository.root), str(receipt.fileno())],
                    env=self.environment, stdout=writer, stderr=subprocess.PIPE, text=True,
                    pass_fds=(receipt.fileno(),), timeout=120, check=False,
                )
                receipt.seek(0)
                self.assertEqual(receipt.read(), b"report returned")
        finally:
            os.close(writer)
        self.assertEqual((closed.returncode, closed.stderr), (141, ""))

    def test_check_narrows_its_report_to_the_problems_under_a_path(self) -> None:
        self.populate()
        self.repository.write("core/new.rs", "fn new() {}\n")
        self.repository.write("docs/guide.txt", "guide\n")
        mine = self.command("check", "--under", "./core/")
        self.assertEqual(mine.returncode, 1, mine.stderr)
        self.assertIn("Tree check: 1 problem(s) under core, of 2 in the working tree:\n"
                      "  - core/new.rs has no entry in core/tjm.json\n", mine.stdout)
        both = self.command("check", "--under", "core", "--under", "docs/guide.txt")
        self.assertIn("Tree check: 2 problem(s) under core, docs/guide.txt, of 2 in the working tree:", both.stdout)
        clean = self.command("check", "--under", "README.md")
        self.assertEqual(clean.returncode, 0, clean.stderr)
        self.assertEqual(clean.stdout,
                         "Tree check: no problem under README.md; 2 problem(s) lie elsewhere in the working tree.\n")
        # A prefix is a path: `cor` is not the start of `core/`, and no file is `cor`.
        unknown = self.command("check", "--under", "cor")
        self.assertEqual(unknown.returncode, 2)
        self.assertIn("Tree check: cor is no file or directory of the working tree.", unknown.stderr)

    def test_pending_keys_every_job_over_the_host_and_honours_a_proof(self) -> None:
        head = self.populate()
        keyed = self.keyed(head)
        self.prove(head, "tests-core", keyed=keyed)
        completed = self.pending("--format", "json")
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        report = json.loads(completed.stdout)
        self.assertEqual((report["head"], report["base"]), (head, None))
        self.assertEqual({item["id"]: item["key"] for item in report["pending"]},
                         {job: key for job, key in keyed.keys.items() if job != "tests-core"})

    def test_pending_says_why_each_job_runs_against_the_declared_base(self) -> None:
        base = self.populate()
        self.repository.write("core/extra.rs", "fn extra() { changed(); }\n")
        head = self.repository.commit()
        completed = self.pending(SEEDDESK_GATE_BASE_OID=base)
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertIn(f"Comparison: {base[:12]}..{head[:12]}", completed.stdout)
        self.assertIn("Pending jobs: 2 of 6", completed.stdout)
        self.assertIn("  1. build-core [build]\n       pulled in by tests-extra\n", completed.stdout)
        self.assertIn("  2. tests-extra [tests]\n       core/extra.rs changed\n", completed.stdout)

    def test_pending_estimates_the_bytes_written_from_each_jobs_last_measured_run(self) -> None:
        base = self.populate()
        self.repository.write("core/extra.rs", "fn extra() { changed(); }\n")
        self.repository.commit()
        sds_state = Path(self.environment["SDSCHEDULER_STATE_DIR"])
        unknown = self.pending(SEEDDESK_GATE_BASE_OID=base)
        self.assertIn("Estimated disk writes: unknown until 2 job(s) have had their writes measured",
                      unknown.stdout)
        history_dir = sds_state / "history" / "local"
        history_dir.mkdir(parents=True, exist_ok=True)
        for job_id, written in (("build-core", 3_000_000_000), ("tests-extra", 250_000_000)):
            atomic_file.write_text(
                history_dir / f"{job_id}.csv",
                "timestamp,cpu_avg,ram_peak_bytes,ram_avg_bytes,written_bytes,duration_s,exit_status\n"
                f"1000,1.0,1048576,524288,{written},10.0,0\n",
            )
        measured = self.pending(SEEDDESK_GATE_BASE_OID=base)
        self.assertIn("Estimated disk writes: about 3.2 GB\n", measured.stdout)
        document = json.loads(self.pending("--format", "json", SEEDDESK_GATE_BASE_OID=base).stdout)
        self.assertEqual((document["estimate_written_bytes"], document["unmeasured_writes"]),
                         (3_250_000_000, []))

    def test_gate_info_prints_the_assessment_and_the_pending_jobs_as_one_document(self) -> None:
        self.populate()
        assessment = '{"application_ids":{"omitted":0,"reported":[],"total":0},"scope":"full","schema_version":1}'
        merged = self.pending("--format", "json", "--extend-stdin", stdin=assessment + "\n")
        self.assertEqual(merged.returncode, 0, merged.stdout + merged.stderr)
        self.assertEqual(len(merged.stdout.splitlines()), 1)
        document = json.loads(merged.stdout)
        self.assertEqual({key: value for key, value in document.items() if key != "test_jobs"},
                         json.loads(assessment))
        self.assertEqual((document["test_jobs"]["jobs"], len(document["test_jobs"]["pending"])), (6, 6))
        # Nothing the assessment printed changes: its members keep their text.
        self.assertTrue(merged.stdout.startswith('{"application_ids":{"omitted":0,"reported":[],"total":0},'
                                                 '"schema_version":1,"scope":"full","test_jobs":{'))
        broken = self.pending("--format", "json", "--extend-stdin", stdin="Traceback (most recent")
        self.assertEqual(broken.returncode, 1)
        self.assertEqual(list(json.loads(broken.stdout)), ["test_jobs"])
        self.assertIn("the gate assessment printed no JSON object", broken.stderr)

    def scratch(self) -> Path:
        return temp_dir(self)

    @staticmethod
    def git_in(directory: Path, *arguments: str) -> str:
        return _git(directory, "-c", "user.name=Test Jobs", "-c", "user.email=tests@example.invalid", *arguments)

    def asset_repository(self, directory: Path, name: str, *, committed: bool = True) -> Path:

        repository = Repository(directory / "clones" / name)
        if committed:
            repository.write_files({"README.md": "an asset repository\n", "tjm.json": {"README.md": {"jobs": []}}})
            repository.commit("first")
        return repository.root

    @staticmethod
    def host_list(directory: Path, *repositories: tuple[str, Path, str]) -> str:

        return os.fspath(write_host_repositories(directory / "host-input.json", repositories))

    def test_gate_info_says_which_asset_repositories_it_composed_as_the_gate_does(self) -> None:
        base = self.populate()
        directory = self.scratch()
        clone = self.asset_repository(directory, "our-apps")
        commit = self.git_in(clone, "rev-parse", "HEAD")
        alone = self.pending(SEEDDESK_GATE_BASE_OID=base)
        self.assertEqual(alone.returncode, 0, alone.stdout + alone.stderr)
        self.assertIn("No list of asset repositories was handed to this command (SEEDDESK_APP_REPOSITORIES is not "
                      "set), so it composed SeedDesk alone.\n", alone.stdout)
        empty = self.pending(SEEDDESK_GATE_BASE_OID=base,
                             SEEDDESK_APP_REPOSITORIES=self.host_list(directory))
        self.assertIn("The host's list of asset repositories (SEEDDESK_APP_REPOSITORIES) names none, so this "
                      "composed SeedDesk alone.\n", empty.stdout)
        listed = self.host_list(directory, ("our-apps", clone, commit))
        named = self.pending(SEEDDESK_GATE_BASE_OID=base, SEEDDESK_APP_REPOSITORIES=listed)
        self.assertEqual(named.returncode, 0, named.stdout + named.stderr)
        line = (f"With the asset repositories the host named: our-apps at commit {commit[:12]} against its base "
                f"{commit[:12]}.")
        self.assertIn(f"Comparison: {base[:12]}..{base[:12]}\n{line}\n", named.stdout)
        document = json.loads(self.pending("--format", "json", SEEDDESK_GATE_BASE_OID=base,
                                           SEEDDESK_APP_REPOSITORIES=listed).stdout)
        self.assertEqual(document["app_repositories"], [line])

    def test_gate_info_names_an_opened_worktree_the_hosts_list_leaves_out(self) -> None:
        """Guards against make gate-info silently omitting a newly initialized asset repo absent
        from the host's list; workspace worktrees surface what was left out.
        """

        base = self.populate()
        directory = self.scratch()
        workspace = directory / "workspace"
        workspace.mkdir()
        blank = self.asset_repository(directory, "blank", committed=False)
        self.git_in(blank, "worktree", "add", "-q", "--orphan", "-b", "chat", os.fspath(workspace / "blank"))
        clone = self.asset_repository(directory, "our-apps")
        commit = self.git_in(clone, "rev-parse", "HEAD")
        opened = workspace / "our-apps"
        self.git_in(clone, "worktree", "add", "-q", "-b", "chat", os.fspath(opened))
        self.git_in(opened, "commit", "-q", "--allow-empty", "-m", "the chat's work")
        head = self.git_in(opened, "rev-parse", "HEAD")
        # Neither a worktree of SeedDesk's own repository nor a clone of its own
        # is a worktree the chat opened in an asset repository.
        self.repository.git("worktree", "add", "-q", "-b", "other", os.fspath(workspace / "seeddesk-other"))
        (workspace / "plain").mkdir()
        Repository(workspace / "plain")

        def told(listed: str, **environment: str) -> list[str]:
            completed = self.pending(SEEDDESK_GATE_BASE_OID=base, SEEDDESK_APP_REPOSITORIES=listed,
                                     **environment)
            self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
            return [line for line in completed.stdout.splitlines() if line.startswith("This chat's workspace")]

        in_workspace = {"SEEDDESK_MUTATOR_WORKSPACE": os.fspath(workspace)}
        no_commit = (f"This chat's workspace holds a worktree in the asset repository blank ({workspace / 'blank'}) "
                     "whose branch has no commit yet, which the host's list leaves out until its first commit: "
                     "nothing of it is in this answer.")
        self.assertEqual(told(self.host_list(directory), **in_workspace), [
            no_commit,
            f"This chat's workspace holds a worktree in the asset repository our-apps ({opened}) at {head[:12]}, "
            "which the host's list does not name: nothing of it is in this answer. The Mutator writes the list "
            "again moments after a worktree's commit moves, so ask again; make check names the worktree to its "
            "own gate either way.",
        ])
        self.assertEqual(told(self.host_list(directory, ("our-apps", clone, commit)), **in_workspace), [
            no_commit,
            f"This chat's workspace holds a worktree in the asset repository our-apps ({opened}), but the host's "
            f"list gives our-apps at {clone} instead: what this says about our-apps is about that checkout, not "
            "the chat's worktree.",
        ])
        self.assertEqual(told(self.host_list(directory, ("our-apps", opened, commit)), **in_workspace),
                         [no_commit])
        document = json.loads(self.pending(
            "--format", "json", SEEDDESK_GATE_BASE_OID=base,
            SEEDDESK_APP_REPOSITORIES=self.host_list(directory, ("our-apps", opened, commit)),
            **in_workspace).stdout)
        self.assertEqual(document["app_repositories"][1:], [no_commit])
        # Outside a chat's workspace there is nothing to compare the list with.
        self.assertEqual(told(self.host_list(directory)), [])

    def test_gate_info_compares_unopened_clones_with_the_coordinator_in_both_forms(self) -> None:
        base = self.populate()
        directory = self.scratch()
        workspace = directory / "workspace"
        workspace.mkdir()
        branch = "mutator/" + "a" * 32 + "/chat-1"
        self.repository.git("branch", branch, base)
        clone = self.asset_repository(directory, "our-apps")
        old = self.git_in(clone, "rev-parse", "HEAD")
        atomic_file.write_text(clone / "README.md", "coordinator's repair\n")
        self.git_in(clone, "commit", "-qam", "repair")
        newer = self.git_in(clone, "rev-parse", "HEAD")
        child = {
            "SEEDDESK_MUTATOR_WORKSPACE": os.fspath(workspace),
            "SEEDDESK_MUTATOR_WORKTREE": os.fspath(self.repository.root),
            "SEEDDESK_MUTATOR_BASE_OID": base,
            "SEEDDESK_MUTATOR_BASE_BRANCH": branch,
        }
        for selected, parent in ((old, newer), (newer, old), (old, old), (old, None)):
            with self.subTest(selected=selected, parent=parent):
                self.git_in(clone, "reset", "--hard", selected)
                if parent is None:
                    self.git_in(clone, "update-ref", "-d", f"refs/heads/{branch}")
                else:
                    self.git_in(clone, "update-ref", f"refs/heads/{branch}", parent)
                listed = self.host_list(directory, ("our-apps", clone, selected))
                environment = {**child, "SEEDDESK_APP_REPOSITORIES": listed}
                text = self.pending(**environment)
                result = self.pending("--format", "json", **environment)
                self.assertEqual(text.returncode, 0, text.stdout + text.stderr)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                document = json.loads(result.stdout)
                warnings = [line for line in document["app_repositories"] if line.startswith("Warning:")]
                if parent is not None and selected != parent:
                    self.assertEqual(len(warnings), 1)
                    warning = warnings[0]
                    self.assertIn(f"our-apps uses the clone at {selected}", warning)
                    self.assertIn(f"coordinator branch {branch} is at {parent}", warning)
                    self.assertIn('open_worktree(repository="our-apps")', warning)
                    self.assertLess(len(warning), 600)
                    self.assertIn(warning + "\n", text.stdout)
                else:
                    self.assertEqual(warnings, [])
                    self.assertNotIn("Warning:", text.stdout)
                self.assertIn(f"our-apps at commit {selected[:12]}", document["app_repositories"][0])
                self.assertEqual(document["pending"], [], "the warning changes no job selection")
                self.assertEqual(self.git_in(clone, "rev-parse", "HEAD"), selected)
                self.assertEqual(self.git_in(clone, "status", "--porcelain"), "")

        # An opened child worktree selects the parent's commit, even though
        # the clone's checked-out branch still stands at the older commit.
        self.git_in(clone, "update-ref", f"refs/heads/{branch}", newer)
        listed = self.host_list(directory, ("our-apps", clone, old))
        for overrides in ({"SEEDDESK_MUTATOR_BASE_BRANCH": "main"}, {"SEEDDESK_MUTATOR_WORKSPACE": ""}):
            result = self.pending(**{**child, **overrides}, SEEDDESK_APP_REPOSITORIES=listed)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn("Warning:", result.stdout, "only child workspace gates compare a coordinator")
        opened = workspace / "our-apps"
        self.git_in(clone, "worktree", "add", "-q", "--detach", os.fspath(opened), newer)
        result = self.pending("--format", "json", **child,
                              SEEDDESK_APP_REPOSITORIES=self.host_list(directory, ("our-apps", opened, newer)))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        document = json.loads(result.stdout)
        self.assertEqual(len(document["app_repositories"]), 1)
        self.assertIn(f"our-apps at commit {newer[:12]}", document["app_repositories"][0])

    def test_pending_explains_a_head_without_jobs_and_a_base_it_cannot_use(self) -> None:
        self.repository.write("README.md", "no jobs yet\n")
        self.repository.commit()
        empty = self.pending("--format", "json")
        self.assertEqual(empty.returncode, 0, empty.stdout + empty.stderr)
        self.assertEqual(json.loads(empty.stdout)["pending"], [])
        self.assertIn("HEAD defines no Test Jobs", json.loads(empty.stdout)["note"])
        refused = self.pending(SEEDDESK_GATE_BASE_OID="not-a-commit")
        self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
        self.assertIn("Pending jobs: unavailable: the merge-manager gate base 'not-a-commit' names no "
                      "commit in this repository", refused.stdout)


@contextlib.contextmanager
def without_host_repositories():
    """No list of asset repositories an enclosing gate was handed reaches a fixture checkout's own commands."""

    import app_location

    with mock.patch.dict(os.environ):
        os.environ.pop(app_location.HOST_REPOSITORIES_ENVIRONMENT, None)
        yield


class MakeJobSchedulerRefusalTests(unittest.TestCase):
    """Guards against make job leaking an uncaught remote-error traceback instead of one plain line
    on scheduler refusal or lost connection.
    """

    def ended_by(self, error):
        import test_jobs
        root = temp_dir(self)
        Repository(root).populate()
        with without_host_repositories(), mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                mock.patch.object(sds, "submit", side_effect=error), capture_streams() as (_out, output):
            status = test_jobs.job(root, "tests-core")
        return status, output.getvalue()

    def test_a_failed_jobs_kept_artifacts_come_back_bounded(self):
        import test_jobs
        sent = []

        def send(payload, **_kwargs):
            sent.append(dict(payload))
            return {"done": True, "path": payload.get("dest"), "omitted_files": 1, "omitted_bytes": 7,
                    "omitted": [{"path": "guest.qcow2", "size": 7}]}

        entry = {"id": "tests-core", "state": "failed", "runner": "server-1", "vm_artifacts": "/kept/a"}
        root = temp_dir(self).resolve()
        Repository(root).populate()
        with without_host_repositories(), patch_attrs(
            sds,
            inside_scheduler_job=lambda: False,
            submit=lambda *a, **kw: {"id": 9},
            follow_wait=lambda *a, **kw: sds.WaitOutcome(request_id=9, state="failed"),
            status=lambda *a, **kw: {"jobs": [entry]},
            read_failed_log_text=lambda *a, **kw: (None, ""),
            send_request=send,
        ), capture_streams() as (output, _err):
            self.assertEqual(test_jobs.job(root, "tests-core"), 1)
        self.assertEqual([payload["command"] for payload in sent], ["fetch-artifacts"])
        self.assertEqual(sent[0]["dest"], os.fspath(root / ".artifacts/vm-failures/req-9-tests-core"))
        self.assertEqual(sent[0]["max_bytes"], sds.EVIDENCE_FETCH_MAX_BYTES)
        self.assertIn("Left 1 larger file(s) of them, 7 bytes, on server-1: guest.qcow2", output.getvalue())

    def test_a_job_asked_to_stay_on_this_machine_is_submitted_so(self):
        import test_jobs
        for local_only in (False, True):
            submitted = []

            def submit(*_arguments, **keywords):
                submitted.append(keywords)
                raise sds.SchedulerError("asked")

            root = temp_dir(self)
            Repository(root).populate()
            arguments = ["--root", str(root), "job", "tests-core", *(["--local-only"] if local_only else [])]
            with without_host_repositories(), \
                    mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                    mock.patch.object(sds, "submit", side_effect=submit), capture_streams():
                self.assertEqual(test_jobs.main(arguments), 2)
            self.assertEqual([keywords["local_only"] for keywords in submitted], [local_only])

    def test_a_scheduler_refusal_ends_make_job_with_one_plain_line(self):
        status, output = self.ended_by(sds.SchedulerError("a fenced configuration needs a fresh authenticated configuration generation"))
        self.assertEqual(status, 2)
        self.assertEqual(output.splitlines(), [
            "make job: a fenced configuration needs a fresh authenticated configuration generation"])

    def test_a_lost_scheduler_connection_ends_make_job_with_one_plain_line(self):
        status, output = self.ended_by(sds.SchedulerUnavailable("the scheduler socket closed"))
        self.assertEqual(status, 2)
        self.assertEqual(output.splitlines(), [
            "make job: the scheduler socket closed"])

    def test_an_unreadable_source_checkout_ends_make_job_with_one_plain_line(self):
        import test_jobs
        checkout = temp_dir(self) / "missing"
        with capture_streams() as (_out, error):
            self.assertEqual(test_jobs.main(["--root", str(checkout), "job", "tests-core"]), 2)
            self.assertTrue(error.getvalue().strip())


class DiagnosticHostConditionTests(RepositoryTestCase):
    def test_cold_guest_pending_output_explains_preparation_without_a_host_refusal(self):
        import test_jobs
        self.repository.populate()
        reason = ('VM job keys are unknown until make check prepares authenticated pinned '
                  'fixture core databases from https://archive.fixture')
        scheduler = StandInSDScheduler()
        scheduler.with_host_facts(conditions={"vm-core": "guest unavailable: " + reason})
        # This checkout is canonical, independent of the chat running the test.
        environment = clean_environ(
            drop_prefixes=("SEEDDESK_", "SDSCHEDULER_"),
            extra={
                gate_plan.STORE_ENVIRONMENT: str(self.store),
                "SEEDDESK_VALIDATION_GATE_LOCK": str(temp_dir(self) / "pool.lock"),
            },
        )
        with scheduler.install(), mock.patch.dict(os.environ, environment, clear=True), \
             capture_streams() as (output, _err):
            status = test_jobs.pending(self.repository.root, 'text')
        self.assertEqual(status, 0, output.getvalue())
        self.assertIn('Guest planning: ' + reason, output.getvalue())
        self.assertIn('make check prepares the recipe prerequisites', output.getvalue())
        self.assertNotIn('SeedDesk host unusable:', output.getvalue())

    def test_reserved_host_status_holds_outside_any_admitted_job(self):
        """With no scheduler placement inherited, `test_jobs.job` enters the
        SDScheduler submission path; when placed inside a scheduler job, it
        runs directly and preserves exit status 78."""
        environment = {name: value for name, value in os.environ.items()
                       if name not in ("SEEDDESK_JOB_ID", "SEEDDESK_TEST_WORKER_CPUS", "SEEDDESK_SDSCHEDULER_PLACED")}
        with mock.patch.dict(os.environ, environment, clear=True):
            self.test_requested_job_and_build_dependency_keep_reserved_host_status()

    def test_requested_job_and_build_dependency_keep_reserved_host_status(self):
        import test_jobs
        import test_job_runner as runner
        if os.fspath(ROOT / "tests" / "vm") not in sys.path:
            sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
        from pool_host_stand_in import own_admission
        self.repository.populate()
        # A genuine grant of a pool of the test's own, as every admitted job has
        # one, wherever this test runs; it ends with this test's body.
        with tempfile.TemporaryDirectory() as grant, own_admission(Path(grant)) as admitted, \
                mock.patch.dict(os.environ, admitted(os.environ)), without_host_repositories():
            for identity in ("build-core", "tests-core"):
                with self.subTest(identity=identity):
                    result = runner.JobResult(identity, False, 78, 0, 1.0, self.repository.root / "records",
                                              "No KVM or disk space.")
                    output = io.StringIO()
                    with mock.patch.object(runner, "run_for_diagnosis", return_value=[result]), \
                            contextlib.redirect_stderr(output):
                        self.assertEqual(test_jobs.job(self.repository.root, "tests-core"), 78)
                    self.assertIn("SeedDesk host unusable:", output.getvalue())
                    self.assertIn(identity, output.getvalue())
            result = runner.JobResult("tests-core", False, 1, 1, 1.0, self.repository.root / "records",
                                      "Candidate failed.")
            with mock.patch.object(runner, "run_for_diagnosis", return_value=[result]):
                self.assertEqual(test_jobs.job(self.repository.root, "tests-core"), 1)


def _scan_outcomes(found: dict) -> dict:
    return {name: {path: (outcome.result, type(outcome.error).__name__ if outcome.error else None,
                          str(outcome.error) if outcome.error else None)
                   for path, outcome in outcomes.items()}
            for name, outcomes in found.items()}


def _length(path: str, data: bytes) -> tuple[str, int]:
    return path, len(data)


def _refuse_odd(path: str, data: bytes) -> int:
    if len(data) % 2:
        raise ValueError(f"{path} has an odd length")
    return len(data) // 2


class TreeScanTests(unittest.TestCase):

    CONTENTS = {f"dir/file-{index:02}.txt": b"x" * (index * 7 % 23) for index in range(40)}

    def rules(self) -> dict:
        import tree_scan
        paths = sorted(self.CONTENTS)
        return {"length": tree_scan.Rule(paths, _length),
                "odd": tree_scan.Rule(paths[::3], _refuse_odd)}

    def scanned(self, count: int, *, workers_first: bool = False) -> dict:
        import tree_scan
        with tree_scan.Scan(self.CONTENTS, self.rules(), count=count) as scan:
            pids = [pid for pid, _reader in scan.workers]
            self.assertEqual(len(pids), count - 1 if count > 1 else 0)
            if workers_first:
                # Every worker has left before this process takes a file: they read them all.
                for pid in pids:
                    os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
            found = scan.results()
        for pid in pids:
            with self.assertRaises(ChildProcessError):
                os.waitpid(pid, os.WNOHANG)
        return found

    def test_every_process_count_reads_the_same_outcomes(self) -> None:
        alone = self.scanned(1)
        self.assertEqual(set(alone["length"]), set(self.CONTENTS))
        self.assertEqual(set(alone["odd"]), set(sorted(self.CONTENTS)[::3]))
        self.assertEqual(alone["length"]["dir/file-03.txt"].value, ("dir/file-03.txt", 21))
        with self.assertRaisesRegex(ValueError, "dir/file-03.txt has an odd length"):
            alone["odd"]["dir/file-03.txt"].value
        for count, workers_first in ((2, True), (5, True), (8, False)):
            with self.subTest(count=count, workers_first=workers_first):
                self.assertEqual(_scan_outcomes(self.scanned(count, workers_first=workers_first)),
                                 _scan_outcomes(alone))

    def test_more_files_than_the_queue_holds_go_in_batches_of_neighbours(self) -> None:
        import tree_scan
        order = [f"f{index}" for index in range(10)]
        self.assertEqual(tree_scan._batches(order, 20), [[path] for path in order])
        self.assertEqual(tree_scan._batches(order, 3), [order[0:4], order[4:8], order[8:10]])
        alone = _scan_outcomes(self.scanned(1))
        with mock.patch.object(tree_scan, "_queue_entries", return_value=6):
            self.assertEqual(_scan_outcomes(self.scanned(4, workers_first=True)), alone)

    def test_a_costly_file_is_read_in_parts_and_every_rule_reads_every_file_once(self) -> None:
        # One file costs far more than the others (its size times its rules): it is read in parts, each by some
        # of its rules, so that it does not keep one process busy long after the rest are done.
        import tree_scan
        contents = {**self.CONTENTS, "dir/large.txt": b"x" * 4000}
        paths = sorted(contents)
        rules = {f"rule-{index}": tree_scan.Rule(paths, _length) for index in range(6)}
        rules["odd"] = tree_scan.Rule(paths[::3], _refuse_odd)
        units = tree_scan.Scan(contents, rules, count=4).units
        self.assertEqual(sorted((path, name) for path, names in units for name in names),
                         sorted((path, name) for name, rule in rules.items() for path in rule.paths))
        parts = [names for path, names in units if path == "dir/large.txt"]
        self.assertGreater(len(parts), 1, units)
        self.assertEqual(units[0][0], "dir/large.txt", "the costliest work is taken first")
        self.assertEqual(sorted(tree_scan.Scan(contents, rules, count=1).units),
                         sorted((path, tuple(name for name in rules if path in rules[name].paths)) for path in contents))
        with tree_scan.Scan(contents, rules, count=1) as scan:
            alone = scan.results()
        for count in (2, 4, 8):
            with self.subTest(count=count), tree_scan.Scan(contents, rules, count=count) as scan:
                found = scan.results()
                self.assertEqual(_scan_outcomes(found), _scan_outcomes(alone))
                # In the scan's own order, whichever process read which file or part.
                self.assertEqual({name: list(outcomes) for name, outcomes in found.items()},
                                 {name: list(outcomes) for name, outcomes in alone.items()})

    def test_a_worker_that_dies_fails_the_scan_and_every_worker_is_reaped(self) -> None:
        import tree_scan
        parent = os.getpid()

        def dies(path: str, data: bytes) -> int:
            if os.getpid() != parent:
                os._exit(3)
            return len(data)

        with tree_scan.Scan(self.CONTENTS, {"dies": tree_scan.Rule(sorted(self.CONTENTS), dies)}, count=3) as scan:
            pids = [pid for pid, _reader in scan.workers]
            for pid in pids:
                os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
            with self.assertRaisesRegex(tree_scan.WorkerFailed, "wait status 768"):
                scan.results()
        for pid in pids:
            with self.assertRaises(ChildProcessError):
                os.waitpid(pid, os.WNOHANG)

    def test_leaving_the_scan_early_ends_and_reaps_every_worker(self) -> None:
        import tree_scan
        with self.assertRaisesRegex(RuntimeError, "the check stopped"):
            with tree_scan.Scan(self.CONTENTS, self.rules(), count=4) as scan:
                pids = [pid for pid, _reader in scan.workers]
                raise RuntimeError("the check stopped")
        self.assertEqual(len(pids), 3)
        for pid in pids:
            with self.assertRaises(ChildProcessError):
                os.waitpid(pid, os.WNOHANG)

    def test_one_process_beside_another_thread(self) -> None:
        import threading
        import tree_scan
        release = threading.Event()
        thread = threading.Thread(target=release.wait)
        thread.start()
        try:
            self.assertEqual(tree_scan.processes(), 1)
        finally:
            release.set()
            thread.join()
        self.assertLessEqual(tree_scan.processes(), tree_scan.MAX_PROCESSES)


class PythonSourceTests(unittest.TestCase):
    """`python_source`: one parse of a text for every rule inside `shared()`."""

    def test_an_equal_text_shares_its_tree_only_inside_shared(self) -> None:
        import ast
        import python_source
        text = "import time\ndef f():\n    time.sleep(1)\n"
        copy = "".join(list(text))
        self.assertIsNot(python_source.parse(text), python_source.parse(text))
        with python_source.shared():
            tree = python_source.parse(text, filename="a.py")
            self.assertIs(python_source.parse(copy, filename="b.py"), tree)
            other = python_source.parse(text + "x = 1\n")
            self.assertIsNot(other, tree)
            self.assertEqual(ast.dump(other.body[0]), ast.dump(tree.body[0]))
            self.assertEqual(list(python_source.walk(other)), list(ast.walk(other)))
            self.assertIs(python_source.walk(other), python_source.walk(other))
            self.assertNotIsInstance(python_source.walk(tree), tuple)  # No longer the shared one.
        self.assertIsNone(python_source._last)
        self.assertIsNone(python_source._walked)

    def test_a_text_that_does_not_parse_is_refused_in_each_callers_words(self) -> None:
        import python_source
        with python_source.shared():
            for name in ("first.py", "second.py"):
                with self.assertRaises(SyntaxError) as raised:
                    python_source.parse("def broken(:\n", filename=name)
                self.assertEqual(raised.exception.filename, name)
            self.assertIsNone(python_source._last)

    def test_the_capability_audit_reads_bytes_as_python_does(self) -> None:
        import capability_source_check
        import python_source
        skipped = "def test_a(self):\n    self.skipTest('local')\n"
        for data, line in ((skipped.encode(), 2), (b"\xef\xbb\xbf" + skipped.encode(), 2),
                           (b"# -*- coding: latin-1 -*-\n" + skipped.encode() + b"S = '\xe9'\n", 3)):
            with self.subTest(data=data[:30]), python_source.shared():
                self.assertEqual(capability_source_check.python_findings("tests/test_a.py", data),
                                 [f"line {line}: local skipTest bypasses config/test-capabilities.json"])
        self.assertEqual(capability_source_check.python_findings("tests/test_a.py", b"S = '\xff'\n"), [])


class TreeProblemsTests(RepositoryTestCase):
    """`test_jobs.tree_problems` says what each rule, run alone in its order
    (`one_rule_after_another`, the check as it read the tree before), says."""

    PLANTED = {
        "core/fixture.py": 'open(path, "w").write(text)\n',  # atomic-write: exempt the in-place write this test plants
        "core/pause.py": "import time\n\n\ndef pause():\n    time.sleep(1)\n",  # sleep: exempt the pause this test plants
        "tests/test_waits.py": ("def wait(probe):\n    for _ in range(2000):\n"
                                "        if probe.closed():\n            break\n"),
        "tests/test_skip.py": "def test_a(self):\n    self.skipTest('local')\n",
        "core/ignored.rs": '#[test]\n#[ignore = "owned subprocess entry"]\nfn child() {}\n',
        "root/Cargo.toml": "[workspace]\n",
        "root/private.py": "pass\n",
        "scripts/tool.py": "import private\n",
        # A program the command-line rule lists as an existing reader, which reads nothing here: a finding the rule
        # makes of its files together (`stale_findings`).
        "scripts/flake_hunt.py": "pass\n",
        "config/test-capabilities.json": '{"schema": 1, "capabilities": {}, "skips": []}\n',
        "config/test-exclusions.json": '{"schema": 1, "rust_ignored": []}\n',
    }

    def snapshot(self):
        return test_job_model.read_snapshot(test_job_model.WorkingTree(self.repository.root))

    def test_every_rule_reports_what_it_reports_alone_whatever_the_processes(self) -> None:
        import test_jobs
        self.repository.populate(jobs=COMMAND_JOBS, mappings=COMMAND_MAPPINGS,
                                 files={**COMMAND_FILES, **self.PLANTED})
        snapshot = self.snapshot()
        expected = test_jobs.one_rule_after_another(self.repository.root, snapshot)
        for words in ("a Python write creates its file", "time.sleep", "for _ in range(2000):", "local skipTest",
                      "Rust #[ignore] entries differ", "Python import resolves only across the privilege boundary",
                      "scripts/flake_hunt.py::supervisor_alive"):
            self.assertTrue(any(words in problem for problem in expected), (words, expected))
        import tree_scan
        for processes, share in ((1, None), (3, None), (3, 10 ** 9)):
            # The last reads every file in parts: each of its rules on its own, by whichever process.
            with self.subTest(processes=processes, share=share), \
                    mock.patch.object(tree_scan, "PART_SHARE", share or getattr(tree_scan, "PART_SHARE", 1), create=True):
                self.assertEqual(test_jobs.tree_problems(self.repository.root, snapshot, processes=processes),
                                 expected)

    def test_what_a_rule_raises_is_raised_as_it_is_alone(self) -> None:
        import test_jobs
        self.repository.populate(jobs=COMMAND_JOBS, mappings=COMMAND_MAPPINGS,
                                 files={**COMMAND_FILES, **self.PLANTED, "scripts/broken.py": "def broken(:\n"})
        snapshot = self.snapshot()
        with self.assertRaises(SyntaxError) as alone:
            test_jobs.one_rule_after_another(self.repository.root, snapshot)
        for processes in (1, 3):
            with self.subTest(processes=processes), self.assertRaises(SyntaxError) as raised:
                test_jobs.tree_problems(self.repository.root, snapshot, processes=processes)
            self.assertEqual(str(raised.exception), str(alone.exception))

    def test_a_file_that_cannot_be_read_is_reported_by_the_step_that_meets_it_first(self) -> None:
        import test_jobs
        self.repository.populate(jobs=COMMAND_JOBS, mappings=COMMAND_MAPPINGS,
                                 files={**COMMAND_FILES, **self.PLANTED, "core/locked.sh": "true\n"})
        locked = self.repository.root / "core/locked.sh"
        locked.chmod(0)
        self.addCleanup(locked.chmod, 0o644)
        snapshot = self.snapshot()
        with self.assertRaises(test_job_model.ModelError) as alone:
            test_jobs.one_rule_after_another(self.repository.root, snapshot)
        self.assertIn("core/locked.sh", str(alone.exception))
        with self.assertRaises(test_job_model.ModelError) as raised:
            test_jobs.tree_problems(self.repository.root, snapshot, processes=3)
        self.assertEqual(str(raised.exception), str(alone.exception))
