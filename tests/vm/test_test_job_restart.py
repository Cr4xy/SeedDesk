"""Verifies mid-gate Git merge reloads gate code without losing proofs or preflight using real
check.sh/test-all.sh/planner/worker/proof store (doubled host checks, artifact freezing, and broker;
no VM).
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import signal
import shutil
import subprocess
import sys
import textwrap
import threading
import unittest

from gate_script_fixture import copy_gate_scripts
from pool_host_stand_in import PROVEN_JOBS, SDSCHEDULER_PROGRAM_ENVIRONMENT, sdscheduler_program
import test_test_job_gate as fixtures
import atomic_file
import gate_machinery
import directory_watch
import test_job_gate

git = fixtures.git


DRIVER = textwrap.dedent('''\
    import json, os, sys
    from pathlib import Path
    from pool_host_stand_in import StandInSDScheduler

    def preflight(name):
        directory = Path("target/fixture")
        directory.mkdir(parents=True, exist_ok=True)
        with (directory / "preflights").open("a") as stream:
            stream.write(name + "\\n")  # atomic-write: exempt read after the fixture command exits
        if name == "flake":
            with (directory / "flake-calls").open("a") as stream:
                stream.write(json.dumps({"arguments": sys.argv[1:],
                    "attempt": os.environ.get("SEEDDESK_FLAKE_ATTEMPT"),
                    "kind": os.environ.get("SEEDDESK_SDSCHEDULER_REQUEST_KIND"),
                    "progress": os.environ.get("SEEDDESK_GATE_PROGRESS_ATTEMPT")}) + "\\n")
                # atomic-write: exempt read after the fixture command exits
            if Path("merge-owes-flake-runs").exists() and sys.argv[1:2] == ["ensure"]:
                print("Fixture Flake Gate: five passing runs of the merged content", flush=True)
                with (directory / "preflights").open("a") as stream:
                    stream.write("flake-runs\\n")  # atomic-write: exempt read after the fixture command exits
        if name == "flake" and Path("require-new-flake").exists():
            print("Merged tests need new Flake Gate proofs", flush=True)
            return 1
        return 0

    def configure(gate):
        original = gate.run
        def run(*a, **k):
            assert "SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL" not in os.environ
            directory = Path("target/fixture")
            directory.mkdir(parents=True, exist_ok=True)
            with (directory / "planners").open("a") as stream:
                stream.write(json.dumps({"pid": os.getpid(), "attempt": os.environ["FIXTURE_ATTEMPT"],
                    "hand_over": k["hand_over"], "defer_runtime": k["defer_runtime"],
                    "machinery": os.path.dirname(os.path.abspath(gate.__file__)),
                    "repositories": os.environ.get("SEEDDESK_APP_REPOSITORIES", "")}) + "\\n")
                # atomic-write: exempt read after the fixture command exits
            with StandInSDScheduler().install():
                return original(*a, **k)
        gate.run = run
''')


class MergedGateRestartTests(fixtures.GateTestCase):
    # Reuse the broker exchange and tiny job definitions, rather than invent
    # another protocol fixture. These methods create no inherited test cases.
    chat = fixtures.CanonicalRefreshTests.chat
    offer = fixtures.CanonicalRefreshTests.offer
    answer = fixtures.CanonicalRefreshTests.answer
    conclude = fixtures.CanonicalRefreshTests.conclude

    def setUp(self):
        super().setUp()
        self.refresh = self.directory / "refresh"
        self.refresh.mkdir()

    def fixture(self, *, missing_flake=False, merge_owes_flake_runs=False):
        checkout, _, _ = self.chat()
        # Assemble a base that has real scripts but no later probe registration.
        git(checkout.root, "checkout", "-q", "main")
        atomic_file.write_text(checkout.root / ".gitignore", "/.artifacts/\n/target/\n/app-repositories/\n__pycache__/\n")
        copy_gate_scripts(checkout.root, "check.sh", "test-all.sh",
                          stand_ins=("test_jobs.py", "flake_gate.py", "artifact-handoff.py"))
        atomic_file.write_text(checkout.root / "scripts/restart_fixture.py", DRIVER)
        shutil.copyfile(Path(__file__).with_name("pool_host_stand_in.py"), checkout.root / "scripts/pool_host_stand_in.py")
        for name, label in (("test_jobs.py", "mapping"), ("flake_gate.py", "flake")):
            atomic_file.write_text(checkout.root / "scripts" / name,
                'import sys\nfrom pathlib import Path\nsys.path.insert(0, str(Path(__file__).parent))\n'
                f'from restart_fixture import preflight\nraise SystemExit(preflight({label!r}))\n')
        # Keep imports of the actual modules for the planner; only their
        # command-line host checks are recording replacements.
        for name in ("host_requirements.py", "host_storage.py"):
            path = checkout.root / "scripts" / name
            prefix, boundary = path.read_text().rsplit('if __name__ == "__main__":', 1)
            source = prefix + f'if __name__ == "__main__":\n' \
                '    import os, sys\n    sys.path.insert(0, os.path.dirname(__file__))\n' \
                f'    from restart_fixture import preflight\n    raise SystemExit(preflight({name!r}))\n' + boundary
            atomic_file.write_text(path, source)
        planner = checkout.root / "scripts/test_job_gate.py"
        prefix, boundary = planner.read_text().rsplit('if __name__ == "__main__":', 1)
        source = prefix + 'if __name__ == "__main__":\n    import restart_fixture\n' \
            '    restart_fixture.configure(sys.modules[__name__])\n' + boundary
        atomic_file.write_text(planner, source)
        atomic_file.write_text(checkout.root / "scripts/artifact-handoff.py", textwrap.dedent('''\
            import json, os, sys
            from pathlib import Path
            import atomic_file
            assert "SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL" not in os.environ
            credential = sys.stdin.read().strip()
            assert credential == "fixture one-shot credential"
            assert "--deferred" in sys.argv
            atomic_file.write_text(Path("target/fixture/handoff"), "deferred once\\n")
        '''))
        # Map the generated fixture sources, which affect no job's key. Only
        # a.txt, b.txt and c.txt exercise the proof preservation comparison.
        for directory in sorted({path.parent for path in checkout.root.rglob("*")
                                 if path.is_file() and ".git" not in path.parts}):
            mapping = json.loads((directory / "tjm.json").read_text()) if (directory / "tjm.json").exists() else {}
            for path in directory.iterdir():
                if path.is_file() and path.name not in ("tjm.json", "TestJobDefinitions.json"):
                    mapping.setdefault(path.name, {"jobs": []})
            atomic_file.write_text(directory / "tjm.json", json.dumps(mapping) + "\n")
        base = checkout.commit("gate scripts before the new vocabulary")
        git(checkout.root, "checkout", "-q", "-B", "chat", base)
        head = checkout.change("a.txt", "b.txt")
        git(checkout.root, "checkout", "-q", "main")
        # The offered tree adds data the running parser cannot read, together
        # with the implementation that can read it after an interpreter restart.
        config = checkout.root / "config"
        config.mkdir(exist_ok=True)
        atomic_file.write_text(config / "test-capabilities.json", json.dumps({
            "schema": 1, "capabilities": {"later": "A probe added while the gate runs."},
            "skips": [], "probes": {"later": {"kind": "fixture-later"}},
        }) + "\n")
        mapping = json.loads((config / "tjm.json").read_text()) if (config / "tjm.json").exists() else {}
        mapping["test-capabilities.json"] = {"jobs": []}
        atomic_file.write_text(config / "tjm.json", json.dumps(mapping) + "\n")
        probes = checkout.root / "scripts/test_capability_probes.py"
        atomic_file.write_text(probes, probes.read_text() +
            '\nKINDS["fixture-later"] = Probe(lambda declaration: None, lambda declaration: {"available": True})\n')
        entry = checkout.root / "scripts/test-all.sh"
        atomic_file.write_text(entry, entry.read_text().replace("set -eu\n", 'set -eu\necho "merged gate entry loaded"\n', 1))
        if merge_owes_flake_runs:
            # The merge brings canonical's change to a flagged file the chat
            # changed too; the stand-in says so to the restarted gate's step.
            atomic_file.write_text(checkout.root / "merge-owes-flake-runs", "merged flagged content\n")
            mapping = json.loads((checkout.root / "tjm.json").read_text())
            mapping["merge-owes-flake-runs"] = {"jobs": []}
            atomic_file.write_text(checkout.root / "tjm.json", json.dumps(mapping) + "\n")
        if missing_flake:
            atomic_file.write_text(checkout.root / "require-new-flake", "new tests\n")
            mapping = json.loads((checkout.root / "tjm.json").read_text())
            mapping["require-new-flake"] = {"jobs": []}
            atomic_file.write_text(checkout.root / "tjm.json", json.dumps(mapping) + "\n")
        incoming = checkout.change("c.txt")
        git(checkout.root, "checkout", "-q", "chat")
        return checkout, head, incoming

    def execute(self, checkout, head, incoming, *, clone=None, machinery=None):
        environment = dict(os.environ, **{
            "SEEDDESK_MUTATOR_WORKTREE": str(checkout.root),
            "SEEDDESK_MUTATOR_BASE_OID": checkout.base,
            "SEEDDESK_MUTATOR_BASE_BRANCH": "main",
            "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1", "SEEDDESK_ISOLATED_VALIDATION": "1",
            "SEEDDESK_GATE_CANONICAL_REFRESH": str(self.refresh),
            "SEEDDESK_PROOF_STORE": str(self.store_directory), "SEEDDESK_GATE_PROGRESS_DISABLED": "1",
            "SEEDDESK_GATE_HAND_OVER": "runtime", "SEEDDESK_GATE_DEFER_RUNTIME": "1",
            "SEEDDESK_ARTIFACT_HANDOFF_SOCKET": str(self.directory / "handoff"),
            "SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL": "fixture one-shot credential",
            "SEEDDESK_ARTIFACT_QUARANTINE": str(self.directory / "quarantine"),
            "FIXTURE_ATTEMPT": "one continuing attempt", "TMPDIR": str(self.directory),
            "SEEDDESK_GATE_PROGRESS_ATTEMPT": "f" * 32,
            # The copied stand-in selects, keys and records through the program this checkout built.
            SDSCHEDULER_PROGRAM_ENVIRONMENT: os.fspath(sdscheduler_program()),
        })
        # Only the offer this test makes, never one made to the gate running it.
        environment.pop(gate_machinery.MACHINERY_ENVIRONMENT, None)
        environment.pop(gate_machinery.MACHINERY_COMMIT_ENVIRONMENT, None)
        if machinery is not None:
            copy, commit = machinery
            environment[gate_machinery.MACHINERY_ENVIRONMENT] = str(copy)
            environment[gate_machinery.MACHINERY_COMMIT_ENVIRONMENT] = commit
        if clone is not None:
            workspace = self.directory / "workspace"
            workspace.mkdir()
            host_input = self.directory / "repositories.json"
            atomic_file.write_text(host_input, json.dumps({"schema": 1, "repositories": [
                {"name": "fixture-apps", "checkout": str(clone)}]}) + "\n")
            environment["SEEDDESK_MUTATOR_WORKSPACE"] = str(workspace)
            environment["SEEDDESK_APP_REPOSITORIES"] = str(host_input)
        problems = []
        def broker():
            try:
                def ready():
                    if process.poll() is not None:
                        raise AssertionError((self.directory / "output").read_text())
                    return (self.marks / "changed-started").exists() and "early" in self.proofs()
                # The stand-in names each proven job in a file below the store after it records the proof.
                proven = self.store_directory / PROVEN_JOBS
                proven.mkdir(parents=True, exist_ok=True)
                directory_watch.wait_until(ready, seconds=120, what="early proven and changed running",
                                          watching=(self.marks, self.store_directory, proven, self.directory),
                                          exits=(process.pid,))
                if clone is not None:
                    atomic_file.write_text(clone / "README.md", "clone moved during the same attempt\n")
                    git(clone, "commit", "-qam", "clone advances after its inputs were pinned")
                self.offer(checkout, 1, head, incoming)
                self.assertEqual(self.answer(1)["answer"], "merge")
                git(checkout.root, "merge", "-q", "--no-edit", incoming)
                (self.marks / "go").touch()
                self.conclude(1, "merged", git(checkout.root, "rev-parse", "HEAD"))
            except Exception as error:
                problems.append(repr(error))
                self.conclude(1, "declined", head, "broker fixture failed")
                (self.marks / "go").touch()
        thread = threading.Thread(target=broker)
        with (self.directory / "output").open("w+") as output:  # atomic-write: exempt live subprocess log observed while the child runs
            process = subprocess.Popen([str(checkout.root / "scripts/check.sh")], cwd=checkout.root,
                                       env=environment, stdout=output, stderr=subprocess.STDOUT, start_new_session=True)
            thread.start()
            try:
                status = process.wait(timeout=120)
            finally:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGKILL)
                process.wait()
                thread.join()
            output.seek(0)
            text = output.read()
        if status != 0:
            text += "\nFixture source status:\n" + git(checkout.root, "status", "--porcelain=v1", "--untracked-files=all")
        self.assertEqual(problems, [], text)
        return status, text

    def test_new_probe_code_is_loaded_and_the_merged_commit_publishes_in_one_attempt(self):
        checkout, head, incoming = self.fixture()
        clone = self.directory / "clone"
        clone.mkdir()
        git(clone, "init", "-q", "-b", "main")
        git(clone, "config", "user.name", "Fixture")
        git(clone, "config", "user.email", "fixture@example.invalid")
        atomic_file.write_text(clone / "README.md", "clone initially pinned\n")
        atomic_file.write_text(clone / "tjm.json", json.dumps({"README.md": {"jobs": []}}) + "\n")
        git(clone, "add", "-A")
        git(clone, "commit", "-qm", "initial clone")
        pinned = git(clone, "rev-parse", "HEAD")
        status, text = self.execute(checkout, head, incoming, clone=clone)
        self.assertEqual(status, 0, text)
        merged = git(checkout.root, "rev-parse", "HEAD")
        # SDScheduler's environment probe runs the checkout's own scripts in an interpreter of its own, so the
        # merged probe kind is read as soon as the merged commit is planned, never by the gate's older modules.
        self.assertNotIn("unknown capability probe kind", text)
        self.assertIn("merged gate entry loaded", text)
        self.assertIn(f"Mutator revision {merged} passed every pending acceptance job.", text)
        self.assertNotIn("The job gate cannot decide", text)
        self.assertEqual(self.ran(), ["early", "changed"])
        self.assertEqual(self.proofs(), ["changed", "early"])
        fixture = checkout.root / "target/fixture"
        planners = [json.loads(line) for line in (fixture / "planners").read_text().splitlines()]
        self.assertEqual(len(planners), 2)
        self.assertNotEqual(planners[0]["pid"], planners[1]["pid"])
        self.assertEqual([plan["attempt"] for plan in planners], ["one continuing attempt"] * 2)
        self.assertTrue(all(plan["hand_over"] == "runtime" and plan["defer_runtime"] for plan in planners))
        self.assertIn("app-repository-snapshots", planners[1]["repositories"])
        repositories = json.loads(Path(planners[1]["repositories"]).read_text())["repositories"]
        snapshot = Path(repositories[0]["checkout"])
        self.assertEqual(git(snapshot, "rev-parse", "HEAD"), pinned)
        self.assertNotEqual(git(clone, "rev-parse", "HEAD"), pinned)
        self.assertEqual((fixture / "handoff").read_text(), "deferred once\n")
        self.assertEqual((fixture / "preflights").read_text().splitlines().count("mapping"), 2)
        # check.sh's initial flake check plus one after the merged restart (first test-all skips the duplicate).
        self.assertEqual((fixture / "preflights").read_text().splitlines().count("flake"), 2)

    def test_canonical_machinery_runs_the_gate_until_a_merge_changes_the_branchs_scripts(self):
        checkout, head, incoming = self.fixture()
        canonical = git(checkout.root, "merge-base", head, incoming)
        # canonical_source.rs's copy of that commit: its tracked tree alone.
        copy = self.directory / "canonical-copy"
        copy.mkdir()
        archive = subprocess.run(["git", "-C", str(checkout.root), "archive", canonical],
                                 capture_output=True, check=True).stdout
        subprocess.run(["tar", "-x", "-C", str(copy)], input=archive, check=True)
        status, text = self.execute(checkout, head, incoming, machinery=(copy, canonical))
        self.assertEqual(status, 0, text)
        merged = git(checkout.root, "rev-parse", "HEAD")
        self.assertIn(f"Mutator revision {merged} passed every pending acceptance job.", text)
        self.assertEqual(self.ran(), ["early", "changed"])
        planners = [json.loads(line) for line in
                    (checkout.root / "target/fixture/planners").read_text().splitlines()]
        copied = checkout.root / gate_machinery.COPIES / canonical
        # The branch changed only a.txt and b.txt, so canonical's machinery
        # planned and ran the first jobs from its copy in target/. The merge
        # brought in changed scripts, so the restarted gate runs the branch's.
        self.assertEqual([plan["machinery"] for plan in planners],
                         [str(copied / "scripts"), str(checkout.root / "scripts")])
        self.assertEqual(text.count("This gate runs canonical's gate machinery from"), 1, text)
        self.assertIn(f"This gate runs canonical's gate machinery from {canonical[:10]}", text)
        self.assertIn("This gate runs this branch's own gate machinery: it changed scripts/ since it "
                      f"last met canonical, at {canonical[:10]}.", text)

    def test_a_restart_enforces_new_flake_requirements_before_any_merged_job(self):
        checkout, head, incoming = self.fixture(missing_flake=True)
        status, text = self.execute(checkout, head, incoming)
        self.assertNotEqual(status, 0, text)
        self.assertIn("Merged tests need new Flake Gate proofs", text)
        self.assertNotIn("passed every pending acceptance job", text)
        self.assertEqual(self.ran(), ["early"])
        self.assertEqual(self.proofs(), ["early"])
        self.assertFalse((checkout.root / "target/fixture/handoff").exists())

    def test_a_merge_that_owes_flake_runs_makes_them_and_then_its_jobs_in_one_attempt(self):
        checkout, head, incoming = self.fixture(merge_owes_flake_runs=True)
        status, text = self.execute(checkout, head, incoming)
        self.assertEqual(status, 0, text)
        merged = git(checkout.root, "rev-parse", "HEAD")
        self.assertIn("Fixture Flake Gate: five passing runs of the merged content", text)
        self.assertIn(f"Mutator revision {merged} passed every pending acceptance job.", text)
        self.assertNotIn("Flake Gate required", text)
        self.assertEqual(self.ran(), ["early", "changed"])
        fixture = checkout.root / "target/fixture"
        calls = [json.loads(line) for line in (fixture / "flake-calls").read_text().splitlines()]
        # make check's check before it starts, then the restarted gate's step
        # for the merge, which names the commit the gate went on from and runs
        # as this attempt's Flake Gate; no check before it refuses.
        self.assertEqual([call["arguments"] for call in calls], [["check"], ["ensure", "--merged-from", head]])
        self.assertEqual((calls[1]["attempt"], calls[1]["kind"], calls[1]["progress"]),
                         ("f" * 32, "flake_gate", None))
        # The runs come after the merged tree's host checks and before the merged commit's jobs are planned.
        preflights = (fixture / "preflights").read_text().splitlines()
        runs = preflights.index("flake-runs")
        self.assertGreater(runs, len(preflights) - 1 - preflights[::-1].index("host_storage.py"))
        planners = [json.loads(line) for line in (fixture / "planners").read_text().splitlines()]
        self.assertEqual([plan["attempt"] for plan in planners], ["one continuing attempt"] * 2)

    def test_restart_receipt_refuses_a_dirty_merge_and_an_unrelated_clean_head(self):
        checkout, head, incoming = self.chat()
        git(checkout.root, "merge", "-q", "--no-edit", incoming)
        merged = git(checkout.root, "rev-parse", "HEAD")
        self.conclude(1, "merged", merged)
        receipt = self.directory / "restart.json"
        atomic_file.write_text(receipt, json.dumps({"schema": 1, "started": head, "head": merged,
                                                  "app_repositories": ""}) + "\n")
        with unittest.mock.patch.dict(os.environ, {test_job_gate.CANONICAL_REFRESH_ENVIRONMENT: str(self.refresh)}):
            self.assertEqual(test_job_gate.read_restart_result(checkout.root, receipt), "")
            atomic_file.write_text(checkout.root / "untracked-source", "not gated\n")
            with self.assertRaisesRegex(test_job_gate.GateError, "checkout changed"):
                test_job_gate.read_restart_result(checkout.root, receipt)
            (checkout.root / "untracked-source").unlink()
            checkout.commit("unrelated commit after the broker merge")
            with self.assertRaisesRegex(test_job_gate.GateError, "checkout changed"):
                test_job_gate.read_restart_result(checkout.root, receipt)


if __name__ == "__main__":
    unittest.main()
