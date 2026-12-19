"""Tests readiness (`scripts/gate_readiness.py`) and offer relay (`scripts/range_offer.py`) without
running anything; pending Test Jobs are tested with `scripts/test_jobs.py` and offer rules in Rust
(`gate/offer.rs`).
"""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import atomic_file


ROOT = Path(__file__).resolve().parents[2]
READINESS_SCRIPT = ROOT / "scripts/gate_readiness.py"
OFFER_SCRIPT = ROOT / "scripts/range_offer.py"
SPEC = importlib.util.spec_from_file_location("seeddesk_gate_readiness", READINESS_SCRIPT)
READINESS = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(READINESS)


class GateInfoTests(unittest.TestCase):
    def repository(
        self,
    ) -> tuple[tempfile.TemporaryDirectory[str], Path, str, str]:
        temporary = tempfile.TemporaryDirectory()
        repository = Path(temporary.name)
        subprocess.run(
            ["git", "init", "--quiet", "--initial-branch=main", repository],
            check=True,
        )
        for key, value in (
            ("user.name", "SeedDesk Test"),
            ("user.email", "seeddesk-test@example.invalid"),
        ):
            subprocess.run(
                ["git", "-C", repository, "config", key, value], check=True
            )
        for path, source in (
            ("README.md", "base\n"),
            (".gitignore", "ignored-input\n"),
            ("apps/first-app/src/main.rs", "fn main() {}\n"),
            ("crates/seeddesk-desktop/src/main.rs", "fn main() {}\n"),
            ("crates/seeddesk-mutator/src/main.rs", "fn main() {}\n"),
        ):
            target = repository / path
            target.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(target, source, encoding="utf-8")
        self.git(repository, "add", "--all")
        self.git(repository, "commit", "--quiet", "-m", "base")
        base = self.git_output(repository, "rev-parse", "HEAD")
        branch = self.git_output(repository, "symbolic-ref", "--short", "HEAD")
        self.git(repository, "switch", "--quiet", "-c", "chat")
        return temporary, repository, base, branch

    def git(self, repository: Path, *arguments: str) -> None:
        environment = os.environ.copy()
        environment["GIT_OPTIONAL_LOCKS"] = "0"
        subprocess.run(
            ["git", "-C", repository, *arguments],
            check=True,
            env=environment,
        )

    def git_output(self, repository: Path, *arguments: str) -> str:
        environment = os.environ.copy()
        environment["GIT_OPTIONAL_LOCKS"] = "0"
        return subprocess.check_output(
            ["git", "-C", repository, *arguments],
            text=True,
            env=environment,
        ).strip()

    def environment(
        self, repository: Path, base: str, branch: str, *, managed: bool = True
    ) -> dict[str, str]:
        environment = os.environ.copy()
        for name in (
            "SEEDDESK_GATE_BASE_OID",
            "SEEDDESK_ISOLATED_VALIDATION",
            "SEEDDESK_MUTATOR_BASE_BRANCH",
            "SEEDDESK_MUTATOR_BASE_OID",
            "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE",
            "SEEDDESK_MUTATOR_BUILD_CLIENT",
            "SEEDDESK_MUTATOR_BUILD_CREDENTIAL",
            "SEEDDESK_MUTATOR_BUILD_SOCKET",
            "SEEDDESK_MUTATOR_WORKTREE",
        ):
            environment.pop(name, None)
        if managed:
            environment.update(
                {
                    "SEEDDESK_MUTATOR_WORKTREE": os.fspath(repository),
                    "SEEDDESK_MUTATOR_BASE_OID": base,
                    "SEEDDESK_MUTATOR_BASE_BRANCH": branch,
                    # Presence is the build front door's precondition. The
                    # read-only command must never connect to these values.
                    "SEEDDESK_MUTATOR_BUILD_SOCKET": "/unused/gate-info.sock",
                    "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "unused-credential",
                    "SEEDDESK_MUTATOR_BUILD_CLIENT": "/bin/false",
                }
            )
        return environment

    def run_info(
        self,
        repository: Path,
        base: str,
        branch: str,
        *,
        output_format: str = "json",
        managed: bool = True,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                READINESS_SCRIPT,
                "--root",
                repository,
                "--describe",
                output_format,
            ],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=self.environment(repository, base, branch, managed=managed),
        )

    def commit(self, repository: Path, message: str) -> None:
        self.git(repository, "add", "--all")
        self.git(repository, "commit", "--quiet", "-m", message)

    def test_a_clean_committed_chat_is_ready_and_inspection_changes_nothing(
        self,
    ) -> None:
        temporary, repository, base, branch = self.repository()
        with temporary:
            atomic_file.write_text(repository / "apps/first-app/src/main.rs",
                "fn main() { app(); }\n", encoding="utf-8"
            )
            atomic_file.write_text(repository / "crates/seeddesk-desktop/src/main.rs",
                "fn main() { desktop(); }\n", encoding="utf-8"
            )
            self.commit(repository, "desktop and app")
            index = repository / ".git/index"
            index_before = (index.read_bytes(), index.stat().st_mtime_ns)

            described = self.run_info(repository, base, branch)

            self.assertEqual(described.returncode, 0, described.stderr)
            report = json.loads(described.stdout)
            self.assertTrue(report["ready_to_gate"])
            self.assertTrue(report["commands"]["check"]["ready"])
            self.assertTrue(report["commands"]["test_all"]["ready"])
            self.assertFalse(report["working_tree_dirty"])
            self.assertEqual(
                (index.read_bytes(), index.stat().st_mtime_ns),
                index_before,
                "inspection must not refresh or rewrite the Git index",
            )
            self.assertEqual(self.git_output(repository, "status", "--porcelain"), "")
            self.assertFalse(any(repository.rglob("__pycache__")))

    def test_dirty_and_untracked_paths_refuse_make_check_but_not_test_all(
        self,
    ) -> None:
        temporary, repository, base, branch = self.repository()
        with temporary:
            atomic_file.write_text(repository / "apps/first-app/src/main.rs",
                "fn main() { changed(); }\n", encoding="utf-8"
            )
            added = repository / "apps/second-app/src/main.rs"
            added.parent.mkdir(parents=True)
            atomic_file.write_text(added, "fn main() {}\n", encoding="utf-8")
            atomic_file.write_text(repository / "NOTES.md", "untracked documentation\n")

            result = self.run_info(
                repository, base, branch, output_format="human"
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Ready to gate with make check: no", result.stdout)
            self.assertIn("Ready to run make test-all directly: yes", result.stdout)
            self.assertIn("Working tree dirty: yes", result.stdout)
            self.assertIn(
                "make check requires a clean committed snapshot", result.stdout
            )
            self.assertIn("Inspection only", result.stdout)

    def require_snapshot(self, repository: Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                READINESS_SCRIPT,
                "--root",
                repository,
                "--require-exact-mutator-snapshot",
            ],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

    def test_ignored_files_never_refuse_a_gate_but_untracked_files_do(self) -> None:
        """Ignored files (e.g. `.claude/scheduled_tasks.lock`) must never refuse gates without
        per-name allowlisting, while non-ignored untracked files still refuse both `make gate-info`
        and `make check`.
        """
        temporary, repository, base, branch = self.repository()
        with temporary:
            atomic_file.write_text(repository / ".gitignore",
                "/.claude/scheduled_tasks.lock\n*.local\n/private/\n", encoding="utf-8"
            )
            self.commit(repository, "ignore local state")
            (repository / ".claude").mkdir()
            atomic_file.write_text(
                repository / ".claude/scheduled_tasks.lock", "{}\n", encoding="utf-8"
            )
            atomic_file.write_text(repository / "notes.local", "notes\n", encoding="utf-8")
            (repository / "private/nested").mkdir(parents=True)
            subprocess.run(["git", "init", "--quiet", repository / "private/nested"], check=True)

            result = self.run_info(repository, base, branch)
            required = self.require_snapshot(repository)

            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertFalse(report["working_tree_dirty"])
            self.assertTrue(report["commands"]["check"]["ready"])
            self.assertNotIn("unexpected_ignored_paths", report)
            self.assertEqual(required.returncode, 0, required.stderr)

            atomic_file.write_text(repository / "untracked.rs", "fn f() {}\n", encoding="utf-8")
            result = self.run_info(repository, base, branch)
            required = self.require_snapshot(repository)

            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertTrue(report["working_tree_dirty"])
            self.assertFalse(report["commands"]["check"]["ready"])
            self.assertTrue(report["commands"]["test_all"]["ready"])
            self.assertEqual(required.returncode, 1)
            self.assertIn("clean committed snapshot", required.stderr)

    def test_a_canonical_dirty_checkout_is_still_ready_to_gate(self) -> None:
        temporary, repository, base, branch = self.repository()
        with temporary:
            atomic_file.write_text(repository / "apps/first-app/src/main.rs",
                "fn main() { canonical(); }\n", encoding="utf-8"
            )

            result = self.run_info(
                repository, base, branch, managed=False
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertTrue(report["working_tree_dirty"])
            self.assertEqual(report["ready_to_gate"], os.geteuid() != 0)

    def test_a_linked_worktree_gates_its_clean_commit_with_no_declaration(self) -> None:
        """A builder's own linked worktree runs a private gate of its own:
        ready with nothing declared once its work is committed, and asked to
        commit first otherwise, as a chat's candidate is."""
        temporary, repository, base, branch = self.repository()
        with temporary, tempfile.TemporaryDirectory() as directory:
            linked = Path(directory) / "linked"
            self.git(repository, "worktree", "add", "--quiet", "-b", "work", linked)
            atomic_file.write_text(linked / "README.md", "work\n", encoding="utf-8")
            self.commit(linked, "work")

            result = self.run_info(linked, base, branch, managed=False)

            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads(result.stdout)
            self.assertFalse(report["working_tree_dirty"])
            self.assertTrue(report["commands"]["check"]["ready"], report)
            self.assertEqual(report["ready_to_gate"], os.geteuid() != 0)

            atomic_file.write_text(linked / "README.md", "uncommitted\n", encoding="utf-8")
            result = self.run_info(linked, base, branch, output_format="human", managed=False)

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Ready to gate with make check: no", result.stdout)
            self.assertIn("Ready to run make test-all directly: yes", result.stdout)
            self.assertIn("clean committed snapshot", result.stdout)
            self.assertNotIn("primary checkout", result.stdout)

    def test_make_target_and_build_snapshot_check_use_the_read_only_readiness(
        self,
    ) -> None:
        makefile = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        self.assertIn("\n.PHONY: gate-info\n", makefile)
        self.assertIn("\ngate-info:\n", makefile)
        self.assertIn("-I -B scripts/gate_readiness.py", makefile)
        self.assertIn('--describe "$(GATE_INFO_FORMAT)"', makefile)

        build = (ROOT / "scripts/check.sh").read_text(encoding="utf-8")
        snapshot_check = build.split("require_exact_mutator_snapshot() {", 1)[1].split(
            "\n}", 1
        )[0]
        self.assertIn("scripts/gate_readiness.py", snapshot_check)
        self.assertIn("--require-exact-mutator-snapshot", snapshot_check)
        self.assertNotIn("git status", snapshot_check)
        self.assertNotIn("ls-files", snapshot_check)


class OfferSectionTests(unittest.TestCase):
    """`make gate-info`'s offer and `make standing-closure` ask the chat's
    trusted client and say plainly when there is none to ask or it is older
    than the question; they never answer from a rule of their own."""

    def client(self, directory: Path, body: str) -> Path:
        client = directory / "client"
        atomic_file.write_text(
            client,
            "#!/bin/sh\n"
            f"printf '%s\\n' \"$@\" >{directory / 'asked'} # atomic-write: exempt read after it exits\n"
            f"{body}\n",
            encoding="utf-8",
        )
        client.chmod(0o755)
        return client

    def run_offer(
        self, root: Path, client: Path | None, *arguments: str, stdin: str | None = None
    ) -> subprocess.CompletedProcess[str]:
        environment = os.environ.copy()
        environment.pop("SEEDDESK_MUTATOR_BUILD_CLIENT", None)
        if client is not None:
            environment["SEEDDESK_MUTATOR_BUILD_CLIENT"] = os.fspath(client)
        return subprocess.run(
            [sys.executable, "-I", "-B", OFFER_SCRIPT, "--root", root, *arguments],
            input=stdin,
            text=True,
            capture_output=True,
            env=environment,
            check=False,
        )

    def test_outside_a_chat_the_offer_says_there_is_none_to_ask(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            human = self.run_offer(root, None, "offer")
            self.assertEqual(human.returncode, 0, human.stderr)
            self.assertTrue(human.stdout.startswith("Offer\nNone here"), human.stdout)
            extended = self.run_offer(
                root, None, "offer", "--format", "json", "--extend-stdin",
                stdin='{"ready_to_gate": true}',
            )
            self.assertEqual(extended.returncode, 0, extended.stderr)
            report = json.loads(extended.stdout)
            self.assertTrue(report["ready_to_gate"])
            self.assertFalse(report["offer"]["available"])
            closure = self.run_offer(root, None, "closure")
            self.assertEqual(closure.returncode, 2)
            self.assertIn("trusted client", closure.stderr)

    def test_an_older_mutator_is_named_rather_than_reported_as_a_failure(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            client = self.client(
                root,
                'echo \'SeedDesk Mutator failed: unknown SeedDesk Mutator arguments: ["x"]\' >&2\n'
                "exit 1",
            )
            human = self.run_offer(root, client, "offer")
            self.assertEqual(human.returncode, 0, human.stderr)
            self.assertIn("older than this question", human.stdout)
            report = json.loads(self.run_offer(root, client, "offer", "--format", "json").stdout)
            self.assertFalse(report["available"])
            self.assertIn("restarts", report["reason"])
            closure = self.run_offer(root, client, "closure")
            self.assertEqual(closure.returncode, 1)
            self.assertIn("older than this question", closure.stderr)

    def test_the_mutators_answer_is_relayed_unchanged(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            answer = {
                "available": True,
                "offer": "merge_unreviewed",
                "stable_paths": ["crates/fixture-shelf/src/lib.rs"],
            }
            client = self.client(
                root,
                'if [ "$2" = --json ]; then\n'
                f"  printf '%s\\n' '{json.dumps(answer)}'\n"
                "else\n"
                "  printf 'Offer\\nOffered once accepted: Merge unreviewed\\n'\n"
                "fi",
            )
            human = self.run_offer(root, client, "offer")
            self.assertEqual(human.returncode, 0, human.stderr)
            self.assertEqual(human.stdout, "Offer\nOffered once accepted: Merge unreviewed\n")
            self.assertEqual(
                (root / "asked").read_text(encoding="utf-8"),
                "--seeddesk-mutator-offer-client\n",
            )
            readiness = {"ready_to_gate": False, "working_tree_dirty": True}
            extended = self.run_offer(
                root, client, "offer", "--format", "json", "--extend-stdin",
                stdin=json.dumps(readiness),
            )
            self.assertEqual(extended.returncode, 0, extended.stderr)
            self.assertEqual(json.loads(extended.stdout), {**readiness, "offer": answer})
            self.assertEqual(
                (root / "asked").read_text(encoding="utf-8"),
                "--seeddesk-mutator-offer-client\n--json\n",
            )
            # What is no JSON object goes on untouched, for the Test Jobs
            # stage to report.
            untouched = self.run_offer(
                root, client, "offer", "--format", "json", "--extend-stdin", stdin="not json"
            )
            self.assertEqual(untouched.stdout, "not json")

    def test_the_closure_is_asked_with_every_narrowing_and_relayed(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            client = self.client(
                root,
                "echo src/compositor.rs\necho '1 file at abc is what the broker is built from' >&2",
            )
            closure = self.run_offer(
                root, client, "closure", "--revision", "HEAD~1", "--since", "main",
                "--below", "src", "--below", "crates/x", "--root-only",
            )
            self.assertEqual(closure.returncode, 0, closure.stderr)
            self.assertEqual(closure.stdout, "src/compositor.rs\n")
            self.assertIn("built from", closure.stderr)
            self.assertEqual(
                (root / "asked").read_text(encoding="utf-8").split(),
                [
                    "--seeddesk-mutator-standing-closure", "--root-only", "--since", "main",
                    "--below", "src", "--below", "crates/x", "HEAD~1",
                ],
            )

    def test_make_names_the_offer_in_both_formats_and_the_closure(self) -> None:
        makefile = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        target = makefile.split("\ngate-info:\n", 1)[1].split("\n\n", 1)[0]
        self.assertEqual(target.count("scripts/range_offer.py"), 2, target)
        self.assertIn("offer --format json --extend-stdin", target)
        self.assertIn("\n.PHONY: standing-closure\n", makefile)
        closure = makefile.split("\nstanding-closure:\n", 1)[1].split("\n\n", 1)[0]
        self.assertIn("scripts/range_offer.py", closure)
        for variable in ("REVISION", "SINCE", "BELOW", "ROOT_ONLY"):
            self.assertIn(f"$({variable})", closure)
