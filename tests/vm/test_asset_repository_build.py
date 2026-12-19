"""
Tests `scripts/asset_repository_build.py` via real runner processes on the idle stand-in host with
isolated temp repos, pool, and proof store.
Payloads stamp and report their build identity slot; jobs append their name to a marks file to
distinguish executed jobs from proof-satisfied ones.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
TESTS = Path(__file__).resolve().parent
if os.fspath(TESTS) not in sys.path:
    sys.path.insert(0, os.fspath(TESTS))
import app_catalog  # noqa: E402
import app_location  # noqa: E402
import asset_repository_build  # noqa: E402
import component_store  # noqa: E402
from process_scope import cancellation_scope, descendant_scope, subreaper  # noqa: E402
import repo_test_support as support  # noqa: E402
import runtime_components  # noqa: E402
import gate_plan  # noqa: E402
from gate_plan import STORE_ENVIRONMENT  # noqa: E402
import test_job_gate  # noqa: E402
from pool_host_stand_in import (  # noqa: E402
    OfflineSDScheduler, StandInSDScheduler, fixture_host_requirements, held_jobs)
from test_test_job_gate import OUTER  # noqa: E402


GIT_ENVIRONMENT = {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@example.invalid",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@example.invalid",
}


def git(directory: Path, *arguments: str) -> str:
    return support.git(directory, *arguments, env={**os.environ, **GIT_ENVIRONMENT})


def commit(directory: Path, files: dict[str, str], message: str = "change") -> str:
    env = {**os.environ, **GIT_ENVIRONMENT}
    if not (directory / ".git").exists():
        support.init_git_repo(directory, user_name=None, user_email=None, env=env)
    support.write_files(directory, files)
    return support.commit_all(directory, message, allow_empty=True, env=env)


job = support.job_def


def record(name: str) -> str:
    return f'echo {name} >> "$MARKS/ran"'  # atomic-write: exempt appended by every run; ran() reads it after the build


#: Rust test payload reserving the build identity slot SeedDesk reads before launching; prints the
#: stamped identity unless a sandbox check escapes confinement, in which case it prints `escaped`.
PAYLOAD_SOURCE = """\
use std::sync::atomic::{AtomicU8, Ordering};

#[used]
#[link_section = ".seeddesk_build_id"]
static SLOT: [AtomicU8; 160] = slot();

const fn slot() -> [AtomicU8; 160] {
    const MARKER: &[u8] = b"SEEDDESK_BUILD_ID_SLOT_V1";
    let mut slot = [const { AtomicU8::new(0) }; 160];
    let mut index = 0;
    while index < MARKER.len() {
        slot[index] = AtomicU8::new(MARKER[index]);
        index += 1;
    }
    slot
}

const ABSENT: &[&str] = &[ABSENT_PATHS];
const CHECK_WORKING_DIRECTORY: bool = CHECK_CWD;

fn writable(directory: &std::path::Path) -> bool {
    let probe = directory.join(".seeddesk-fixture-probe");
    let created = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    if created {
        let _ = std::fs::remove_file(&probe);
    }
    created
}

fn main() {
    let escaped = ABSENT.iter().any(|path| std::path::Path::new(path).symlink_metadata().is_ok())
        || (CHECK_WORKING_DIRECTORY && std::env::current_dir().is_ok_and(|directory| writable(&directory)));
    if escaped {
        println!("escaped");
        return;
    }
    let field = SLOT[32..]
        .iter()
        .map(|byte| byte.load(Ordering::Relaxed))
        .take_while(|byte| *byte != 0)
        .collect::<Vec<u8>>();
    println!("{}", String::from_utf8_lossy(&field));
}
"""


def compile_payload(directory: Path, absent: tuple[Path, ...] = (), check_working_directory: bool = False) -> Path:

    import rust_toolchain

    source = directory / "payload.rs"
    support.write_file(source, PAYLOAD_SOURCE.replace(
        "ABSENT_PATHS", ", ".join(json.dumps(os.fspath(path)) for path in absent)).replace(
        "CHECK_CWD", "true" if check_working_directory else "false"))
    output = directory / "payload"
    subprocess.run([*rust_toolchain.rustup_command("run", rust_toolchain.checkout_toolchain(ROOT), "rustc"),
                    "--edition=2021", "-C", "opt-level=s", "-C", "strip=symbols", "-C", "panic=abort",
                    "-o", os.fspath(output), os.fspath(source)], check=True, cwd=directory)
    return output


_PAYLOAD_DIRECTORY = tempfile.TemporaryDirectory(prefix="asset-repository-build-payload-")


def fixture_payload() -> Path:

    program = Path(_PAYLOAD_DIRECTORY.name) / "payload"
    if not program.exists():
        compile_payload(Path(_PAYLOAD_DIRECTORY.name))
    return program


def payload(app: str, identity: str, program: str = "$FIXTURE_PAYLOAD") -> str:
    """A build that writes `app`'s payload where the app's catalog says its
    binary is: a copy of `program` with `identity` stamped into its build
    identity slot, as SeedDesk's app recipe stamps every payload."""

    executable = f"target/seeddesk-app-targets/{app}/release/{app}"
    stamp = ("import pathlib, sys; sys.path.insert(0, sys.argv[1]); import build_identity; "
             "build_identity.stamp_build_id(pathlib.Path(sys.argv[2]), sys.argv[3], remember=False)")
    return (f'mkdir -p "${{PWD}}/target/seeddesk-app-targets/{app}/release" && '
            f'cp -- "{program}" "{executable}.new" && '
            f"python3 -B -c '{stamp}' \"{os.fspath(SCRIPTS)}\" \"{executable}.new\" \"{identity}\" && "
            f'chmod +x "{executable}.new" && mv -- "{executable}.new" "{executable}"')


#: The build identity a repository's payload answers: its checked-out commit,
#: read through the link the runner makes before every job.
REPOSITORY_COMMIT = "$(git -C app-repositories/our-apps rev-parse HEAD)"

# SeedDesk's side: two jobs of its own, and the slots app jobs stand in: every
# app's checks before every app's builds, and its tests after them.
ROOT_DEFINITIONS = {
    "jobs": [job("app-catalog", "true"), job("tests-root", "true")],
    "groups": {"all": []},
    "hub_files": [],
    "app_job_slots": {"check-app-": "app-catalog", "osv-app-": "app-catalog", "clippy-app-": "app-catalog",
                      "build-app-": "tests-root", "build-rust-app-": "tests-root", "tests-app-": "tests-root",
                      "check-production-app-": "tests-root"},
    "app_facing_jobs": ["app-catalog"],
}


def app(identifier: str, jobs: list[dict]) -> dict[str, str]:

    return {
        f"{identifier}/seeddesk-app.toml": "\n".join([
            "schema = 1", f'id = "{identifier}"', f'title = "{identifier.title()}"',
            'description = "A fixture app."', "keywords = []", f'binary = "{identifier}"',
            "width = 400", "height = 300", ""]),
        f"{identifier}/Makefile": "",
        f"{identifier}/Cargo.toml": f'[package]\nname = "{identifier}"\nversion = "0.1.0"\n\n'
                                    f'[[bin]]\nname = "{identifier}"\npath = "main.rs"\n\n[workspace]\n',
        f"{identifier}/Cargo.lock": "",
        f"{identifier}/main.rs": "fn main() {}\n",
        f"{identifier}/TestJobDefinitions.json": json.dumps({"jobs": jobs}),
        f"{identifier}/tjm.json": json.dumps({
            name: {"jobs": [item["id"] for item in jobs]}
            for name in ("seeddesk-app.toml", "Makefile", "Cargo.toml", "Cargo.lock", "main.rs")}),
    }


def standard(identifier: str, *, check: str = "true", identity: str = REPOSITORY_COMMIT,
             build_after_check: bool = False) -> list[dict]:

    return [
        job(f"build-app-{identifier}", f"{payload(identifier, identity)} && {record(f'build-app-{identifier}')}",
            kind="build", skip_hashing=True,
            **({"depends_on": [f"check-app-{identifier}"]} if build_after_check else {})),
        job(f"check-app-{identifier}", f"{check} && {record(f'check-app-{identifier}')}"),
    ]


class BuildTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = support.temp_dir(self, prefix="asset-repository-build-")
        self.enterContext(subreaper())
        self.enterContext(descendant_scope())
        self.marks = self.directory / "marks"
        self.marks.mkdir()
        self.store_directory = self.directory / "store"
        self.seeddesk = self.directory / "seeddesk"
        self.seeddesk_commit = commit(self.seeddesk, {
            ".gitignore": "/.artifacts/\n/target/\n/app-repositories/\n",
            "TestJobDefinitions.json": json.dumps(ROOT_DEFINITIONS),
            "tjm.json": json.dumps({".gitignore": {"jobs": []}, "README": {"jobs": ["tests-root"]}}),
            "config/host-requirements.json": fixture_host_requirements(),
            "config/tjm.json": json.dumps({"host-requirements.json": {"jobs": []}}),
            "README": "",
        }, "seeddesk")
        self.checkout = self.directory / "repositories" / "our-apps"
        self.host_input = self.directory / "host.json"
        support.write_host_repositories(self.host_input, [("our-apps", self.checkout, None)])
        # Child jobs that commit use the same isolated identity and Git
        # configuration as the fixture's git() helper.
        support.enter_clean_environ(self, drop_names=OUTER, extra={
            **GIT_ENVIRONMENT,
            "MARKS": os.fspath(self.marks),
            STORE_ENVIRONMENT: os.fspath(self.store_directory),
            app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(self.host_input),
            "FIXTURE_PAYLOAD": os.fspath(fixture_payload()),
        })
        self.scheduler = StandInSDScheduler()
        self.enterContext(self.scheduler.install())
        self.addCleanup(self.scheduler.shutdown)

    def repository(self, files: dict[str, str]) -> str:
        return commit(self.checkout, files, "repository")

    def build(self, *, new_commit: bool = False) -> tuple[int, dict | None, list[str]]:
        lines: list[str] = []
        output = self.directory / "output"
        with cancellation_scope():
            status = asset_repository_build.build(self.seeddesk, "our-apps", output, say=lines.append,
                                                new_commit=new_commit)
        result_path = output / asset_repository_build.RESULT_NAME
        result = support.read_json(result_path) if result_path.exists() else None
        if result_path.exists():
            result_path.unlink()
        return status, result, lines

    def build_ok(self, *, new_commit: bool = False) -> tuple[dict, list[str]]:
        status, result, lines = self.build(new_commit=new_commit)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertIsNotNone(result)
        return result, lines

    def assert_submissions(
        self,
        priority: tuple[int, int],
        *,
        queue: str = "main",
        kind: str | None = None,
        attempt_prefix: str | None = None,
    ) -> None:
        self.assertEqual({tuple(sub["priority"]) for sub in self.scheduler.submissions}, {priority})
        self.assertEqual({sub["queue"] for sub in self.scheduler.submissions}, {queue})
        if kind is not None:
            self.assertEqual({sub["request_kind"] for sub in self.scheduler.submissions}, {kind})
        if attempt_prefix is not None:
            self.assertTrue(all(str(sub["attempt_id"]).startswith(attempt_prefix)
                                for sub in self.scheduler.submissions))

    def ran(self) -> list[str]:
        path = self.marks / "ran"
        ran = path.read_text().split() if path.exists() else []
        if path.exists():
            path.unlink()
        return sorted(ran)

    def key(self, job: str) -> str:

        return gate_plan.named_keys(self.seeddesk, {job}, head_tree=self.seeddesk_commit)[job]

    def first_build(self, commit: str) -> dict | None:
        reply = OfflineSDScheduler(self.store_directory).run(
            "proofs", "first-build", document={"repository": "our-apps", "commit": commit})
        return reply["record"] if reply.get("recorded") else None

    def proofs(self) -> list[str]:

        return held_jobs(self.store_directory)


class RepositoryBuildTests(BuildTestCase):
    def test_builder_submits_with_priority_and_isolates_per_app_failures(self):
        self.repository({**app("clock", standard("clock", build_after_check=True)),
                         **app("dial", standard("dial", check="false", build_after_check=True))})
        result, _lines = self.build_ok(new_commit=True)
        self.assert_submissions((0, 50), kind="app_build", attempt_prefix="asset-build:our-apps:")
        self.assertIn("executable", result["applications"]["clock"])
        self.assertIn("failed", result["applications"]["dial"])
        self.assertEqual(result["applications"]["dial"]["failed"]["message"], "check-app-dial did not pass")

    def test_a_payload_asked_its_identity_reaches_nothing_of_the_scheduler(self):
        import socket
        sds_dir = self.directory / "sdscheduler"
        sds_dir.mkdir(parents=True, exist_ok=True)
        sock_path = sds_dir / "socket"
        listener = socket.socket(socket.AF_UNIX)
        self.addCleanup(listener.close)
        listener.bind(os.fspath(sock_path))
        listener.listen()
        # The payload must say the sandbox held, in the one way the build
        # accepts: anything else is a wrong build identity.
        checking = compile_payload(Path(tempfile.mkdtemp(dir=self.directory)), (sock_path, self.marks), True)
        build = payload("clock", REPOSITORY_COMMIT, os.fspath(checking))
        self.repository(app("clock", [job("build-app-clock", build, kind="build", skip_hashing=True)]))
        result, _lines = self.build_ok()
        self.assertIn("executable", result["applications"]["clock"],
                      f"the payload reached the scheduler's public directory: {result['applications']['clock']}")

    def test_the_payload_store_asks_its_payloads_behind_the_same_launcher(self):
        import bounded_scheduler
        executable = support.write_script(self.directory / "payload", "#!/bin/sh\necho unconfined\n")
        self.assertEqual(runtime_components.probe(executable, "--identity"), b"unconfined\n")
        with bounded_scheduler.confined_payloads(("/bin/sh", "-c", "echo confined", "launcher")):
            self.assertEqual(runtime_components.probe(executable, "--identity"), b"confined\n")
        self.assertEqual(runtime_components.probe(executable, "--identity"), b"unconfined\n")

    def test_a_changed_clone_keeps_no_outputs_from_its_build(self) -> None:
        jobs = standard("clock", build_after_check=True)
        jobs[0]["command"] += "; git -C app-repositories/our-apps commit -q --allow-empty -m moved"
        self.repository(app("clock", jobs))
        outputs = self.directory / "component-outputs"
        with mock.patch.dict(os.environ, {component_store.STORE_ENVIRONMENT: os.fspath(outputs)}):
            result, lines = self.build_ok()
        self.assertIn("failed", result["applications"]["clock"], lines)
        self.assertEqual(self.proofs(), ["check-app-clock"], lines)
        self.assertFalse(list(outputs.glob("entries/*")))
        self.assertTrue((self.seeddesk / "target/seeddesk-app-targets/clock/release/clock").exists())
        self.assertTrue(any(f"checkout {self.checkout} changed while the gate ran" in line for line in lines), lines)
        self.assertTrue(any("no proof or outputs are kept" in line for line in lines), lines)
        self.assertEqual(result["applications"]["clock"]["failed"]["message"], "build-app-clock was not judged")
        self.assertFalse([line for line in lines if line.startswith("FAILED")], lines)
        detail = result["applications"]["clock"]["failed"]["detail"]
        self.assertIn("no proof or outputs are kept; the clone changed while it was built; "
                      "the next build uses its new revision", detail)
        self.assertNotIn("restore the clean committed revision", detail)
        self.assertFalse(any("restore the clean committed revision" in line for line in lines), lines)

    def test_an_edited_clone_keeps_no_proof_from_its_check(self) -> None:
        jobs = standard("clock", build_after_check=True)
        jobs[1]["command"] += "; printf '{}' > app-repositories/our-apps/clock/tjm.json"  # atomic-write: exempt deliberate mid-build fixture edit
        self.repository(app("clock", jobs))
        result, lines = self.build_ok()
        self.assertIn("failed", result["applications"]["clock"], lines)
        self.assertEqual(self.proofs(), [], lines)
        self.assertTrue(any(f"checkout {self.checkout} changed while the gate ran" in line for line in lines), lines)

    def test_every_app_is_built_at_the_clones_commit_and_catalogued_for_it(self) -> None:
        files = {**app("clock", standard("clock")), **app("dial", standard("dial"))}
        files["clock/seeddesk-app.toml"] += '\n[locales.de]\ntitle = "Zeitmesser"\nkeywords = ["Uhr"]\n'
        head = self.repository(files)
        result, lines = self.build_ok()
        self.assertEqual(result["repository"], "our-apps")
        self.assertEqual(result["commit"], head)
        self.assertEqual(result["seeddesk"], self.seeddesk_commit)
        self.assertNotIn("failed", result)
        self.assertEqual(set(result["applications"]), {"clock", "dial"})
        for identifier, outcome in result["applications"].items():
            executable = Path(outcome["executable"])
            self.assertEqual(executable, self.seeddesk / "target/seeddesk-app-targets" / identifier / "release"
                             / identifier)
            self.assertEqual(subprocess.run([executable, "--seeddesk-build-id"], capture_output=True, text=True,
                                            check=True).stdout.strip(), head)
        catalog = support.read_json(Path(result["catalog"]))
        self.assertEqual(catalog["schema"], app_catalog.CATALOG_SCHEMA_VERSION)
        self.assertEqual([entry.get("repository") for entry in catalog["applications"]], ["our-apps", "our-apps"])
        self.assertEqual(catalog["applications"][0]["locales"]["de"],
                         {"title": "Zeitmesser", "keywords": ["Uhr"]})
        self.assertEqual(catalog["build_id"], head)
        self.assertEqual([entry["id"] for entry in catalog["applications"]], ["clock", "dial"])
        self.assertEqual(self.ran(), ["build-app-clock", "build-app-dial", "check-app-clock", "check-app-dial"])
        # A pass is proven for every gate, a build's too: a gate starts that
        # build again only for a job that reads it or for its hand-over.
        self.assertEqual(self.proofs(), ["build-app-clock", "build-app-dial", "check-app-clock", "check-app-dial"])
        # SeedDesk's own jobs are not the builder's to run.
        self.assertNotIn("tests-root", " ".join(lines))

    def test_payload_identity_is_its_build_job_key_and_ignores_unrelated_seeddesk_changes(self) -> None:
        head = self.repository(app("clock", standard("clock")))
        result, _lines = self.build_ok()
        key = result["applications"]["clock"]["build_inputs"]
        self.assertEqual(key, self.key("build-app-clock"))
        self.seeddesk_commit = commit(self.seeddesk, {"README": "unrelated SeedDesk change"})
        result, _lines = self.build_ok()
        self.assertEqual(result["commit"], head)
        self.assertEqual(result["applications"]["clock"]["build_inputs"], key)
        jobs = standard("clock")
        jobs[0]["command"] += "; true"
        self.repository(app("clock", jobs))
        result, _lines = self.build_ok()
        self.assertNotEqual(result["applications"]["clock"]["build_inputs"], key)

    def test_a_rebuild_for_a_new_seeddesk_waits_in_the_pools_lowest_class_ahead_of_the_hunt(self) -> None:
        import sdscheduler_client as sds
        self.repository(app("clock", standard("clock")))
        _result, lines = self.build_ok()
        self.assert_submissions((sds.APP_TIER_MUTATOR, sds.TIER_APP_REBUILD),
                                kind="app_build", attempt_prefix="asset-build:our-apps:")
        self.assertIn("Only SeedDesk moved since the last installation", "\n".join(lines))
        self.assertGreater(sds.TIER_NORMAL, sds.TIER_APP_REBUILD)
        self.assertGreater(sds.TIER_APP_REBUILD, sds.TIER_FLAKE_HUNT)

    def test_a_build_of_a_new_commit_waits_with_the_merge_manager_ahead_of_its_validations(self) -> None:
        import sdscheduler_client as sds
        self.repository(app("clock", standard("clock")))
        result, lines = self.build_ok(new_commit=True)
        self.assertIn("executable", result["applications"]["clock"])
        self.assert_submissions((sds.APP_TIER_MUTATOR, sds.TIER_MERGE_MANAGER), kind="app_build")
        self.assertIn("Its commit is new since the last installation", "\n".join(lines))
        self.assertGreater(sds.TIER_HIGH_PRIORITY, sds.TIER_MERGE_MANAGER)
        self.assertGreater(sds.TIER_MERGE_MANAGER, sds.TIER_NORMAL)

    def test_the_builder_says_whether_the_commit_is_new_in_the_environment(self) -> None:
        for value, new_commit in ((None, False), ("0", False), ("1", True)):
            told = {} if value is None else {asset_repository_build.NEW_COMMIT_ENV: value}
            with self.subTest(value=value), mock.patch.dict(os.environ, told), \
                    mock.patch.object(asset_repository_build, "build", return_value=0) as build:
                self.assertEqual(asset_repository_build.main(
                    ["run", "--root", os.fspath(self.seeddesk), "--repository", "our-apps",
                     "--output", os.fspath(self.directory / "output")]), 0)
                build.assert_called_once_with(self.seeddesk.resolve(), "our-apps",
                                              (self.directory / "output").resolve(), new_commit=new_commit)

    def test_a_job_any_gate_proved_does_not_run_again_and_a_build_always_does(self) -> None:
        self.repository(app("clock", standard("clock")))
        self.build_ok()
        self.assertEqual(self.ran(), ["build-app-clock", "check-app-clock"])
        result, lines = self.build_ok()
        self.assertIn("executable", result["applications"]["clock"])
        self.assertEqual(self.ran(), ["build-app-clock"])
        self.assertIn("1 was proven by earlier gates", "\n".join(lines))

    def test_the_trace_names_the_apps_each_job_serves_and_the_jobs_an_earlier_gate_proved(self) -> None:
        self.repository({**app("clock", standard("clock")), **app("dial", standard("dial"))})
        self.build_ok()
        progress = self.directory / "progress"
        trace = support.write_file(progress / "events.jsonl", "")
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_PROGRESS_DIRECTORY": os.fspath(progress)}):
            self.build_ok()
        events = support.read_jsonl(trace)
        names = [event["event"] for event in events]
        self.assertEqual(names[0], "job_plan")
        planned = {event["job"]: event["reasons"] for event in events if event["event"] == "job_planned"}
        self.assertEqual(planned, {
            f"{kind}-app-{identifier}": [{"kind": "installation", "subject": identifier}]
            for kind in ("build", "check") for identifier in ("clock", "dial")})
        ended = {event["job"]: event["outcome"] for event in events if event["event"] == "job_finished"}
        self.assertEqual(ended, {"build-app-clock": "passed", "build-app-dial": "passed",
                                 "check-app-clock": "proven", "check-app-dial": "proven"})
        first_start = names.index("job_started")
        self.assertTrue(all(event["event"] != "job_planned" for event in events[first_start:]),
                        "every job is planned before any starts")
        self.assertEqual({event["job"] for event in events[:first_start] if event["event"] == "job_finished"},
                         {"check-app-clock", "check-app-dial"}, "a proven job ends as the build plans")
        self.assertEqual(sorted(event["job"] for event in events if event["event"] == "job_started"),
                         ["build-app-clock", "build-app-dial"])

    def test_a_failed_job_fails_its_own_app_and_the_others_build(self) -> None:
        self.repository({
            **app("clock", standard("clock", build_after_check=True)),
            **app("dial", standard("dial", check="echo the dial is wrong; false", build_after_check=True)),
        })
        result, lines = self.build_ok()
        self.assertIn("executable", result["applications"]["clock"])
        failed = result["applications"]["dial"]["failed"]
        self.assertEqual(failed["message"], "check-app-dial did not pass")
        self.assertIn("the dial is wrong", failed["detail"])
        self.assertEqual(self.ran(), ["build-app-clock", "check-app-clock"])
        catalog = support.read_json(Path(result["catalog"]))
        self.assertEqual([entry["id"] for entry in catalog["applications"]], ["clock"])
        self.assertIn("dial is not built: no further job of it starts, and the other apps' jobs go on",
                      "\n".join(lines))

    def test_a_whole_build_records_the_first_seeddesk_its_commit_built_against(self) -> None:
        # Chats' gates compare their own commit with it
        # (scripts/repository_compatibility.py); a later build against a newer
        # SeedDesk descends from it and records nothing more.
        head = self.repository(app("clock", standard("clock")))
        _result, lines = self.build_ok()
        self.assertEqual(self.first_build(head)["seeddesk"], self.seeddesk_commit, lines)
        self.assertTrue(any(f"Recorded SeedDesk {self.seeddesk_commit[:12]} as the first commit our-apps at "
                            f"{head[:12]} built against" in line for line in lines), lines)
        later = commit(self.seeddesk, {"README": "moved\n"}, "seeddesk moved")
        _result, lines = self.build_ok()
        self.assertNotEqual(later, self.seeddesk_commit)
        self.assertEqual(self.first_build(head)["seeddesk"], self.seeddesk_commit, lines)
        self.assertFalse(any("Recorded SeedDesk" in line for line in lines), lines)

    def test_a_build_that_left_an_app_unbuilt_records_no_first_build(self) -> None:
        head = self.repository({
            **app("clock", standard("clock")),
            **app("dial", standard("dial", check="false", build_after_check=True)),
        })
        result, _lines = self.build_ok()
        self.assertIn("failed", result["applications"]["dial"])
        self.assertIsNone(self.first_build(head))

    def test_a_clone_that_no_longer_stands_cleanly_at_the_built_commit_records_no_first_build(self) -> None:
        head = self.repository(app("clock", standard("clock")))
        moved = commit(self.checkout, {}, "moved")
        store = self.store_directory
        lines: list[str] = []
        asset_repository_build.record_first_build(store, self.seeddesk_commit, "our-apps", self.checkout, head,
                                                lines.append)
        self.assertIsNone(self.first_build(head))
        support.write_file(self.checkout / "clock/main.rs", "fn main() { }\n")
        asset_repository_build.record_first_build(store, self.seeddesk_commit, "our-apps", self.checkout, moved,
                                                lines.append)
        self.assertIsNone(self.first_build(moved))
        git(self.checkout, "checkout", "--", ".")
        asset_repository_build.record_first_build(store, self.seeddesk_commit, "our-apps", self.checkout, moved,
                                                lines.append)
        self.assertEqual(self.first_build(moved)["seeddesk"], self.seeddesk_commit, lines)

    def test_a_payload_that_answers_another_build_is_not_installed(self) -> None:
        self.repository(app("clock", standard("clock", identity="0" * 40)))
        result, _lines = self.build_ok()
        failed = result["applications"]["clock"]["failed"]
        self.assertEqual(failed["message"], "Its payload is not one SeedDesk can install")
        self.assertIn(f"carries build identity '{'0' * 40}' in its slot", failed["detail"])
        self.assertIsNone(result["catalog"])

    def test_a_payload_without_a_build_identity_slot_is_refused_without_running_it(self) -> None:
        executable = "target/seeddesk-app-targets/clock/release/clock"
        ran = self.directory / "payload-ran"
        build = (f'mkdir -p "${{PWD}}/target/seeddesk-app-targets/clock/release" && '
                 f"printf '#!/bin/sh\\n: > \"%s\"\\necho %s\\n' \"{ran}\" \"{REPOSITORY_COMMIT}\" "
                 f'> "{executable}.new" && chmod +x "{executable}.new" && mv -- "{executable}.new" "{executable}"')
        self.repository(app("clock", [job("build-app-clock", build, kind="build", skip_hashing=True)]))
        result, _lines = self.build_ok()
        failed = result["applications"]["clock"]["failed"]
        self.assertEqual(failed["message"], "Its payload is not one SeedDesk can install")
        self.assertIn("build identity slot cannot be read", failed["detail"])
        self.assertFalse(ran.exists(), "the slotless payload was run")
        self.assertIsNone(result["catalog"])

    def test_an_app_without_a_payload_build_is_named_as_not_built(self) -> None:
        self.repository({**app("clock", standard("clock")), **app("dial", standard("dial")[1:])})
        result, _lines = self.build_ok()
        self.assertIn("declares no build-app-dial job", result["applications"]["dial"]["failed"]["message"])
        self.assertIn("executable", result["applications"]["clock"])

    def test_an_app_whose_jobs_cannot_be_read_is_not_built_and_runs_nothing(self) -> None:
        self.repository({**app("clock", standard("clock")), **app("dial", standard("dial")),
                         "dial/TestJobDefinitions.json": "{"})
        result, _lines = self.build_ok()
        failed = result["applications"]["dial"]["failed"]
        self.assertEqual(failed["message"], "SeedDesk could not read its jobs")
        self.assertIn("app-repositories/our-apps/dial/TestJobDefinitions.json is not valid JSON", failed["detail"])
        self.assertIn("executable", result["applications"]["clock"])
        self.assertEqual(self.ran(), ["build-app-clock", "check-app-clock"])

    def test_a_repository_whose_own_files_cannot_be_read_is_not_built_at_all(self) -> None:
        head = self.repository({**app("clock", standard("clock")), "tjm.json": "{"})
        result, _lines = self.build_ok()
        self.assertEqual(result["commit"], head)
        self.assertEqual(result["failed"]["message"], "SeedDesk could not read its apps and their jobs.")
        self.assertIn("app-repositories/our-apps/tjm.json", result["failed"]["detail"])
        self.assertNotIn("applications", result)
        self.assertEqual(self.ran(), [])

    def test_a_clone_with_uncommitted_changes_is_not_built(self) -> None:
        self.repository(app("clock", standard("clock")))
        support.write_file(self.checkout / "clock/new.rs", "")
        result, _lines = self.build_ok()
        self.assertIn("changes nobody committed", result["failed"]["message"])
        self.assertEqual(self.ran(), [])

    def test_a_repository_the_host_input_does_not_name_is_refused_without_a_result(self) -> None:
        self.repository(app("clock", standard("clock")))
        support.write_host_repositories(self.host_input, [])
        status, result, lines = self.build()
        self.assertEqual(status, test_job_gate.ERROR_STATUS)
        self.assertIsNone(result)
        self.assertIn("does not name the repository our-apps", "\n".join(lines))
        # Why, handed over for the builder to keep: the log is overwritten.
        failure = support.read_json(self.directory / "output" / asset_repository_build.FAILURE_NAME)
        self.assertEqual(failure["schema"], asset_repository_build.FAILURE_SCHEMA)
        self.assertTrue(failure["reason"].startswith("The apps of our-apps could not be built: "), failure)
        self.assertIn("does not name the repository our-apps", failure["reason"])
        self.assertIn(failure["reason"], lines)

    def test_a_handed_over_reason_is_bounded_whole_characters(self) -> None:
        output = self.directory / "bounded"
        lines: list[str] = []
        asset_repository_build.hand_over_failure(output, "é" * asset_repository_build.FAILURE_REASON_BYTES,
                                                 say=lines.append)
        reason = support.read_json(output / asset_repository_build.FAILURE_NAME)["reason"]
        self.assertEqual(reason, "é" * (asset_repository_build.FAILURE_REASON_BYTES // 2))
        self.assertEqual(lines, [])

    def test_a_reason_that_cannot_be_handed_over_is_said_instead(self) -> None:
        blocked = support.write_file(self.directory / "blocked", "")
        lines: list[str] = []
        asset_repository_build.hand_over_failure(blocked / "output", "why", say=lines.append)
        self.assertEqual(len(lines), 1)
        self.assertIn("could not be handed over", lines[0])


# Subprocess helper mirroring `runtime_components.py reuse JOB || build` and keeping the same env
# keys as the in-process fixture.
# Builds a small ELF stamped with the repository commit in its build identity slot, which the
# startup probe reads without executing it.
PAYLOAD_HELPER = f"""\
import sys
from pathlib import Path
sys.path.insert(0, {os.fspath(SCRIPTS)!r})
sys.path.insert(0, {os.fspath(TESTS)!r})
import runtime_components
if sys.argv[1] == "reuse":
    raise SystemExit(runtime_components.main(["--root", ".", "reuse", sys.argv[2]]))
if sys.argv[1] == "deposit":
    raise SystemExit(runtime_components.main(["--root", ".", "deposit", "--if-built", sys.argv[2]]))
from test_runtime_components import elf_image
app = sys.argv[2]
head = runtime_components.checkout_state(Path("app-repositories/our-apps"))[0]
image = runtime_components.stamped(elf_image(app.encode()), head, app)
runtime_components.write_atomically(Path(f"target/seeddesk-app-targets/{{app}}/release/{{app}}"), image, 0o755)
"""


class AcceptedPairTests(BuildTestCase):
    """
    Tests accepted vs unaccepted `(SeedDesk, repository)` pairs using `app_job_template` (payload,
    test-bin, advisory, and three checks).
    Every job logs its name, and compiling steps also log `compile:<job>`.
    """

    def setUp(self) -> None:
        super().setUp()
        self.outputs = self.directory / "component-outputs"
        self.helper = support.write_file(self.directory / "payload.py", PAYLOAD_HELPER)
        self.enterContext(mock.patch.dict(os.environ, {component_store.STORE_ENVIRONMENT: os.fspath(self.outputs)}))
        self.enterContext(mock.patch.object(app_catalog, "validate_artifact_build_identity",
                                            side_effect=self.carried_identity))

    @staticmethod
    def carried_identity(root: Path, target: Path, app, expected: str) -> None:
        artifact = app_catalog.app_artifact(target, app)
        carried = runtime_components.carried_identity(artifact.read_bytes(), os.fspath(artifact))
        if carried != expected:
            raise app_catalog.CatalogError(f"{artifact} reported build identity {carried!r}, not {expected!r}")

    def template(self, identifier: str) -> list[dict]:
        payload_job = f"build-app-{identifier}"
        tests_build = f"build-rust-app-{identifier}"
        return [
            job(payload_job, f'{record(payload_job)} && (python3 -B "{self.helper}" reuse {payload_job} || '
                             f'({record(f"compile:{payload_job}")} && python3 -B "{self.helper}" build {identifier}))',
                kind="build", skip_hashing=True),
            job(tests_build, f"{record(tests_build)} && {record(f'compile:{tests_build}')}",
                kind="build", skip_hashing=True),
            job(f"osv-app-{identifier}", record(f"osv-app-{identifier}"), skip_hashing=True),
            job(f"check-app-{identifier}", record(f"check-app-{identifier}")),
            job(f"clippy-app-{identifier}", record(f"clippy-app-{identifier}")),
            job(f"tests-app-{identifier}", record(f"tests-app-{identifier}"), depends_on=[tests_build]),
        ]

    def built_when_needed(self, identifier: str) -> list[dict]:
        """`template`, its payload build declared as every real one is: built only where a pending job or a
        hand-over needs its payload, with a compile check of its inputs standing in for it, and keeping what it
        compiled in the runtime component store under the key SDScheduler handed its run."""

        jobs = self.template(identifier)
        jobs[0]["built_when_needed"] = True
        jobs[0]["command"] += f' && python3 -B "{self.helper}" deposit build-app-{identifier}'
        return [*jobs, job(f"check-production-app-{identifier}", record(f"check-production-app-{identifier}"),
                           checks_inputs_of=f"build-app-{identifier}")]

    def land(self, *, base: str | None = None) -> tuple[int, list[str]]:
        """
        Models Merge Manager landing validation: runs the job gate over the checkout and SeedDesk
        against SeedDesk's `base` (no repo base).
        Proves required jobs and deposits payloads in the component store.
        """

        lines: list[str] = []
        variables = {"SEEDDESK_GATE_BASE_OID": base} if base else {}
        with mock.patch.dict(os.environ, variables), cancellation_scope():
            status = test_job_gate.run(self.seeddesk, hand_over=None, full_repository=False, say=lines.append)
        self.ran()
        self.scheduler.submissions.clear()
        return status, lines

    def land_ok(self, *, base: str | None = None) -> list[str]:
        status, lines = self.land(base=base)
        self.assertEqual(status, 0, "\n".join(lines))
        return lines

    def seeddesk_moves(self) -> str:

        self.seeddesk_commit = commit(self.seeddesk, {"README": "moved on\n"}, "seeddesk moves")
        return self.seeddesk_commit

    def entries(self) -> list[str]:
        directory = self.outputs / component_store.ENTRIES
        return sorted(os.listdir(directory)) if directory.is_dir() else []

    def accepted(self, seeddesk: str, commit: str, apps: tuple[str, ...] = ("clock", "dial")) -> set[str]:

        return set(OfflineSDScheduler(self.store_directory).run("proofs", "acceptance", document={
            "seeddesk": seeddesk, "repository": "our-apps", "commit": commit, "apps": list(apps)})["accepted_apps"])

    def forget_acceptance(self, seeddesk: str, commit: str, app: str) -> None:
        """Drop the one line of `proofs.txt` saying a gate accepted `app`: the line a store holding nothing else
        gains when it records that acceptance alone."""

        scratch = self.directory / "scratch-store"
        OfflineSDScheduler(scratch).run("proofs", "accept-repository", document={
            "seeddesk": seeddesk, "repository": "our-apps", "commit": commit, "apps": [app]})
        [line] = (scratch / "proofs.txt").read_text().splitlines()
        proofs = self.store_directory / "proofs.txt"
        kept = [held for held in proofs.read_text().splitlines() if held != line]
        support.write_file(proofs, "".join(f"{held}\n" for held in kept))

    def assert_installable(self, result: dict, head: str, apps: set[str]) -> None:
        self.assertEqual(set(result["applications"]), apps)
        for identifier, outcome in result["applications"].items():
            executable = Path(outcome["executable"])
            self.assertEqual(executable, self.seeddesk / "target/seeddesk-app-targets" / identifier / "release"
                             / identifier)
            self.assertEqual(runtime_components.carried_identity(executable.read_bytes(), identifier), head,
                             "the installed payload reports the clone's commit as its build")
        catalog = support.read_json(Path(result["catalog"]))
        self.assertEqual(catalog["build_id"], head)
        self.assertEqual([entry["id"] for entry in catalog["applications"]], sorted(apps))

    def test_a_pair_a_gate_accepted_is_installed_without_compiling_or_testing_again(self) -> None:
        head = self.repository({**app("clock", self.template("clock")), **app("dial", self.template("dial"))})
        base = self.seeddesk_commit
        landed = self.seeddesk_moves()
        lines = self.land_ok(base=base)
        self.assertEqual(self.accepted(landed, head), {"clock", "dial"}, "the accepting gate records each app")
        self.assertIn(f"Recorded that this gate accepted our-apps at {head[:12]} with this commit", "\n".join(lines))
        self.assertEqual(len(self.entries()), 2, "the gate keeps both payloads for every checkout")
        proofs = self.proofs()

        result, lines = self.build_ok()
        self.assertEqual(self.ran(), [], "no job of an accepted pair runs again, and nothing compiles")
        self.assertEqual(self.scheduler.submissions, [], "nothing waits in the Test Worker Pool")
        self.assert_installable(result, head, {"clock", "dial"})
        self.assertEqual(self.proofs(), proofs)
        self.assertIn(f"A gate accepted clock and dial of our-apps at {head[:12]} with SeedDesk {landed[:12]}",
                      "\n".join(lines))

    def test_a_landings_gate_keeps_the_changed_apps_payloads_under_the_keys_the_builder_takes(self) -> None:
        # The merge manager's gate sees the repository in its own integration
        # worktree, compared with the clone's base, beside another configured
        # repository; the builder later sees the clone alone, without a base.
        base_commit = self.repository({**app("clock", self.built_when_needed("clock")),
                                       **app("dial", self.built_when_needed("dial"))})
        head = self.repository({"clock/main.rs": "fn main() { let _ = 1; }\n",
                                "dial/main.rs": "fn main() { let _ = 2; }\n"})
        integration = self.directory / "merge-manager" / "app-repositories" / "our-apps"
        git(self.checkout, "worktree", "add", "-q", "--detach", os.fspath(integration), head)
        other = self.directory / "repositories" / "other-apps"
        commit(other, {"README": "nothing to build\n"}, "other")
        validated = support.write_host_repositories(self.directory / "validation-host.json", [
            ("our-apps", integration, base_commit),
            ("other-apps", other, git(other, "rev-parse", "HEAD")),
        ])
        lines: list[str] = []
        with mock.patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(validated)}), \
                cancellation_scope():
            # Only clock is named: dial's payload is left for the builder, as
            # every repository app's was before landings' gates kept theirs.
            status = test_job_gate.run(self.seeddesk, hand_over="runtime", full_repository=False,
                                       repository_apps=("clock",), say=lines.append)
        self.assertEqual(status, 0, "\n".join(lines))
        ran = self.ran()
        self.assertIn("check-production-app-clock", ran, "the gate checks the payload's inputs")
        self.assertEqual([item for item in ran if item.startswith(("build-app-", "compile:build-app-"))],
                         ["build-app-clock", "compile:build-app-clock"],
                         "the hand-over builds clock's payload once, and no job of the gate builds dial's")
        self.assertIn("Every pending job passed. Building the asset repositories' apps this gate hands over beside "
                      "its runtime: build-app-clock.", lines)
        self.assertTrue(self.accepted(self.seeddesk_commit, head), "the landing's gate records its acceptance")
        self.assertEqual(self.entries(), [self.key("build-app-clock")],
                         "the payload is kept under the key the builder computes for the same SeedDesk and clone "
                         "commits")
        self.scheduler.submissions.clear()

        result, lines = self.build_ok(new_commit=True)
        self.assertEqual(self.ran(), ["build-app-dial", "compile:build-app-dial"],
                         "clock is installed from the store; only dial, which no gate built, compiles")
        self.assertEqual([sub["jobs"] for sub in self.scheduler.submissions], [["build-app-dial"]])
        self.assertIn("clock's payload is the one a gate built for its key "
                      f"{self.key('build-app-clock')[:12]}, taken from the runtime component store.", lines)
        self.assert_installable(result, head, {"clock", "dial"})

    def test_a_pair_no_gate_accepted_still_builds_and_checks_what_no_gate_proved(self) -> None:
        head = self.repository(app("clock", self.template("clock")))
        self.land_ok()
        # Canonical moved by a commit no gate accepted with the clone: the
        # pair is new, so the builder runs every job no proof stands for, as
        # it always has, in the pool's lowest class.
        self.seeddesk_moves()
        result, lines = self.build_ok()
        self.assertEqual(self.ran(), ["build-app-clock", "build-rust-app-clock", "compile:build-rust-app-clock",
                                      "osv-app-clock"])
        self.assert_submissions((0, -50))
        self.assert_installable(result, head, {"clock"})
        self.assertNotIn("A gate accepted", "\n".join(lines))

    def test_a_clone_commit_no_gate_accepted_is_built_and_checked(self) -> None:
        self.repository(app("clock", self.template("clock")))
        self.land_ok()
        head = self.repository({"clock/main.rs": "fn main() { let _ = 1; }\n"})
        result, _lines = self.build_ok()
        self.assertEqual(self.ran(), ["build-app-clock", "build-rust-app-clock", "check-app-clock", "clippy-app-clock",
                                      "compile:build-app-clock", "compile:build-rust-app-clock", "osv-app-clock",
                                      "tests-app-clock"])
        self.assert_installable(result, head, {"clock"})

    def test_an_accepted_payload_the_store_no_longer_keeps_is_built_without_its_checks(self) -> None:
        head = self.repository({**app("clock", self.template("clock")), **app("dial", self.template("dial"))})
        self.land_ok()
        clock = self.key("build-app-clock")
        shutil.rmtree(self.outputs / component_store.ENTRIES / clock)
        result, _lines = self.build_ok()
        self.assertEqual(self.ran(), ["build-app-clock", "compile:build-app-clock"],
                         "only the missing payload is built, and none of the accepted pair's checks runs")
        self.assert_submissions((0, -50))
        self.assert_installable(result, head, {"clock", "dial"})

    def test_acceptance_lines_skip_exactly_the_apps_they_name(self) -> None:
        # SDScheduler records an acceptance as one line per app in its
        # proofs.txt. Without clock's line, the builder takes dial as the gate
        # built it and runs every job of clock no proof stands for.
        head = self.repository({**app("clock", self.template("clock")), **app("dial", self.template("dial"))})
        self.land_ok()
        self.assertEqual(self.accepted(self.seeddesk_commit, head), {"clock", "dial"})
        self.forget_acceptance(self.seeddesk_commit, head, "clock")
        self.assertEqual(self.accepted(self.seeddesk_commit, head), {"dial"})

        result, lines = self.build_ok()
        self.assertEqual(self.ran(), ["build-app-clock", "build-rust-app-clock", "compile:build-rust-app-clock",
                                      "osv-app-clock"], "clock runs every job no proof stands for, and dial none")
        self.assertIn(f"A gate accepted dial of our-apps at {head[:12]} with SeedDesk {self.seeddesk_commit[:12]}: "
                      "none of the jobs of an app it accepted runs again, and each one's payload is the one that "
                      "gate built.", lines)
        self.assertIn("That gate did not accept clock, whose jobs run.", lines)
        self.assert_installable(result, head, {"clock", "dial"})

    def test_a_gate_without_the_admin_socket_declares_what_it_accepted_for_the_host(self) -> None:
        # Inside the Merge Manager's sandbox the admin socket is hidden: the gate declares the pairs it accepted
        # beside its summary, in the form the manager reads, and the manager records them from the host.
        head = self.repository({**app("clock", self.template("clock")), **app("dial", self.template("dial"))})
        attempt = "f" * 40 + "-3"
        declaration = (self.seeddesk / ".artifacts/gate-progress" / attempt
                       / test_job_gate.ACCEPTED_REPOSITORIES_FILE)
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_PROGRESS_ATTEMPT": attempt}), \
                mock.patch.object(test_job_gate.sds, "existing_admin_socket", return_value=None):
            self.land_ok()
            document = json.loads(declaration.read_text(encoding="utf-8"))
            self.assertEqual(document, {
                "version": 1, "seeddesk": self.seeddesk_commit,
                "repositories": [{"name": "our-apps", "commit": head, "apps": ["clock", "dial"]}],
            })
            self.assertEqual(self.accepted(self.seeddesk_commit, head), set(), "nothing is recorded inside the gate")
            example = json.loads((ROOT / "crates/seeddesk-merge-manager/src/tests/accepted_repositories_example.json")
                                 .read_text(encoding="utf-8"))

            def keys(value: object) -> object:
                if isinstance(value, dict):
                    return {key: keys(item) for key, item in value.items()}
                if isinstance(value, list) and value and isinstance(value[0], dict):
                    return [keys(value[0])]
                return None

            self.assertEqual(keys(document), keys(example), "the manager's reader and the gate share one form")
            self.assertEqual(document["version"], example["version"])

            moved = []
            test_job_gate.record_accepted_repositories(
                self.seeddesk_commit,
                {"our-apps": test_job_gate.GatedRepository(self.checkout, "0" * 40, ("clock",))}, moved.append,
                root=self.seeddesk)
        self.assertEqual(json.loads(declaration.read_text(encoding="utf-8"))["repositories"], [],
                         "a repository that moved before recording is left out")
        self.assertEqual(moved, ["The asset repository our-apps moved while this gate ran, so no acceptance of it "
                                 "is recorded."])

    def test_only_a_gate_that_accepted_a_clean_repository_records_it(self) -> None:
        self.repository(app("clock", self.template("clock")))
        failing = self.template("clock")
        failing[4]["command"] = "echo clippy says no; false"
        head = self.repository(app("clock", failing))
        status, lines = self.land()
        self.assertEqual(status, test_job_gate.FAILURE_STATUS, "\n".join(lines))
        self.assertEqual(self.accepted(self.seeddesk_commit, head), set(), "a gate that failed accepted nothing")

        head = self.repository(app("clock", self.template("clock")))
        support.write_file(self.checkout / "clock/main.rs", "fn main() { let _ = 2; }\n")
        self.land_ok()
        self.assertEqual(self.accepted(self.seeddesk_commit, head), set(),
                         "a repository with uncommitted changes was gated as no commit")

        moved = []
        test_job_gate.record_accepted_repositories(
            self.seeddesk_commit,
            {"our-apps": test_job_gate.GatedRepository(self.checkout, "0" * 40, ("clock",))}, moved.append)
        self.assertEqual(self.accepted(self.seeddesk_commit, "0" * 40), set())
        self.assertEqual(moved, ["The asset repository our-apps moved while this gate ran, so no acceptance of it "
                                 "is recorded."])
