"""
Tests run against isolated temp Git checkouts via tests/vm/kept_pass_fixture.py—never the job's
shared checkout mutated by sibling gate jobs (except StandingTests).
in_process bypasses _code_refused, _changed_since_start, and _inputs_refused because the test
process already loaded modules from bytecode.
"""

from __future__ import annotations

import contextlib
import hashlib
from importlib import machinery
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
import test_job_model  # noqa: E402
import tree_check_memo  # noqa: E402
from app_location import HostRepository  # noqa: E402
import kept_pass_fixture  # noqa: E402
from kept_pass_fixture import copy_checker, private_checker, setUpModule, tearDownModule  # noqa: E402,F401
import repo_test_support as support  # noqa: E402
import test_test_jobs as fixtures  # noqa: E402

MAPPINGS = {**fixtures.COMMAND_MAPPINGS,
            "core/tjm.json": {**fixtures.COMMAND_MAPPINGS["core/tjm.json"], "tool.py": {"jobs": ["tests-core"]}}}
FILES = {**fixtures.COMMAND_FILES, "core/tool.py": "TOOL = 1\n"}
IN_PLACE = 'open(path, "w").write(text)\n'  # atomic-write: exempt the in-place write these tests plant for the check to refuse
REFUSED_WRITE = "core/tool.py:1: open(..., 'w')"
PASSING_TOOL = "TOOL = 1".ljust(len(IN_PLACE) - 1) + "\n"
#: The VM registry probe's interpreter, which compiles the fixture's bytecode here as well.
PROBE = tree_check_memo.PROBE_INTERPRETER


class MemoTestCase(unittest.TestCase):
    def setUp(self) -> None:
        kept_pass_fixture.require(self)
        self.directory = support.temp_dir(self)
        (self.directory / "checkout").mkdir()
        self.repository = fixtures.Repository(self.directory / "checkout")
        self.store = self.directory / "proofs"
        home = self.directory / "home"
        home.mkdir()
        # What every run of the check here sees: nothing of the host's Git
        # configuration, its gate declarations or its asset repositories.
        self.environment = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": os.fspath(home),
                            "LANG": "C.UTF-8", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

    def populate(self) -> str:
        return self.repository.populate(jobs=fixtures.COMMAND_JOBS, mappings=MAPPINGS, files=FILES)

    def populate_extra(self, name: str, *, extra_mappings: dict | None = None,
                       extra_files: dict | None = None) -> fixtures.Repository:
        root = self.directory / name
        root.mkdir()
        repository = fixtures.Repository(root)
        mappings = {**MAPPINGS, "tjm.json": {**MAPPINGS["tjm.json"], **(extra_mappings or {})}}
        files = {**FILES, **(extra_files or {})}
        repository.populate(jobs=fixtures.COMMAND_JOBS, mappings=mappings, files=files)
        return repository

    def command(self, *arguments: str, environment: dict | None = None, cwd: Path | None = None,
                program: list[str] | None = None, root: Path | None = None,
                timeout: int = 300) -> subprocess.CompletedProcess:
        root = root or self.repository.root
        return subprocess.run(
            [*(program or [sys.executable, "-I", "-B", os.fspath(private_checker() / "scripts/test_jobs.py")]),
             "--root", os.fspath(root), "check", *arguments],
            env=self.environment if environment is None else environment, cwd=cwd or root,
            capture_output=True, text=True, timeout=timeout, check=False)

    def kept(self, *arguments: str, store: Path | None = None, **options) -> subprocess.CompletedProcess:
        return self.command("--kept", os.fspath(store or self.store), *arguments, **options)

    def assert_passed(self, result: subprocess.CompletedProcess) -> subprocess.CompletedProcess:
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def assert_failed(self, result: subprocess.CompletedProcess, expected: str | None = None, *,
                      no_kept_line: bool = False) -> subprocess.CompletedProcess:
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        if no_kept_line:
            self.assertEqual(self.kept_line(result), [])
        if expected is not None:
            self.assertIn(expected, result.stdout)
        return result

    def assert_kept_hit(self, result: subprocess.CompletedProcess,
                        message: str | None = None) -> subprocess.CompletedProcess:
        self.assert_passed(result)
        self.assertEqual(len(self.kept_line(result)), 1, message if message is not None else result.stdout + result.stderr)
        return result

    def assert_kept_miss(self, result: subprocess.CompletedProcess,
                         message: str | None = None) -> subprocess.CompletedProcess:
        self.assert_passed(result)
        self.assertEqual(self.kept_line(result), [], message)
        return result

    def pass_document(self, key: tree_check_memo.Key) -> dict:
        return {"format": tree_check_memo.MEMO_FORMAT, "digest": key.digest, "key": key.document,
                "passed": {"jobs": 6, "entries": 7}, "written": {"by": "a test", "checkout": "/", "at": "now"}}

    def composed_key(self, repositories: tuple[HostRepository, ...], **options) -> tree_check_memo.Key:
        tree = test_job_model.with_repositories(self.repository.root, test_job_model.WorkingTree(self.repository.root),
                                                side="working", repositories=repositories)
        return self.key(tree, **options)

    def documents(self, store: Path | None = None) -> list[Path]:
        directory = (store or self.store) / tree_check_memo.DIRECTORY
        return sorted(directory.glob("*.json")) if directory.is_dir() else []

    def restore(self) -> None:
        self.repository.git("checkout", "-q", "--", ".")
        self.repository.git("clean", "-qfd")

    def ignore(self, *patterns: str) -> None:
        exclude = self.repository.root / ".git/info/exclude"
        exclude.parent.mkdir(exist_ok=True)
        atomic_file.write_text(exclude, "".join(f"{pattern}\n" for pattern in patterns))

    def key(self, tree=None, **options) -> tree_check_memo.Key:
        tree = tree or test_job_model.WorkingTree(self.repository.root)
        return tree_check_memo.key(self.repository.root, tree, environment=self.environment, **options)

    def kept_line(self, result: subprocess.CompletedProcess) -> list[str]:
        return [line for line in result.stdout.splitlines() if line.startswith("Tree check: kept pass")]

    @contextlib.contextmanager
    def in_process(self):
        with mock.patch.dict(os.environ, self.environment, clear=True), \
                mock.patch.object(tree_check_memo, "_code_refused", return_value=None, create=True), \
                mock.patch.object(tree_check_memo, "_changed_since_start", return_value=None, create=True), \
                mock.patch.object(tree_check_memo, "_inputs_refused", return_value=None, create=True):
            yield tree_check_memo.KeptPasses(self.store, by="a test", environment=self.environment)

    def copied_checker(self) -> Path:
        return copy_checker(self.directory / "checker")

    def checker_program(self, checker: Path) -> list[str]:
        return [sys.executable, "-I", "-B", os.fspath(checker / "scripts/test_jobs.py")]

    def refusal(self, result: subprocess.CompletedProcess) -> list[str]:
        return [line for line in result.stderr.splitlines() if line.startswith("Tree check: no pass was kept")]

    def check_in_process(self, kept) -> tuple[int, str]:
        import test_jobs
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = test_jobs.check(self.repository.root, processes=1, kept=kept)
        return status, output.getvalue()


class KeptPassTests(MemoTestCase):
    def test_a_pass_is_kept_and_a_check_of_the_same_tree_takes_it_and_says_so(self) -> None:
        self.populate()
        scanned = self.assert_kept_miss(self.kept(), "the first check of a tree scans it")
        [document] = self.documents()
        key = self.key()
        self.assertEqual(document.name, f"{key.digest}.json")
        recorded = support.read_json(document)
        self.assertEqual((recorded["format"], recorded["digest"], recorded["key"]),
                         (tree_check_memo.MEMO_FORMAT, key.digest, key.document))
        self.assertEqual(recorded["written"]["by"], "a gate")
        taken = self.assert_passed(self.kept())
        self.assertEqual(taken.stdout.splitlines(),
                         [f"Tree check: kept pass for this exact tree ({key.digest[:12]}).",
                          scanned.stdout.splitlines()[-1]])
        area = self.kept("--under", "core")
        self.assertEqual(area.stdout.splitlines()[1:], self.command("--under", "core").stdout.splitlines())

    def test_a_tree_that_must_fail_is_refused_after_its_pass_was_kept(self) -> None:
        self.populate()

        def untracked():
            self.repository.write("core/new.rs", "fn new() {}\n")
            return "core/new.rs has no entry in core/tjm.json"

        def tracked():
            self.repository.write("core/tool.py", IN_PLACE)
            return REFUSED_WRITE

        def deleted():
            self.repository.delete("core/lib.rs")
            return "names a file that does not exist"

        def renamed():
            (self.repository.root / "core/extra.rs").rename(self.repository.root / "core/other.rs")
            return "core/other.rs has no entry in core/tjm.json"

        def mapping():
            self.repository.write("core/tjm.json", {**MAPPINGS["core/tjm.json"], "tool.py": {"jobs": ["tests-nowhere"]}})
            return "tests-nowhere"

        for change in (untracked, tracked, deleted, renamed, mapping):
            with self.subTest(change=change.__name__):
                self.restore()
                self.assert_passed(self.kept())
                self.assert_kept_hit(self.kept(), "the unchanged tree takes its kept pass")
                problem = change()
                self.assert_failed(self.kept("--all"), problem, no_kept_line=True)

    def test_a_tree_whose_executable_bit_changed_is_scanned_again_and_one_whose_umask_did_is_not(self) -> None:
        self.populate()
        self.assertEqual(self.kept().returncode, 0)
        # A checkout made under another umask: its files' group and other bits differ, which nothing reads.
        for path in [*FILES, *MAPPINGS, "TestJobDefinitions.json"]:
            full = self.repository.root / path
            full.chmod(stat.S_IMODE(full.stat().st_mode) | 0o060)
        self.assert_kept_hit(self.kept(), "the group bits made another key")
        self.assertEqual(len(self.documents()), 1)
        (self.repository.root / "core/lib.rs").chmod(0o775)
        self.assert_kept_miss(self.kept())
        self.assertEqual(len(self.documents()), 2)

    def test_a_failing_check_keeps_nothing(self) -> None:
        self.populate()
        self.repository.write("core/tool.py", IN_PLACE)
        for _ in range(2):
            self.assert_failed(self.kept(), REFUSED_WRITE)
            self.assertEqual(self.documents(), [])

    def test_a_planted_or_damaged_document_is_only_a_miss(self) -> None:
        self.populate()
        passing = self.key()
        self.repository.write("core/tool.py", IN_PLACE)
        failing = self.key()
        self.assertNotEqual(passing.digest, failing.digest)
        whole = self.pass_document(failing)
        elsewhere = self.directory / "elsewhere.json"
        atomic_file.write_bytes(elsewhere, json.dumps(whole).encode())
        damaged = {
            "not a document": b"not json at all",
            "cut short": json.dumps(whole).encode()[:200],
            "another tree's key": json.dumps({**whole, "key": passing.document}).encode(),
            "another format": json.dumps({**whole, "format": tree_check_memo.MEMO_FORMAT + 1}).encode(),
            "another digest": json.dumps({**whole, "digest": passing.digest}).encode(),
            "too large": json.dumps({**whole, "padding": "x" * tree_check_memo.MAX_DOCUMENT_BYTES}).encode(),
            "nested past any reader": b"[" * 60_000,
            "no object": b"[1, 2, 3]",
            "not text": b"\xff\xfe" + json.dumps(whole).encode(),
            "a link to a whole document": None,
            "a directory": None,
            "a pipe": None,
        }
        path = self.store / tree_check_memo.DIRECTORY / f"{failing.digest}.json"
        path.parent.mkdir(parents=True)
        for name, data in damaged.items():
            with self.subTest(document=name):
                if path.is_dir() and not path.is_symlink():
                    path.rmdir()
                elif path.exists() or path.is_symlink():
                    path.unlink()
                if name == "a link to a whole document":
                    os.symlink(elsewhere, path)
                elif name == "a directory":
                    path.mkdir()
                elif name == "a pipe":
                    os.mkfifo(path)
                else:
                    atomic_file.write_bytes(path, data)
                failed = self.assert_failed(self.kept(timeout=120), REFUSED_WRITE, no_kept_line=True)
                self.assertNotIn("Traceback", failed.stderr)

    def test_a_check_by_hand_reads_and_writes_no_store_and_says_nothing_new(self) -> None:
        self.populate()
        self.assertEqual(self.kept().returncode, 0)
        [document] = self.documents()
        os.utime(document, (1, 1))
        environment = {**self.environment, "SEEDDESK_PROOF_STORE": os.fspath(self.store),
                       "SEEDDESK_TREE_CHECK_CACHE": os.fspath(self.store)}
        scanned = self.assert_kept_miss(self.command(environment=environment))
        self.assertEqual(scanned.stdout, self.command().stdout)
        self.assertEqual((self.documents(), document.stat().st_mtime), ([document], 1))
        self.repository.write("core/tool.py", IN_PLACE)
        failing = self.key()
        atomic_file.write_text(self.store / tree_check_memo.DIRECTORY / f"{failing.digest}.json",
                               json.dumps(self.pass_document(failing)))
        self.assertEqual(len(self.kept_line(self.kept())), 1, "the planted pass is one a gate would take")
        self.assert_failed(self.command(environment=environment), REFUSED_WRITE)

    def test_an_evicted_document_is_only_a_miss(self) -> None:
        self.populate()

        def check() -> list[str]:
            with self.in_process() as kept:
                status, output = self.check_in_process(kept)
            self.assertEqual(status, 0, output)
            return output.splitlines()

        with mock.patch.object(tree_check_memo, "MAX_KEPT", 2):
            check()
            [first] = self.documents()
            self.repository.write("tjm.json", {**MAPPINGS["tjm.json"], "notes.md": {"jobs": []}})
            self.repository.write("notes.md", "one\n")
            check()
            [second] = [path for path in self.documents() if path != first]
            os.utime(first, (1, 1))
            os.utime(second, (2, 2))
            self.repository.write("notes.md", "two\n")
            check()
            self.assertEqual(len(self.documents()), 2)
            self.assertNotIn(first, self.documents())
            self.restore()
            again = check()
            self.assertFalse(any(line.startswith("Tree check: kept pass") for line in again), again)
            self.assertIn(first, self.documents())
            self.assertTrue(any(line.startswith("Tree check: kept pass") for line in check()))

    def test_a_tree_changed_while_it_was_checked_keeps_nothing(self) -> None:
        import test_jobs
        self.populate()
        scan = test_jobs.tree_problems

        def changing(root, snapshot, **options):
            found = scan(root, snapshot, **options)
            atomic_file.write_text(self.repository.root / "README.md", "readme, changed while it was checked\n")
            return found

        with self.in_process() as kept, mock.patch.object(test_jobs, "tree_problems", changing):
            status, output = self.check_in_process(kept)
        self.assertEqual(status, 0, output)
        self.assertEqual(self.documents(), [])

    def test_a_mapping_replaced_once_the_definitions_were_read_keeps_no_pass(self) -> None:
        # The check parsed the definitions and every mapping when the passing ones stood; a failing mapping took
        # their place before the check was through. The pass is that of the mappings it parsed, never the new one's.
        import test_jobs
        self.populate()
        read = test_jobs.read_snapshot

        def replacing(tree):
            snapshot = read(tree)
            self.repository.write("core/tjm.json", {**MAPPINGS["core/tjm.json"], "tool.py": {"jobs": ["tests-nowhere"]}})
            return snapshot

        with self.in_process() as kept, mock.patch.object(test_jobs, "read_snapshot", replacing):
            status, output = self.check_in_process(kept)
        self.assertEqual(status, 0, output)
        self.assertEqual(self.documents(), [])
        self.assert_failed(self.kept("--all"), "tests-nowhere", no_kept_line=True)

    def test_a_change_undone_while_the_tree_was_checked_keeps_no_pass(self) -> None:
        # A failing tree; while the check scans, a passing file stands in the failing one's place, and the failing
        # one is back before the check reads its key again. The scan passed what then stood, not this tree.
        import test_jobs
        self.populate()
        tool = self.repository.root / "core/tool.py"

        def replaced(text: str) -> None:
            atomic_file.write_text(tool, text)

        def rewritten(text: str) -> None:
            with open(tool, "r+", encoding="utf-8") as stream:  # atomic-write: exempt the same file rewritten in place, as an editor that keeps its inode writes it
                stream.write(text)

        for write in (replaced, rewritten):
            with self.subTest(write=write.__name__):
                replaced(IN_PLACE)
                scan = test_jobs.tree_problems

                def undone(root, snapshot, **options):
                    write(PASSING_TOOL)
                    try:
                        return scan(root, snapshot, **options)
                    finally:
                        write(IN_PLACE)

                with self.in_process() as kept, mock.patch.object(test_jobs, "tree_problems", undone):
                    status, output = self.check_in_process(kept)
                self.assertEqual(status, 0, output)
                self.assertEqual(tool.read_text(), IN_PLACE)
                self.assertEqual(self.documents(), [])
                self.assert_failed(self.kept("--all"), REFUSED_WRITE, no_kept_line=True)

    def test_a_check_that_ran_the_checkouts_bytecode_takes_and_keeps_nothing(self) -> None:
        # Run as a module of another program, the check imports its modules as that program does, from the
        # bytecode beside them, which no key holds. It scans and keeps nothing.
        self.populate()
        imported = [sys.executable, "-I", "-B", "-c",
                    "import sys; sys.path.insert(0, sys.argv[1]); import test_jobs; "
                    "sys.exit(test_jobs.main(sys.argv[2:]))", os.fspath(private_checker() / "scripts")]
        self.assert_passed(self.kept(program=imported))
        self.assertEqual(self.documents(), [])
        self.assertEqual(self.kept().returncode, 0)
        [document] = self.documents()
        self.assert_kept_miss(self.kept(program=imported), "a check that ran other code took a pass")

    def test_the_registry_probe_never_reads_the_checkouts_bytecode(self) -> None:
        # Bytecode beside the registry, compiled from a registry whose cases every job covers and marked to be run
        # without looking at its source: a planted file no listing holds. The source declares a case no job runs.
        self.populate()
        self.ignore("__pycache__/")
        registry = self.repository.root / "tests/vm/vm_acceptance/registry.py"
        covered = self.directory / "covered.py"
        atomic_file.write_text(covered, fixtures.REGISTRY_STUB)
        subprocess.run([PROBE, "-I", "-c", "import importlib.util, py_compile, sys; py_compile.compile("
                        "sys.argv[1], cfile=importlib.util.cache_from_source(sys.argv[2]), dfile=sys.argv[2], "
                        "doraise=True, invalidation_mode=py_compile.PycInvalidationMode.UNCHECKED_HASH)",
                        os.fspath(covered), os.fspath(registry)], check=True, timeout=60)
        self.repository.write("tests/vm/vm_acceptance/registry.py",
                              fixtures.REGISTRY_STUB.replace('case_id="core"', 'case_id="other"'))
        self.assertNotIn("tests/vm/vm_acceptance/__pycache__",
                         " ".join(test_job_model.WorkingTree(self.repository.root).files()))
        self.assert_failed(self.kept("--all"), "acceptance VM case desktop/other is selected by no VM job")
        self.assertEqual(self.documents(), [])

    def test_what_is_no_regular_file_gives_no_key_and_the_check_scans(self) -> None:
        self.populate()
        pipe = self.directory / "pipe"
        os.mkfifo(pipe)
        (self.directory / "folder").mkdir()
        for name, target in (("a device", "/dev/null"), ("a directory", self.directory / "folder"),
                             ("a pipe", pipe)):
            with self.subTest(target=name):
                self.restore()
                # A file no rule reads: what the key alone makes of it (the scan's own reading of such a file is the
                # scan's, the same with a store or without).
                self.repository.write("core/tjm.json", {**MAPPINGS["core/tjm.json"], "other.bin": {"jobs": []}})
                os.symlink(target, self.repository.root / "core/other.bin")
                if name != "a pipe":  # whose reader without a writer would wait for one
                    with self.assertRaises(tree_check_memo.KeyUnavailable):
                        self.key()
                scanned = self.kept(timeout=120)
                self.assertEqual(scanned.returncode, 0, scanned.stdout + scanned.stderr)
                self.assertEqual(scanned.stdout, self.command().stdout)
                self.assertEqual(self.documents(), [])
                [line] = self.refusal(scanned)
                self.assertIn("core/other.bin is no regular file", line)

    def test_an_entry_that_goes_while_the_key_is_read_is_a_change_of_the_tree_and_says_so(self) -> None:
        # Simulates another gate job deleting a listed file or walked dir mid-keying, then restoring
        # it before the scan runs so the scan sees the listed tree.
        # Both key readings and changes between them must refuse to keep a pass and report the tree
        # change.
        self.populate()
        root = os.path.realpath(self.repository.root)
        tool, extra_dir = Path(root, "core/tool.py"), Path(root, "tests/vm/extra_pkg")
        real_regular, real_scandir = tree_check_memo._Reading.regular, os.scandir

        def going(name: str, reading: int):
            seen = []

            def regular(self_, path, what, link=None, **options):
                if name != "file" or path != os.fspath(tool):
                    return real_regular(self_, path, what, link, **options)
                seen.append(path)
                if len(seen) != reading:
                    return real_regular(self_, path, what, link, **options)
                content = tool.read_bytes()
                tool.unlink()
                try:
                    return real_regular(self_, path, what, link, **options)
                finally:
                    atomic_file.write_bytes(tool, content)

            def scandir(*arguments, **options):
                walked = sys._getframe(1).f_code.co_name == "unlisted"
                if name != "directory" or not walked or os.fspath(arguments[0]) != os.fspath(extra_dir):
                    return real_scandir(*arguments, **options)
                seen.append(arguments[0])
                if len(seen) != reading:
                    return real_scandir(*arguments, **options)
                extra_dir.rmdir()
                try:
                    return real_scandir(*arguments, **options)
                finally:
                    extra_dir.mkdir()

            return (mock.patch.object(tree_check_memo._Reading, "regular", regular),
                    mock.patch.object(os, "scandir", scandir))

        for name, reading in (("file", 1), ("directory", 1), ("file", 2), ("directory", 2)):
            with self.subTest(gone=name, reading=reading):
                self.restore()
                extra_dir.mkdir(exist_ok=True)
                errors = io.StringIO()
                first, second = going(name, reading)
                with self.in_process() as kept, first, second, contextlib.redirect_stderr(errors):
                    status, output = self.check_in_process(kept)
                self.assertEqual(status, 0, output + errors.getvalue())
                self.assertEqual(self.documents(), [])
                said = [line for line in errors.getvalue().splitlines() if line.startswith("Tree check: no")]
                self.assertEqual(len(said), 1, errors.getvalue())
                self.assertTrue(said[0].startswith("Tree check: no pass was kept for this tree: "), said)
                self.assertTrue(said[0].endswith("the tree changed while it was checked."), said)
                self.assertIn("core/tool.py" if name == "file" else "tests/vm/extra_pkg", said[0])
                self.assertTrue((kept.refused or "").endswith("the tree changed while it was checked"), kept.refused)

    def test_runtime_vm_cache_and_artifacts_dirs_do_not_refuse_keeping_a_pass(self) -> None:
        self.populate()
        self.ignore("tests/vm/cache/\ntests/vm/artifacts/")
        root = Path(os.path.realpath(self.repository.root))
        (root / "tests/vm/cache").mkdir(parents=True, exist_ok=True)
        (root / "tests/vm/artifacts").mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(root / "tests/vm/cache/guest.stamp", "v1\n")
        first = self.assert_passed(self.kept())
        self.assertEqual(self.refusal(first), [], first.stderr)
        self.assertEqual(len(self.documents()), 1, first.stderr)
        atomic_file.write_text(root / "tests/vm/cache/guest.stamp", "v2\n")
        atomic_file.write_text(root / "tests/vm/artifacts/run.log", "log\n")
        self.assert_kept_hit(self.kept())

    def test_a_check_that_only_takes_says_no_kept_pass_was_taken_when_its_take_is_refused(self) -> None:
        self.populate()
        refused = "core/tool.py changed once the check had begun"
        errors = io.StringIO()
        with self.in_process(), mock.patch.object(tree_check_memo, "_changed_since_start", return_value=refused), \
                contextlib.redirect_stderr(errors):
            for takes in (True, False):
                status, output = self.check_in_process(tree_check_memo.KeptPasses(
                    self.store, by="a test", environment=self.environment, takes=takes))
                self.assertEqual(status, 0, output)
        self.assertEqual([line for line in errors.getvalue().splitlines() if line.startswith("Tree check: no")],
                         [f"Tree check: no kept pass was taken for this tree: {refused}.",
                          f"Tree check: no pass was kept for this tree: {refused}."])

    def test_concurrent_scans_serialize_on_the_stores_scan_slot_and_reuse_a_kept_pass(self) -> None:
        import fcntl
        import threading
        import test_jobs

        self.populate()
        second_root = self.populate_extra("checkout-two", extra_mappings={"other.md": {"jobs": []}},
                                          extra_files={"other.md": "second tree\n"}).root
        real_scan = test_jobs.tree_problems
        orig_slot = tree_check_memo.KeptPasses.scan_slot
        count_guard = threading.Lock()

        def run_pair(first: tuple[str, Path], second: tuple[str, Path], scan_fn,
                     entered: threading.Event, waiter_ready: threading.Event,
                     release: threading.Event) -> tuple[dict[str, int], str]:
            results: dict[str, int] = {}

            @contextlib.contextmanager
            def observed_slot(kept_self):
                if entered.is_set():
                    waiter_ready.set()
                with orig_slot(kept_self):
                    yield

            def run_check(label: str, target_root: Path) -> None:
                kept = tree_check_memo.KeptPasses(self.store, by=label, environment=self.environment)
                results[label] = test_jobs.check(target_root, processes=1, kept=kept)

            output = io.StringIO()
            with self.in_process(), contextlib.redirect_stdout(output), \
                    mock.patch.object(test_jobs, "tree_problems", side_effect=scan_fn), \
                    mock.patch.object(tree_check_memo.KeptPasses, "scan_slot", observed_slot):
                t1 = threading.Thread(target=run_check, args=first)
                t2 = threading.Thread(target=run_check, args=second)
                t1.start()
                entered.wait()
                t2.start()
                waiter_ready.wait()
                release.set()
                t1.join()
                t2.join()
            return results, output.getvalue()

        # 1. Two concurrent misses on the same tree: #1 scans and keeps the pass while holding `.scan.lock`;
        # #2 waits on the slot, then double-checks `kept.passed` and reuses #1's pass without scanning.
        scan_entered, release_first, waiter_waiting = threading.Event(), threading.Event(), threading.Event()
        scan_lock_contended = False
        scan_count = 0

        def gated_scan(*args, **kwargs):
            nonlocal scan_count, scan_lock_contended
            with count_guard:
                scan_count += 1
            lock_path = self.store / tree_check_memo.DIRECTORY / tree_check_memo.SCAN_LOCK
            probe_fd = os.open(lock_path, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
            try:
                try:
                    fcntl.flock(probe_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    scan_lock_contended = True
                else:
                    fcntl.flock(probe_fd, fcntl.LOCK_UN)
            finally:
                os.close(probe_fd)
            scan_entered.set()
            release_first.wait()
            return real_scan(*args, **kwargs)

        results, shared_output = run_pair(
            ("first", self.repository.root), ("second", self.repository.root),
            gated_scan, scan_entered, waiter_waiting, release_first)
        self.assertTrue(scan_lock_contended, "scan_slot must hold an exclusive flock during tree_problems")
        self.assertEqual(scan_count, 1, "second check on identical tree must take the pass kept by the first")
        self.assertEqual(results["first"], 0, shared_output)
        self.assertEqual(results["second"], 0, shared_output)
        self.assertEqual(shared_output.count("Tree check: kept pass"), 1, shared_output)

        # 2. Two concurrent misses on distinct trees serialize without overlap (`max_active == 1`).
        third_root = self.populate_extra("checkout-three", extra_mappings={"third.md": {"jobs": []}},
                                         extra_files={"third.md": "third tree\n"}).root
        active = max_active = distinct_scans = 0
        first_in, second_waiting, allow_distinct = threading.Event(), threading.Event(), threading.Event()

        def tracking_scan(*args, **kwargs):
            nonlocal active, max_active, distinct_scans
            with count_guard:
                active += 1
                max_active = max(max_active, active)
                distinct_scans += 1
                is_first = distinct_scans == 1
            try:
                if is_first:
                    first_in.set()
                    allow_distinct.wait()
                return real_scan(*args, **kwargs)
            finally:
                with count_guard:
                    active -= 1

        results, distinct_output = run_pair(
            ("two", second_root), ("three", third_root),
            tracking_scan, first_in, second_waiting, allow_distinct)
        self.assertEqual(max_active, 1, "distinct trees sharing a store must not overlap scans")
        self.assertEqual(distinct_scans, 2)
        self.assertEqual(results["two"], 0, distinct_output)
        self.assertEqual(results["three"], 0, distinct_output)

    def test_scan_slot_publishes_only_the_acquiring_gate_and_still_keeps_its_pass(self) -> None:
        import lock_context

        self.populate()
        environment = dict(self.environment, SEEDDESK_SDSCHEDULER_CHAT_ID="a" * 32,
                           SEEDDESK_GATE_ATTEMPT_ID="b" * 32)
        self.assert_kept_miss(self.kept(environment=environment))
        directory = self.store / tree_check_memo.DIRECTORY
        lock = directory / tree_check_memo.SCAN_LOCK
        label = directory / tree_check_memo.SCAN_GATE
        context = lock_context.read_context(lock)
        self.assertEqual(context["purpose"], "acceptance_cpu_work")
        self.assertEqual(context["provenance"], "fork_inherited_process_tree_origin")
        self.assertEqual(json.loads(label.read_bytes()), {
            "nonce": context["nonce"], "chat_id": "a" * 32, "attempt_id": "b" * 32})
        self.assert_kept_hit(self.kept())
        self.assertEqual(lock_context.read_context(lock), context)
        label.unlink()
        with tree_check_memo.KeptPasses(self.store, by="test", environment=dict(
                environment, SEEDDESK_GATE_ATTEMPT_ID="not an attempt")).scan_slot():
            self.assertFalse(label.exists())
            self.assertNotEqual(lock_context.read_context(lock)["nonce"], context["nonce"])

    def test_unwritable_or_non_regular_scan_lock_falls_back_to_scanning_unlocked(self) -> None:
        self.populate()
        # Subprocess check keeps its pass normally with `.scan.lock` allowed by the guard.
        kept_run = self.assert_passed(self.kept())
        self.assertEqual(self.refusal(kept_run), [])
        self.assertEqual(len(self.documents()), 1)

        # A FIFO or symlink at `.scan.lock` never blocks or fails the check.
        for kind in ("fifo", "symlink"):
            with self.subTest(kind=kind):
                store = self.directory / f"store-{kind}"
                locks_dir = store / tree_check_memo.DIRECTORY
                locks_dir.mkdir(parents=True)
                lock_path = locks_dir / tree_check_memo.SCAN_LOCK
                if kind == "fifo":
                    os.mkfifo(lock_path)
                else:
                    target = self.directory / "lock-target"
                    atomic_file.write_text(target, "")
                    os.symlink(target, lock_path)
                self.assert_passed(self.kept(store=store))

        ro_store = self.directory / "store-readonly"
        (ro_store / tree_check_memo.DIRECTORY).mkdir(parents=True)
        (ro_store / tree_check_memo.DIRECTORY).chmod(0o555)
        self.addCleanup((ro_store / tree_check_memo.DIRECTORY).chmod, 0o755)
        self.assert_passed(self.kept(store=ro_store))

        # A take-only check (`--take-only`) never creates the store directory or `.scan.lock`.
        absent_store = self.directory / "store-take-only-absent"
        self.assert_passed(self.kept("--take-only", store=absent_store))
        self.assertFalse(absent_store.exists())


class KeyTests(MemoTestCase):

    def clone(self, name: str) -> Path:
        (self.directory / name).mkdir()
        repository = fixtures.Repository(self.directory / name)
        repository.write("app/seeddesk-app.toml", 'id = "app"\n')
        repository.commit("an app")
        return repository.root

    def test_every_input_of_the_verdict_is_held(self) -> None:
        self.populate()
        first = self.repository.git("rev-parse", "HEAD")
        self.repository.write("README.md", "readme, second\n")
        self.repository.commit("second")
        self.ignore("ignored*", "*.pyc", "*.so", "loose/")
        base = self.key()
        # Run by this repository's scripts, the check of another checkout keys their files too.
        self.assertGreater(base.document["checker"]["files"], 0)
        clone = self.clone("our-apps")
        other_checker = self.clone("checker")
        repositories = (HostRepository("our-apps", clone, None),)

        variants = {"composed": self.composed_key(repositories)}
        atomic_file.write_text(clone / "app/seeddesk-app.toml", 'id = "app"\nname = "App"\n')
        variants["a composed repository's file"] = self.composed_key(repositories)
        repositories = (HostRepository("our-apps", clone, "a" * 40),)
        variants["a composed repository's base"] = self.composed_key(repositories)
        variants["the base"] = tree_check_memo.key(self.repository.root, test_job_model.WorkingTree(self.repository.root),
                                                   environment={**self.environment, "SEEDDESK_GATE_BASE_OID": first})
        variants["another checker"] = self.key(checker=other_checker)
        atomic_file.write_text(other_checker / "app/seeddesk-app.toml", 'id = "checker"\n')
        variants["another checker's file"] = self.key(checker=other_checker)
        with mock.patch.object(sys, "version", sys.version + " (another build)"):
            variants["the interpreter"] = self.key()
        with mock.patch.object(tree_check_memo, "MEMO_FORMAT", tree_check_memo.MEMO_FORMAT + 1):
            variants["the format"] = self.key()
        # What the check imports from below scripts/ and tests/vm/ although the tree does not list it.
        for path, content in (("scripts/ignored_module.py", "X = 1\n"), ("tests/vm/ignored_helper.pyc", "x"),
                              ("tests/vm/vm_acceptance/ignored_native.so", "x")):
            self.repository.write(path, content)
            self.assertNotIn(path, test_job_model.WorkingTree(self.repository.root).files())
            variants[f"an unlisted {path}"] = self.key()
            self.repository.write(path, content + content)
            variants[f"an unlisted {path}, changed"] = self.key()
            self.repository.delete(path)
        (self.repository.root / "scripts/loose").mkdir()
        variants["an unlisted directory a package could be"] = self.key()
        (self.repository.root / "scripts/loose").rmdir()
        # What no import reads: ignored files elsewhere, and names no import can have.
        self.repository.write("ignored-output.txt", "x\n")
        self.repository.write("scripts/ignored-copy.py", "x\n")
        self.assertEqual(self.key().digest, base.digest)
        (self.repository.root / "core/lib.rs").chmod(0o755)
        variants["an executable bit"] = self.key()
        os.symlink("lib.rs", self.repository.root / "core/link.rs")
        variants["a link"] = self.key()
        (self.repository.root / "core/link.rs").unlink()
        os.symlink("extra.rs", self.repository.root / "core/link.rs")
        variants["a link's target"] = self.key()
        atomic_file.write_text(self.repository.root / "README.md", "readme, third\n")
        variants["a file's content"] = self.key()
        digests = {name: key.digest for name, key in variants.items()}
        self.assertEqual(len(set(digests.values()) | {base.digest}), len(digests) + 1, digests)
        self.assertEqual(self.key(checker=self.repository.root).document["checker"], "tree")

    def test_the_base_is_the_one_the_check_compares_with(self) -> None:
        # The key holds the composed base it is handed, the one the check read once and compares with
        # (`gate_plan.composed_base`); a base whose trees cannot be read is none, as the check takes it.
        import gate_plan
        self.populate()
        first = self.repository.git("rev-parse", "HEAD")
        self.repository.write("README.md", "readme, second\n")
        self.repository.commit("second")
        declared = {**self.environment, "SEEDDESK_GATE_BASE_OID": first}
        read = gate_plan.composed_base(self.repository.root, declared, repositories=())
        self.assertEqual(read.commit, first)
        tree = test_job_model.WorkingTree(self.repository.root)
        handed = tree_check_memo.key(self.repository.root, tree, environment=self.environment, base=read)
        self.assertEqual(handed.digest, tree_check_memo.key(self.repository.root, tree, environment=declared).digest)
        self.assertEqual(tree_check_memo.key(self.repository.root, tree, environment=declared, base=None).digest,
                         self.key().digest)
        with mock.patch.object(gate_plan, "CommitTree", side_effect=test_job_model.ModelError("gone")):
            self.assertIsNone(gate_plan.composed_base(self.repository.root, declared, repositories=()))

    def test_a_repository_with_replacement_objects_gets_no_key(self) -> None:
        self.populate()
        first = self.repository.git("rev-parse", "HEAD")
        self.repository.write("README.md", "readme, second\n")
        second = self.repository.commit("second")
        self.assertEqual(self.kept().returncode, 0)
        self.assertEqual(len(self.documents()), 1)
        with self.assertRaises(tree_check_memo.KeyUnavailable):
            tree_check_memo.key(self.repository.root, test_job_model.WorkingTree(self.repository.root),
                                environment={**self.environment, "GIT_REPLACE_REF_BASE": "refs/elsewhere/"})
        self.repository.git("replace", first, second)
        with self.assertRaises(tree_check_memo.KeyUnavailable):
            self.key()
        self.assert_kept_miss(self.kept(), "a pass was taken by a key that cannot hold its base")
        self.assertEqual(len(self.documents()), 1)

    def test_the_key_holds_every_field_of_the_base_the_check_compares_with(self) -> None:
        # tree_check_memo.key hashes ComposedBase by commit, tree, and files without keying git
        # base-resolution calls (_git_declared).
        # Adding any field to ComposedBase introduces a new verdict input that the key must include
        # first.
        import dataclasses
        import gate_plan
        self.assertEqual({field.name for field in dataclasses.fields(gate_plan.ComposedBase)},
                         {"commit", "tree", "files"})

    def test_the_interpreters_flags_and_options_are_held(self) -> None:
        # `-O` strips assertions, and a rule may assert.
        self.populate()
        base = self.key()
        variants = {}
        # Every flag there is, as whatever reads sys.flags meanwhile (subprocess, git's runs) finds them all.
        flags = {name: getattr(sys.flags, name) for name in dir(sys.flags)
                 if not name.startswith("_") and not callable(getattr(sys.flags, name))}
        with mock.patch.object(sys, "flags", types.SimpleNamespace(**{**flags, "optimize": 2})):
            variants["-O"] = self.key()
        with mock.patch.object(sys, "warnoptions", ["error"]):
            variants["-W error"] = self.key()
        with mock.patch.dict(sys._xoptions, {"seeddesk-test": True}):
            variants["-X"] = self.key()
        with mock.patch.object(sys, "flags", types.SimpleNamespace(**{**flags, "utf8_mode": 0})), \
                mock.patch("locale.getencoding", return_value="latin-1"):
            variants["another text encoding"] = self.key()
        digests = {name: key.digest for name, key in variants.items()}
        self.assertEqual(len({base.digest, *digests.values()}), len(digests) + 1, digests)

    def test_a_composed_repository_with_replacement_objects_gives_no_key(self) -> None:
        # One blob id would read differently for different callers of the base.
        self.populate()
        clone = self.clone("our-apps")
        first = support.git(clone, "rev-parse", "HEAD")
        atomic_file.write_text(clone / "app/seeddesk-app.toml", 'id = "app"\nname = "App"\n')
        support.git(clone, "commit", "-qam", "second")
        second = support.git(clone, "rev-parse", "HEAD")
        repositories = (HostRepository("our-apps", clone, None),)
        self.composed_key(repositories)
        support.git(clone, "replace", first, second)
        with self.assertRaises(tree_check_memo.KeyUnavailable):
            self.composed_key(repositories)

    def test_whether_a_composed_repository_is_left_as_its_base_had_it_is_held(self) -> None:
        # The unused-dependency rule leaves out a repository whose checkout is clean and whose HEAD holds its base's
        # tree. Its working files alone cannot say that: here they are the same in both states.
        self.populate()
        clone = self.clone("our-apps")
        base = support.git(clone, "rev-parse", "HEAD")
        repositories = (HostRepository("our-apps", clone, base),)
        left_as_based = self.composed_key(repositories)
        manifest = clone / "app/seeddesk-app.toml"
        original = manifest.read_text()
        atomic_file.write_text(manifest, original + "# past the base\n")
        support.git(clone, "commit", "-qam", "past the base")
        atomic_file.write_text(manifest, original)
        self.assertEqual(manifest.read_text(), original)
        changed = self.composed_key(repositories)
        self.assertEqual(left_as_based.document["repositories"][0]["digest"], changed.document["repositories"][0]["digest"])
        self.assertNotEqual(left_as_based.digest, changed.digest)

    def test_the_scan_decides_by_the_answer_the_key_holds_whatever_git_answers_meanwhile(self) -> None:
        # Guards against an A-B-A HEAD/index reset on a composed repo between key readings (key sees
        # "changed", scan sees "left as based", second key sees "changed").
        # The check queries git once and passes that answer to both key readings and
        # unused_dependencies.
        import unused_dependencies
        self.populate()
        changed, left = frozenset(), frozenset({"our-apps"})

        def findings(files, read_many, manifests, unchanged):
            return [] if "our-apps" in unchanged else [("our-apps/Cargo.toml", "serde is never used", "a rule")]

        def checked(answers: list, kept) -> tuple[int, str]:
            remaining = iter(answers)
            with mock.patch.object(unused_dependencies, "tree_findings", findings), \
                    mock.patch.object(unused_dependencies, "unchanged_repositories",
                                      side_effect=lambda tree: next(remaining, changed)):
                return self.check_in_process(kept)

        with self.in_process() as kept:
            checked([changed, left, changed], kept)
            taken, output = checked([], kept)
            plain, _ = checked([], None)
        self.assertEqual(plain, 1, "the tree as it stands fails")
        self.assertEqual(taken, plain, output)
        self.assertEqual(self.documents(), [])

    def test_an_interpreter_that_cannot_be_read_gives_no_key(self) -> None:
        self.populate()
        with mock.patch.object(tree_check_memo, "PROBE_INTERPRETER", os.fspath(self.directory / "no-python")), \
                self.assertRaises(tree_check_memo.KeyUnavailable):
            self.key()

    def test_what_cannot_be_read_gives_no_key_and_the_check_scans(self) -> None:
        self.populate()
        locked = self.repository.root / "core/locked.rs"
        atomic_file.write_text(locked, "fn locked() {}\n")
        locked.chmod(0)
        self.addCleanup(locked.chmod, 0o644)
        with self.assertRaises(tree_check_memo.KeyUnavailable):
            self.key()
        with self.in_process() as kept:
            self.assertIsNone(kept.key(self.repository.root, test_job_model.WorkingTree(self.repository.root)))


class CodeTests(MemoTestCase):

    @staticmethod
    def _fake_module(name: str, origin: str, loader: object = None) -> types.ModuleType:
        module = types.ModuleType(name)
        module.__spec__ = machinery.ModuleSpec(name, loader, origin=origin)
        return module

    def loaded(self, path: str, compiled: str | None) -> types.ModuleType:
        """A module of the checkout as the check's loader leaves it: compiled from a source of that digest, or,
        with none, loaded some other way."""
        loader = types.SimpleNamespace() if compiled is None else types.SimpleNamespace(compiled_source=compiled)
        return self._fake_module("fixture_module", os.path.realpath(self.repository.root / path), loader)

    def test_a_module_is_held_to_the_source_the_key_read(self) -> None:
        self.populate()
        source = (self.repository.root / "core/tool.py").read_bytes()
        refused = tree_check_memo._code_refused
        checkouts = (self.repository.root,)
        for name, module, changed in (
                ("compiled from the source the key read", self.loaded("core/tool.py", hashlib.sha256(source).hexdigest()),
                 False),
                ("compiled from a source changed since", self.loaded("core/tool.py", hashlib.sha256(source).hexdigest()),
                 True),
                ("loaded from bytecode", self.loaded("core/tool.py", None), False),
                ("from a file the key never read", self.loaded("core/absent.py", hashlib.sha256(b"").hexdigest()),
                 False)):
            with self.subTest(module=name), mock.patch.dict(sys.modules, {"fixture_module": module}):
                if changed:
                    self.repository.write("core/tool.py", PASSING_TOOL)
                reason = refused(self.key().observed, checkouts)
                if name == "compiled from the source the key read":
                    self.assertIsNone(reason)
                else:
                    self.assertIsNotNone(reason)
                    self.assertIn("fixture_module", reason)
                self.restore()

    def test_a_module_loaded_from_outside_the_standard_library_and_the_checkouts_refuses(self) -> None:
        # An extension module from a package directory loads with no open the guard could note.
        self.populate()
        observed = self.key().observed
        library = os.path.realpath(os.path.dirname(os.__file__)) + os.sep
        module = self._fake_module("fixture_package", "/usr/lib/python3/dist-packages/fixture_package.so")
        standard = self._fake_module("fixture_standard", library + "fixture_standard.py")
        packaged = self._fake_module("fixture_packaged", library + "dist-packages/fixture_packaged.py")
        # What `guard` reads as the check begins: the standard library, and the package directories below it.
        began = (mock.patch.object(tree_check_memo, "_HOST", (library,), create=True),
                 mock.patch.object(tree_check_memo, "_PACKAGES", (library + "dist-packages" + os.sep,
                                                                 library + "site-packages" + os.sep), create=True))

        def refused(modules: dict, startup: frozenset) -> str | None:
            with mock.patch.dict(sys.modules, modules, clear=True), began[0], began[1], \
                    mock.patch.object(tree_check_memo, "_startup_modules", startup, create=True):
                return tree_check_memo._code_refused(observed, (self.repository.root,))

        self.assertIsNone(refused({"fixture_standard": standard}, frozenset()))
        self.assertIn("fixture_package", refused({"fixture_package": module}, frozenset()) or "")
        self.assertIn("fixture_packaged", refused({"fixture_packaged": packaged}, frozenset()) or "")
        self.assertIsNone(refused({"fixture_package": module}, frozenset({"fixture_package"})),
                          "a module the interpreter loaded before the check began is the interpreter's")

    def test_a_built_in_or_frozen_module_names_no_file_wherever_the_check_runs(self) -> None:
        # Their origin is a word, not a path: run in the checkout, as every gate's check is, it names no file there.
        self.populate()
        observed = self.key().observed
        modules = {
            "fixture_built_in": self._fake_module("fixture_built_in", "built-in"),
            "fixture_frozen": self._fake_module("fixture_frozen", "frozen"),
        }
        with mock.patch.dict(sys.modules, modules, clear=True), \
                mock.patch.object(os, "getcwd", return_value=os.path.realpath(self.repository.root)):
            reason = tree_check_memo._code_refused(observed, (self.repository.root,))
        self.assertIsNone(reason)

    def test_the_check_programs_begin_alike(self) -> None:
        # `test_jobs.py` and `flake_gate.py` each begin by installing the loader `_code_refused` reads, and then the
        # guard: the check of `test_jobs.py` notes what it reads, the Flake Gate's, which only takes a pass, nothing.
        def beginning(name: str) -> tuple[str, str]:
            text = (ROOT / "scripts" / name).read_text()
            start = text.index('if __name__ == "__main__" and __spec__ is None:')
            searched = "    sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))\n"
            guarded = text.index(searched, start) + len(searched)
            end = text.index("    raise SystemExit(0)\n", start)
            return (text[start:guarded].replace(name.removesuffix(".py"), "PROGRAM").replace(
                "`scripts/test_jobs.py` begins", "OTHER begins").replace("`scripts/flake_gate.py` begins", "OTHER begins"),
                    text[guarded:end])

        (first, checked), (second, taking) = beginning("test_jobs.py"), beginning("flake_gate.py")
        self.assertIn(f"self.{tree_check_memo.COMPILED_SOURCE} = hashlib.sha256(data).hexdigest()", first)
        self.assertEqual(first.replace("    import tempfile\n", ""), second)
        self.assertIn("    tree_check_memo.guard()\n", checked)
        self.assertIn("    tree_check_memo.guard(notes=False)\n", taking)


# Hooks wall/monotonic clocks, date, hostname, and user lookups before startup across the check and
# forked workers (even pre-bound names),
# raising in check code while letting stdlib internal calls (import timestamps, subprocess timeout
# waits) pass.
REFUSING = r'''
import datetime, getpass, os, platform, runpy, socket, sys, time
scripts = sys.argv[1]
checked = os.path.realpath(sys.argv[3])


class Refused(RuntimeError):
    pass


def the_checks(frame):
    name = os.path.realpath(frame.f_code.co_filename)
    return name.startswith((scripts + os.sep, checked + os.sep))


def refusing(original):
    def stand_in(*arguments, **options):
        if the_checks(sys._getframe(1)):
            raise Refused(f"the tree check read {original.__name__}")
        return original(*arguments, **options)
    return stand_in


def refusing_class(original, names):
    def method(name):
        def stand_in(cls, *arguments, **options):
            if the_checks(sys._getframe(1)):
                raise Refused(f"the tree check read {original.__name__}.{name}")
            return getattr(original, name)(*arguments, **options)
        return classmethod(stand_in)
    return type(original.__name__, (original,), {name: method(name) for name in names})


for module, names in ((time, ("time", "time_ns", "monotonic", "monotonic_ns")), (socket, ("gethostname",)),
                      (platform, ("node",)), (os, ("uname", "getuid", "geteuid", "getlogin")),
                      (getpass, ("getuser",))):
    for name in names:
        setattr(module, name, refusing(getattr(module, name)))
datetime.datetime = refusing_class(datetime.datetime, ("now", "utcnow", "today"))
datetime.date = refusing_class(datetime.date, ("today",))
program = os.path.join(scripts, "test_jobs.py")
sys.argv[0:2] = [program]
runpy.run_path(program, run_name="__main__")
'''


class CallerTests(MemoTestCase):

    def polluted(self) -> dict:
        elsewhere = self.directory / "elsewhere"
        (elsewhere / "home").mkdir(parents=True)
        (elsewhere / "tmp").mkdir()
        return {**self.environment, "HOME": os.fspath(elsewhere / "home"), "TMPDIR": os.fspath(elsewhere / "tmp"),
                "TMP": os.fspath(elsewhere / "tmp"), "TEMP": os.fspath(elsewhere / "tmp"),
                "LANG": "de_DE.UTF-8", "LC_ALL": "C", "LANGUAGE": "de", "LINES": "7", "COLUMNS": "13",
                "USER": "somebody-else", "LOGNAME": "somebody-else", "SHELL": "/bin/false", "TERM": "dumb",
                "XDG_RUNTIME_DIR": os.fspath(elsewhere), "PYTHONHASHSEED": "7", "PYTHONPATH": os.fspath(elsewhere),
                "SEEDDESK_PROOF_STORE": os.fspath(elsewhere / "no-store"), "SEEDDESK_RUN_ID": "another-run",
                "SEEDDESK_PERFORMANCE": os.fspath(elsewhere), "SEEDDESK_RUNTIME_LAYOUT": "another",
                "SEEDDESK_SESSION_CONTROL_NOTIFY": os.fspath(elsewhere), "SEEDDESK_OPEN_HELPER": "/bin/false"}

    def test_a_pass_one_caller_kept_is_the_verdict_another_reaches(self) -> None:
        self.populate()
        polluted = self.polluted()
        self.assert_passed(self.kept())
        self.assert_kept_hit(self.kept(environment=polluted, cwd=Path("/")), "the other caller computed another key")
        for tree in ("passing", "failing"):
            with self.subTest(tree=tree):
                if tree == "failing":
                    self.repository.write("core/tool.py", IN_PLACE)
                plain = self.kept(store=self.directory / f"{tree}-plain")
                elsewhere = self.kept(store=self.directory / f"{tree}-elsewhere", environment=polluted, cwd=Path("/"))
                self.assertEqual((elsewhere.returncode, elsewhere.stdout), (plain.returncode, plain.stdout))
                self.assertEqual(plain.returncode, 0 if tree == "passing" else 1, plain.stdout + plain.stderr)

    def test_the_verdict_reads_no_clock_host_name_or_user(self) -> None:
        self.populate()
        refusing = [sys.executable, "-I", "-B", "-c", REFUSING, os.fspath(private_checker() / "scripts")]
        plain = self.command()
        refused = self.command(program=refusing)
        self.assertEqual((refused.returncode, refused.stdout), (plain.returncode, plain.stdout), refused.stderr)
        self.assertEqual(self.kept().returncode, 0)
        taken = self.assert_passed(self.kept(program=refusing))
        self.assertEqual(len(self.kept_line(taken)), 1, taken.stdout)
        self.repository.write("core/tool.py", IN_PLACE)
        plain = self.command("--all")
        refused = self.kept("--all", program=refusing)
        self.assertEqual((refused.returncode, refused.stdout), (plain.returncode, plain.stdout), refused.stderr)
        self.assertIn(REFUSED_WRITE, refused.stdout)


# The check of a tree, as every gate runs it, but changing one file of its checker the moment it lists the tree it
# checks: after it imported every module it runs, before it reads its key.
WHILE_STARTING = r"""
import os, runpy, sys
program, target = sys.argv[1], sys.argv[2]
done = []
def hook(event, arguments):
    if not done and event == "subprocess.Popen" and "ls-files" in [str(part) for part in arguments[1] or ()]:
        done.append(True)
        descriptor = os.open(target, os.O_WRONLY | os.O_APPEND)
        os.write(descriptor, b"# changed as the check began\n")
        os.close(descriptor)
sys.addaudithook(hook)
sys.argv[0:3] = [program]
runpy.run_path(program, run_name="__main__")
"""


class StartTests(MemoTestCase):
    """A file the check read before its key's first reading (a rule reads one as it is imported) is held to the
    moment the check began: changed since, the check takes and keeps nothing."""

    def test_a_file_changed_once_the_check_had_begun_takes_and_keeps_nothing(self) -> None:
        self.populate()
        # The check's private bytecode directory, made as its program begins, before it imports anything.
        began = tempfile.mkdtemp(dir=self.directory)
        with mock.patch.object(sys, "pycache_prefix", began), \
                mock.patch.object(tree_check_memo, "_code_refused", return_value=None, create=True), \
                mock.patch.object(tree_check_memo, "_inputs_refused", return_value=None, create=True):
            kept = tree_check_memo.KeptPasses(self.store, by="a test", environment=self.environment)
            unchanged = kept.key(self.repository.root, test_job_model.WorkingTree(self.repository.root))
            self.assertIsNotNone(unchanged, "nothing changed since the check began")
            self.repository.write("core/tool.py", PASSING_TOOL)
            self.assertIsNone(kept.key(self.repository.root, test_job_model.WorkingTree(self.repository.root)))

    def test_the_check_began_when_its_guard_was_installed_whatever_moves_its_bytecode_directory_later(self) -> None:
        self.populate()
        began = tempfile.mkdtemp(dir=self.directory)
        started = os.stat(began).st_ctime_ns
        self.repository.write("core/tool.py", PASSING_TOOL)
        atomic_file.write_text(Path(began) / "later", "x\n")
        with mock.patch.object(sys, "pycache_prefix", began), \
                mock.patch.object(tree_check_memo, "_began", started, create=True):
            reason = tree_check_memo._changed_since_start(self.key().observed)
        self.assertIn("core/tool.py changed once the check had begun", reason or "")

    def test_a_file_a_rule_read_as_it_was_imported_and_changed_before_the_key_keeps_nothing(self) -> None:
        # A file under scripts/ not imported as a module by the check changes after the check began and before
        # the key reads it, so both readings of the key see the new file while the start guard detects the change.
        self.populate()
        checker = self.copied_checker()
        target = checker / "scripts/flake_hunt.py"
        starting = [sys.executable, "-I", "-B", "-c", WHILE_STARTING, os.fspath(checker / "scripts/test_jobs.py"),
                    os.fspath(target)]
        changed = self.assert_passed(self.kept(program=starting))
        [line] = self.refusal(changed)
        self.assertIn("scripts/flake_hunt.py changed once the check had begun", line)
        self.assertTrue(target.read_text().endswith("# changed as the check began\n"))
        self.assertEqual(self.documents(), [], "a pass was kept for scripts its scan had not run")
        self.assert_passed(self.kept(program=self.checker_program(checker)))
        self.assertEqual(len(self.documents()), 1, "a check that began after the change keeps its pass")


def _wrap_findings(body: str, imports: str = "") -> str:
    prefix = f"\n\n{imports}\n" if imports else "\n\n"
    indented = "\n".join(f"    {line}" for line in body.splitlines())
    return f"{prefix}_findings_before = findings\n\n\ndef findings(path, content):\n{indented}\n    return _findings_before(path, content)\n"


OUTSIDE = {
    "a read while it reads a file": _wrap_findings('with open({outside!r}, "rb") as stream:\n    stream.read()'),
    "a read as it is imported": '\n\nwith open({outside!r}, "rb") as _stream:\n    _stream.read()\n',
    "a git command whose answer the key does not hold": _wrap_findings(
        '_subprocess.run(["git", "-C", _os.getcwd(), "log", "-1"], check=False, capture_output=True)',
        "import os as _os\nimport subprocess as _subprocess"),
    "git asked for HEAD": _wrap_findings(
        '_subprocess.run(["git", "-C", _os.getcwd(), "rev-parse", "HEAD"], check=False, capture_output=True)',
        "import os as _os\nimport subprocess as _subprocess"),
    "a program it runs": _wrap_findings(
        '_subprocess.run(["true"], check=True)',
        "import subprocess as _subprocess"),
    "git asked for HEAD by the repository's own helper": _wrap_findings(
        "try:\n    _pending.head_commit(_os.getcwd())\nexcept _pending.PendingError:\n    pass",
        "import os as _os\nimport gate_plan as _pending"),
    "a listing of the tree a rule makes itself": _wrap_findings(
        "_model.WorkingTree(_Path(_os.getcwd()))",
        "import os as _os\nfrom pathlib import Path as _Path\nimport test_job_model as _model"),
    "a read of the kernel's own files": _wrap_findings('with open("/proc/uptime", "rb") as stream:\n    stream.read()'),
    "the same process stat read by a rule": _wrap_findings(
        'with open("/proc/%d/stat" % _os.getpid(), "rb") as stream:\n    stream.read()', "import os as _os"),
    "a read below the standard library's package directory": _wrap_findings(
        'try:\n    open(_os.path.join(_os.path.dirname(_os.__file__), "dist-packages", "seeddesk_absent.py"), "rb").close()\n'
        "except OSError:\n    pass",
        "import os as _os"),
    "a read of another part of the proof store": _wrap_findings('with open({proof!r}, "rb") as stream:\n    stream.read()'),
    "an extension module a scan worker loads from outside": _wrap_findings(
        "_util.module_from_spec(_util.spec_from_file_location({module!r}, {extension!r}))",
        "import importlib.util as _util"),
}


class OutsideInputTests(MemoTestCase):

    def outside_extension(self) -> tuple[str, str]:
        from importlib import util
        for name in ("_json", "_lzma", "_bz2", "_decimal", "_ctypes", "_sqlite3"):
            origin = getattr(util.find_spec(name), "origin", None)
            if origin and os.path.isfile(origin):
                copy = self.directory / "outside-modules" / os.path.basename(origin)
                copy.parent.mkdir(exist_ok=True)
                shutil.copyfile(origin, copy)
                return name, os.fspath(copy)
        self.fail("the standard library holds none of these extension modules as a file")

    def test_a_rule_reading_or_running_outside_its_key_keeps_nothing_and_says_why(self) -> None:
        self.populate()
        outside = self.directory / "outside-input.txt"
        atomic_file.write_text(outside, "what a host might hold\n")
        # A proof of the store the check keeps its passes in, outside their own directory.
        proof = self.store / "jobs/some-proof.json"
        proof.parent.mkdir(parents=True)
        atomic_file.write_text(proof, "{}\n")
        module, extension = self.outside_extension()
        expected = {
            "a program it runs": "it ran true",
            "a git command whose answer the key does not hold": "it ran git log -1",
            "git asked for HEAD": "it ran git rev-parse HEAD",
            "git asked for HEAD by the repository's own helper": "it ran git rev-parse --verify HEAD^{commit}",
            "a listing of the tree a rule makes itself": "it ran git ls-files -z --cached --others --exclude-standard",
            "a read of the kernel's own files": "it read /proc/uptime",
            "the same process stat read by a rule": "it read /proc/",
            "a read below the standard library's package directory": "dist-packages/seeddesk_absent.py",
            "a read of another part of the proof store": f"it read {proof}",
            "an extension module a scan worker loads from outside": f"it loaded {extension}",
        }
        for case, text in OUTSIDE.items():
            with self.subTest(case=case):
                # What an earlier case left, had it failed, a kept document above all, would decide this one.
                shutil.rmtree(self.directory / "checker", ignore_errors=True)
                shutil.rmtree(self.store / tree_check_memo.DIRECTORY, ignore_errors=True)
                checker = self.copied_checker()
                rule = checker / "scripts/atomic_writes_check.py"
                atomic_file.write_text(rule, rule.read_text() + text.format(
                    outside=os.fspath(outside), proof=os.fspath(proof), module=module, extension=extension))
                program = self.checker_program(checker)
                plain = self.command(program=program)
                kept = self.kept(program=program)
                self.assertEqual((kept.returncode, kept.stdout), (plain.returncode, plain.stdout), kept.stderr)
                self.assertEqual(plain.returncode, 0, plain.stdout + plain.stderr)
                self.assertEqual(self.documents(), [], case)
                [line] = self.refusal(kept)
                self.assertIn(expected.get(case, os.fspath(outside)), line)
                self.assertEqual(self.refusal(plain), [], "a check by hand keeps nothing and says nothing new")

    def test_a_gate_with_a_declared_base_and_composed_repositories_keeps_its_pass(self) -> None:
        # Models a chat/merge-manager gate resolving its base and composing asset repos whose git
        # calls are all keyed, so the pass is kept.
        # The fixture asset repo is empty so no tree rule rejects its files.
        base = self.populate()
        self.repository.git("branch", "chat-base", base)
        (self.directory / "our-apps").mkdir()
        apps = fixtures.Repository(self.directory / "our-apps")
        apps_base = apps.commit("empty")
        listed = support.write_host_repositories(self.directory / "host-input.json",
                                                 (("our-apps", apps.root, apps_base),))
        declarations = {
            "a merge-manager base": {"SEEDDESK_GATE_BASE_OID": base},
            "a Mutator base and branch": {"SEEDDESK_MUTATOR_WORKTREE": os.path.realpath(self.repository.root),
                                          "SEEDDESK_MUTATOR_BASE_OID": base, "SEEDDESK_MUTATOR_BASE_BRANCH": "chat-base"},
        }
        for case, declared in declarations.items():
            with self.subTest(case=case):
                store = self.directory / f"store-{case.split()[1]}"
                environment = {**self.environment, "SEEDDESK_APP_REPOSITORIES": os.fspath(listed), **declared}
                first = self.assert_passed(self.kept(store=store, environment=environment))
                self.assertEqual(self.refusal(first), [], first.stderr)
                self.assertEqual(len(self.documents(store)), 1, first.stderr)
                self.assert_kept_hit(self.kept(store=store, environment=environment))

    def test_a_linked_worktrees_gate_finds_its_own_base_and_keeps_its_pass(self) -> None:
        # Models a linked worktree (builder checkout or server job) finding its base via
        # gate_plan.private_worktree_base and the common git dir.
        # Because every git call in that search only identifies the keyed base, the gate keeps and
        # reuses the pass.
        base = self.populate()
        linked = support.add_worktree(self.repository.root, self.directory / "linked", detach=True, start_point=base)
        atomic_file.write_text(linked / "core/tool.py", "TOOL = 2\n")
        support.git(linked, "commit", "-q", "-am", "work")
        first = self.assert_passed(self.kept(root=linked))
        self.assertEqual(self.refusal(first), [], first.stderr)
        [document] = self.documents()
        self.assertEqual(support.read_json(document)["key"]["base"]["commit"], base)
        self.assert_kept_hit(self.kept(root=linked))

    def test_the_hosts_list_of_asset_repositories_is_no_outside_input(self) -> None:
        # A canonical gate composes the asset repositories the host lists in a file it names; the key holds each
        # repository by name, base and every file, so reading that list keeps a pass. Any other file is an outside
        # input.
        declaration = self.directory / "repositories.json"
        atomic_file.write_text(declaration, json.dumps({"schema": 1, "repositories": []}))
        noted = self.directory / "noted"
        atomic_file.write_text(noted, json.dumps(["read", os.fspath(declaration), ""]) + "\n")
        descriptor = os.open(noted, os.O_RDONLY)
        self.addCleanup(os.close, descriptor)
        with mock.patch.object(tree_check_memo, "_inputs", descriptor, create=True), \
                mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": os.fspath(declaration)}):
            self.assertIsNone(tree_check_memo._inputs_refused({}, self.store))
        with mock.patch.object(tree_check_memo, "_inputs", descriptor, create=True), \
                mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": ""}):
            self.assertIn(os.fspath(declaration), tree_check_memo._inputs_refused({}, self.store))

    def judged(self, *notes: list, observed: dict | None = None, facts: dict | None = None) -> str | None:
        noted = self.directory / f"noted-{len(list(self.directory.glob('noted-*')))}"
        atomic_file.write_text(noted, "".join(json.dumps(note) + "\n" for note in notes))
        descriptor = os.open(noted, os.O_RDONLY)
        self.addCleanup(os.close, descriptor)
        with mock.patch.object(tree_check_memo, "_inputs", descriptor, create=True), \
                mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": ""}):
            return tree_check_memo._inputs_refused(observed or {}, self.store / tree_check_memo.DIRECTORY,
                                                   facts or {})

    def test_the_guard_holds_only_its_own_places_to_be_no_input(self) -> None:
        standard = os.path.realpath(os.path.dirname(os.__file__))
        own = self.store / tree_check_memo.DIRECTORY / "a.json"
        self.assertIsNone(self.judged(["read", os.fspath(own), ""]))
        for target in ("/proc/uptime", "/proc/self/environ", os.fspath(self.store / "jobs/some-proof.json"),
                       f"{standard}/dist-packages/something.py", f"{standard}/site-packages/something.py"):
            with self.subTest(target=target):
                self.assertIn(target, self.judged(["read", target, ""]) or "")

    def test_a_listing_of_an_imported_directory_is_the_keys_or_the_import_systems_only(self) -> None:
        directory = os.fspath(self.directory / "scripts")
        observed = {directory: ("directory", (0, 0, 0, 0, 0, 0))}
        self.assertIsNone(self.judged(["list", directory, "key"], observed=observed))
        self.assertIn(directory, self.judged(["list", directory, ""], observed=observed) or "")

    def test_only_the_git_runs_whose_answers_the_key_holds_are_no_input(self) -> None:
        # Each declared run with the callers it has in the check (innermost first, as `_callers` records them): the
        # answers the key holds are those of the check's own readings, never the same command a rule runs.
        root, checkout = os.fspath(self.directory / "checkout"), os.fspath(self.directory / "our-apps")
        facts = {"root": root, "checker": root, "base": "b" * 40, "checkouts": {checkout: "c" * 40}}
        listing = ["ls-files", "-z", "--cached", "--others", "--exclude-standard"]
        working, commit = "test_job_model.py:WorkingTree.__init__", "test_job_model.py:CommitTree.__init__"
        check, main, composed = "test_jobs.py:check", "test_jobs.py:main", "test_job_model.py:with_repositories"
        resolved = ["gate_plan.py:resolve_base", "gate_plan.py:composed_base", check, main]
        found = ["gate_plan.py:private_worktree_base", *resolved]
        common = f"--git-dir={self.directory / 'checkout/.git'}"
        unused = "unused_dependencies.py:unchanged_repositories"
        declared = [
            ["git", root, listing, [working, check, main]],
            ["git", checkout, listing, [working, composed, check, main]],
            ["git", root, listing, [working, "tree_check_memo.py:KeptPasses.keep", check, main]],
            ["git", checkout, listing, [working, composed, "tree_check_memo.py:KeptPasses.keep", check]],
            ["git", root, listing, [working, "tree_check_memo.py:key", "tree_check_memo.py:KeptPasses.key", check]],
            ["git", root, ["for-each-ref", "--count=1", "--format=%(refname)", "refs/replace/"],
             ["tree_check_memo.py:_replacements", "tree_check_memo.py:key", "tree_check_memo.py:KeptPasses.key"]],
            ["git", root, ["ls-tree", "-r", "-z", "--full-tree", "b" * 40],
             [commit, "gate_plan.py:composed_base", check, main]],
            ["git", checkout, ["ls-tree", "-r", "-z", "--full-tree", "c" * 40],
             [commit, composed, "gate_plan.py:composed_base", check]],
            ["git", root, ["cat-file", "--batch"], ["test_job_model.py:CommitTree.read_many",
                                                    "test_job_model.py:CompositeTree.read_many"]],
            ["git", root, ["rev-parse", "--verify", "HEAD^{commit}"],
             ["gate_plan.py:_text", "gate_plan.py:head_commit", *resolved]],
            ["git", root, ["rev-parse", "--verify", "--quiet", f"{'b' * 40}^{{commit}}"],
             ["gate_plan.py:_text", "gate_plan.py:_commit", *resolved]],
            ["git", root, ["merge-base", "--is-ancestor", "a" * 40, "b" * 40], ["gate_plan.py:_succeeds",
                                                                                *resolved]],
            ["git", root, ["merge-base", "--all", "a" * 40, "refs/heads/main"],
             ["gate_plan.py:_newest_merge_base_above", *resolved]],
            ["git", root, ["rev-parse", "--absolute-git-dir"],
             ["gate_plan.py:_text", "gate_plan.py:is_linked_worktree", *found]],
            ["git", root, [common, "symbolic-ref", "--quiet", "HEAD"],
             ["gate_plan.py:primary_checkout_head", *found]],
            ["git", root, [common, "rev-parse", "--verify", "HEAD^{commit}"],
             ["gate_plan.py:_text", "gate_plan.py:primary_checkout_head", *found]],
            ["git", root, ["merge-base", "a" * 40, "b" * 40], found],
            ["git", checkout, ["rev-parse", "HEAD^{tree}", f"{'c' * 40}^{{tree}}"], [unused, check, main]],
            ["git", checkout, ["status", "--porcelain", "--untracked-files=normal"],
             ["test_job_model.py:repository_is_clean", unused, check, main]],
        ]
        for note in declared:
            with self.subTest(declared=note[2], callers=note[3]):
                self.assertIsNone(self.judged(note, facts=facts))
        rule, scan = "atomic_writes_check.py:findings", ["tree_scan.py:_work", "tree_scan.py:Scan.__enter__"]
        undeclared = [
            ["git", root, ["log", "-1"], [rule]],
            ["git", root, ["rev-parse", "HEAD"], [rule]],
            ["git", root, ["rev-parse", "--verify", "HEAD^{commit}"], [rule]],
            ["git", root, ["ls-tree", "-r", "-z", "--full-tree", "d" * 40], [commit, check]],
            ["git", os.fspath(self.directory), listing, [working, check, main]],
            ["git", root, ["status", "--porcelain", "--untracked-files=normal"],
             ["test_job_model.py:repository_is_clean", unused, check]],
            ["git", root, ["rev-parse", "--verify", "HEAD^{commit}"],
             ["gate_plan.py:_text", "gate_plan.py:head_commit", "probe_check.py:findings"]],
            ["git", root, ["rev-parse", "HEAD:README"], ["gate_plan.py:_text", rule, *scan]],
            ["git", root, ["merge-base", "--all", "HEAD", "refs/heads/master"],
             ["gate_plan.py:_newest_merge_base_above", rule, *scan]],
            ["git", root, ["rev-parse", "--verify", "HEAD^{commit}"],
             ["gate_plan.py:_text", "gate_plan.py:head_commit", "gate_plan.py:resolve_base",
              rule]],
            ["git", root, ["rev-parse", "--verify", "HEAD^{commit}"],
             ["gate_plan.py:_text", "gate_plan.py:head_commit", "gate_plan.py:resolve_base",
              "gate_plan.py:composed_base", rule, *scan]],
            # The common directory names the same repository, never another reason: what the primary checkout
            # stands on, or its history, asked by a rule.
            ["git", root, [common, "symbolic-ref", "--quiet", "HEAD"],
             ["gate_plan.py:primary_checkout_head", rule, *scan]],
            ["git", root, [common, "log", "-1"], found],
            ["git", root, [common, "rev-parse", "--verify", "HEAD^{commit}"],
             ["gate_plan.py:_text", "gate_plan.py:primary_checkout_head", rule]],
            # A listing, or the state of a composed repository, read again during the scan: by a rule, or by a step
            # of the check that reads them itself.
            ["git", root, listing, [working, rule, *scan]],
            ["git", root, listing, [working, "test_jobs.py:inventory_problems", "test_jobs.py:tree_problems", check]],
            ["git", checkout, ["rev-parse", "HEAD^{tree}", f"{'c' * 40}^{{tree}}"],
             [unused, "unused_dependencies.py:gated_findings", "test_jobs.py:unused_dependency_problems"]],
            ["git", checkout, ["status", "--porcelain", "--untracked-files=normal"],
             ["test_job_model.py:repository_is_clean", unused, "unused_dependencies.py:gated_findings"]],
            ["git", checkout, ["rev-parse", "HEAD^{tree}", f"{'c' * 40}^{{tree}}"],
             [unused, "tree_check_memo.py:key", "tree_check_memo.py:KeptPasses.keep", check]],
        ]
        for note in undeclared:
            with self.subTest(undeclared=note[2], callers=note[3]):
                self.assertIn("it ran git " + " ".join(note[2]), self.judged(note, facts=facts) or "")

    def noted(self, *events: tuple[str, tuple]) -> list:
        notes = tempfile.TemporaryFile()
        self.addCleanup(notes.close)
        standard = os.path.realpath(os.path.dirname(os.__file__)) + os.sep
        with mock.patch.multiple(tree_check_memo, create=True, _inputs=notes.fileno(), _HOST=(standard,),
                                 _PACKAGES=(standard + "dist-packages" + os.sep, standard + "site-packages" + os.sep)):
            for event, arguments in events:
                tree_check_memo._note(event, arguments)
        notes.seek(0)
        return [json.loads(line) for line in notes.read().splitlines()]

    def test_a_git_run_is_noted_where_it_ran(self) -> None:
        # A relative directory is the run's own: joined, as git joins it, with where the run began, never with
        # wherever the note is judged.
        here, elsewhere = os.getcwd(), os.fspath(self.directory / "elsewhere")
        runs = [(None, ["git", "-C", "sub", "ls-files"], elsewhere, None),
                (None, ["git", "-C", "/top", "-C", "sub", "status"], None, None),
                (None, ["git", "status"], "relative", None),
                (None, ["git", "-C", "/top", "status"], elsewhere, None)]
        noted = self.noted(*(("subprocess.Popen", run) for run in runs))
        self.assertEqual([(note[1], note[2]) for note in noted],
                         [(os.path.join(elsewhere, "sub"), ["ls-files"]), ("/top/sub", ["status"]),
                          (os.path.join(here, "relative"), ["status"]), ("/top", ["status"])])

    def test_an_extension_module_loaded_from_outside_is_noted_in_whichever_process_loads_it(self) -> None:
        # An extension module loads with no open the guard could note, and a scan worker's modules never reach the
        # check's own `sys.modules`: the import system's own event names the file it loaded.
        standard = os.path.realpath(os.path.dirname(os.__file__))
        outside = os.fspath(self.directory / "netifaces.cpython-312-x86_64-linux-gnu.so")
        noted = self.noted(("import", ("json", None, [], [], [])),
                           ("import", ("_json", f"{standard}/lib-dynload/_json.so", [], [], [])),
                           ("import", ("netifaces", outside, [], [], [])))
        self.assertEqual(noted, [["load", outside, ""]])
        self.assertIn(f"it loaded {outside}", self.judged(*noted) or "")
        self.assertIsNone(self.judged(*noted, observed={outside: ("0" * 64, (0,) * 6, None)}),
                          "an extension module the key read is no outside input")

    def test_a_note_lost_in_any_process_keeps_nothing(self) -> None:
        # A scan worker whose note could not be written says so on a pipe every process of the check shares.
        with support.ManagedPipe(flags=os.O_NONBLOCK | os.O_CLOEXEC) as pipe, \
                mock.patch.object(tree_check_memo, "_lost_signals", (pipe.read_fd, pipe.write_fd), create=True):
            self.assertIsNone(self.judged())
            os.write(pipe.write_fd, b"!")
            self.assertIn("lost", self.judged() or "")


class PrivateCheckerTests(MemoTestCase):

    def test_every_key_here_holds_the_private_checker(self) -> None:
        self.populate()
        checker = os.path.realpath(private_checker())
        self.assertEqual(self.key().facts["checker"], checker)
        with self.in_process() as kept:
            self.assertEqual(os.path.realpath(kept._checkouts(self.repository.root)[1]), checker)
        self.assertNotEqual(checker, os.path.realpath(ROOT))

    def test_a_key_of_the_jobs_own_checkout_fails_the_test(self) -> None:
        # Whatever asks for it, and whatever handler stands between: the fixture fails the test before the key reads
        # anything there (keeping takes every `Exception` for a failure to keep), and once more as the module ends,
        # should a handler have taken that.
        self.populate()
        kept_pass_fixture.provoking(self)
        with self.assertRaises(kept_pass_fixture.SharedCheckout):
            tree_check_memo.key(ROOT, None)
        with self.assertRaises(kept_pass_fixture.SharedCheckout):
            tree_check_memo.key(self.repository.root, None, checker=ROOT)
        before = self.key()
        with self.in_process() as kept, mock.patch.object(tree_check_memo, "SCRIPTS", ROOT / "scripts"), \
                self.assertRaises(kept_pass_fixture.SharedCheckout):
            kept.keep(before, self.repository.root, jobs=1, entries=1)
        self.addCleanup(kept_pass_fixture.setUpModule)
        with self.assertRaises(AssertionError) as ended:
            kept_pass_fixture.tearDownModule()
        kept_pass_fixture.setUpModule()
        self.assertEqual(str(ended.exception).count("the job's own checkout"), 3, ended.exception)
        self.assertEqual(self.key().facts["checker"], os.path.realpath(private_checker()))

    def test_a_memo_test_run_without_the_fixture_fails_before_it_begins(self) -> None:
        # A test case of this module subclassed in a module without the fixture would key the job's own checkout,
        # whatever that module names: its setUp fails before the test begins.
        ran = []

        class Elsewhere(MemoTestCase):
            def test_key(self) -> None:
                ran.append(self.id())

        Elsewhere.__module__ = "a_module_without_the_fixture"
        self.addCleanup(kept_pass_fixture.setUpModule)
        kept_pass_fixture.tearDownModule()
        result = unittest.TestResult()
        Elsewhere("test_key").run(result)
        self.assertEqual(ran, [])
        self.assertEqual([len(result.failures), len(result.errors)], [1, 0], result.errors)
        self.assertIn("tests/vm/kept_pass_fixture.py", result.failures[0][1])

    def test_a_check_started_on_the_jobs_own_checkout_fails_the_test(self) -> None:
        # Subprocess fixture guard checks --kept across direct args and split shell lines (tracking
        # cd, env -C, ;, &&, brackets, and argparse --root prefixes)
        # without confusing other programs' flags for check options; allowed launches are still
        # stubbed ("a program started") so nothing actually spawns.
        self.populate()
        self.addCleanup(kept_pass_fixture.setUpModule)
        kept_pass_fixture.provoking(self)
        own = os.fspath(ROOT)
        tree, store = os.fspath(self.repository.root), os.fspath(self.store)
        program = os.fspath(private_checker() / "scripts/test_jobs.py")
        refused = {
            "a relative program and tree": ([sys.executable, "scripts/test_jobs.py", "--root", ".", "check", "--kept",
                                             store], {"cwd": own}),
            "the job's program built as a string": ([sys.executable, own + "/scripts/test_jobs.py", "--root", tree,
                                                     "check", "--kept", store], {"cwd": tree}),
            "no tree but the working directory": ([sys.executable, program, "check", f"--kept={store}"], {"cwd": own}),
            "the tree built as a string": ([sys.executable, program, f"--root={own}/", "check", "--kept", store,
                                            "--take-only"], {"cwd": tree}),
            "a shell's command line": (f"{sys.executable} {program} --root {own} check --kept {store}",
                                       {"shell": True, "cwd": tree}),
            "a shell's line in a list": (["/bin/sh", "-c",
                                          f"{sys.executable} scripts/test_jobs.py check --kept {store}"], {"cwd": own}),
            "a login shell's line": (["bash", "-lc", f"{sys.executable} {program} check --kept {store}"], {"cwd": own}),
            "a shell's line as a list's first word": ([f"{sys.executable} {program} check --kept {store}"],
                                                      {"shell": True, "cwd": own}),
            "a shell line that changes into the checkout": (f"cd {own} && {sys.executable} {program} check --kept "
                                                            f"{store}", {"shell": True, "cwd": tree}),
            "env changing into the checkout": (["env", "-C", own, sys.executable, program, "check", "--kept", store],
                                               {"cwd": tree}),
            "--root abbreviated": ([sys.executable, program, "--ro", own, "check", "--kept", store], {"cwd": tree}),
            "--root abbreviated with its value": ([sys.executable, program, f"--r={own}", "check", "--kept", store],
                                                  {"cwd": tree}),
            "the take abbreviated": ([sys.executable, program, "check", "--take"], {"cwd": own}),
            "a shell line with a semicolon": (f"cd {own}; {sys.executable} {program} check --kept {store}",
                                              {"shell": True, "cwd": tree}),
            "a subshell that changes into the checkout": (f"(cd {own} && {sys.executable} {program} check --kept "
                                                          f"{store})", {"shell": True, "cwd": tree}),
            "a shell line with no space around its &&": (f"cd {own}&&{sys.executable} {program} check --kept {store}",
                                                         {"shell": True, "cwd": tree}),
            "a command text of several lines": (f"cd {own}\n{sys.executable} {program} check --kept {store}\n",
                                                {"shell": True, "cwd": tree}),
            "a check in the checkout before the line leaves it": (
                f"cd {own} && {sys.executable} {program} check --kept {store}; cd {tree}",
                {"shell": True, "cwd": tree}),
        }
        allowed = {
            "the private checker over a fixture tree": ([sys.executable, program, "--root", tree, "check", "--kept",
                                                         store], {"cwd": own}),
            "the job's checkout with no store": (["git", "-C", own, "ls-files"], {}),
            "a scope named like the scripts": ([sys.executable, program, "--root", tree, "check", "--kept", store,
                                                "--under", "scripts", "--kept-by", "scripts"], {"cwd": own}),
            "a shell line that changes into a fixture tree": (f"cd {tree} && {sys.executable} {program} check --kept "
                                                              f"{store}", {"shell": True, "cwd": own}),
            "a subshell that left the checkout again": (
                f"(cd {own} && true); {sys.executable} {program} check --kept {store}", {"shell": True, "cwd": tree}),
            "what it reads taken from a file named like the scripts": (
                f"{sys.executable} {program} --root {tree} check --kept {store} < scripts/words.txt",
                {"shell": True, "cwd": own}),
            "another program's --t word": ([sys.executable, "-c", "pass", "--t"], {"cwd": own}),
            "another program's --take word": ([sys.executable, "-c", "pass", "--take"], {"cwd": own}),
        }
        started = []

        def start(arguments, *rest, **options):
            started.append(list(arguments))
            raise OSError("a program started")

        with mock.patch.object(subprocess.Popen, "_execute_child", side_effect=start):
            for case, (arguments, options) in refused.items():
                with self.subTest(case=case), self.assertRaises(kept_pass_fixture.SharedCheckout):
                    subprocess.run(arguments, check=False, **options)
            for case, (arguments, options) in allowed.items():
                with self.subTest(case=case), self.assertRaisesRegex(OSError, "a program started"):
                    subprocess.run(arguments, check=False, **options)
            # The check of this repository's own tree, a recorder handed the job's own program, names that it checks
            # the job's checkout on purpose.
            standing = [sys.executable, "-I", "-B", "-c", "pass", "scripts/test_jobs.py", "--root", ".", "check",
                        "--kept", store]
            with self.assertRaises(kept_pass_fixture.SharedCheckout):
                subprocess.run(standing, cwd=own, check=False)
            with kept_pass_fixture.standing(), self.assertRaisesRegex(OSError, "a program started"):
                subprocess.run(standing, cwd=own, check=False)
            # Arguments handed once, as an iterator, reach the program whole.
            once = [sys.executable, program, "--root", tree, "check", "--kept", store]
            with self.assertRaisesRegex(OSError, "a program started"):
                subprocess.run(iter(once), cwd=own, check=False)
            self.assertEqual(started[-1], once)
        with self.assertRaises(AssertionError) as ended:
            kept_pass_fixture.tearDownModule()
        self.assertEqual(str(ended.exception).count("the job's own checkout"), len(refused) + 1, ended.exception)

    def test_what_a_refusal_test_provokes_is_taken_back_however_it_ends(self) -> None:
        # The fixture's own tests provoke its refusals on purpose: they are taken back as such a test ends, passed or
        # failed, so that the module's end fails only for a refusal no test asked for.
        own = os.fspath(ROOT)

        class Provoking(MemoTestCase):
            def test_refused(inner) -> None:
                kept_pass_fixture.provoking(inner)
                with mock.patch.object(subprocess.Popen, "_execute_child", side_effect=OSError("a program started")), \
                        inner.assertRaises(kept_pass_fixture.SharedCheckout):
                    subprocess.run([sys.executable, "-c", "pass", "scripts/test_jobs.py", "check", "--kept", "store"],
                                   cwd=own, check=False)
                inner.fail("it ends before it took back what it provoked")

        before = list(kept_pass_fixture._SHARED)
        result = unittest.TestResult()
        Provoking("test_refused").run(result)
        self.assertEqual([len(result.failures), len(result.errors)], [1, 0], result.errors)
        self.assertIn("it ends before it took back", result.failures[0][1])
        self.assertEqual(kept_pass_fixture._SHARED, before)


# The check of this repository's own checkout, run as every gate runs it, recording every environment variable it
# reads: each name it reads, and every whole copy of the environment, with the innermost function of the check's
# own scripts that read it.
RECORDING = r"""
import os, runpy, sys, traceback
program, log = sys.argv[1], os.open(sys.argv[2], os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
scripts = os.path.dirname(os.path.realpath(program))
def where():
    for frame in reversed(traceback.extract_stack(limit=14)[:-2]):
        if os.path.realpath(frame.filename).startswith(scripts + os.sep):
            return f"{os.path.basename(frame.filename)}:{frame.name}"
    return "?"
class Recording(type(os.environ)):
    def __getitem__(self, key):
        os.write(log, f"{key}\t{where()}\n".encode())
        return super().__getitem__(key)
    def __contains__(self, key):
        os.write(log, f"{key}\t{where()}\n".encode())
        return super().__contains__(key)
    def __iter__(self):
        os.write(log, f"<all>\t{where()}\n".encode())
        return super().__iter__()
    def copy(self):
        os.write(log, f"<all>\t{where()}\n".encode())
        return dict(super().items())
environ = os.environ
os.environ = Recording(environ._data, environ.encodekey, environ.decodekey, environ.encodevalue, environ.decodevalue)
sys.argv[0:3] = [program]
runpy.run_path(program, run_name="__main__")
"""
#: Allowlisted env vars whose values cannot invalidate a cached pass: terminal/argparse formatting,
#: Python stdlib startup, temp dirs (CallerTests),
#: git lookup/config (reflected in the tree key), asset-repo/base declarations (incl. isolated
#: validation), and replacement refs (keyed or KeyUnavailable).
KNOWN_VARIABLES = frozenset({
    "LINES", "COLUMNS", "LANG", "LANGUAGE", "LC_ALL", "LC_MESSAGES", "NO_COLOR", "FORCE_COLOR", "TERM",
    "PYTHONUSERBASE", "RPM_BUILD_ROOT", "_PYTHON_HOST_PLATFORM", "_PYTHON_PROJECT_BASE",
    "_PYTHON_SUBPROCESS_USE_POSIX_SPAWN", "TMPDIR", "TMP", "TEMP", "PATH", "HOME",
    "SEEDDESK_APP_REPOSITORIES", "SEEDDESK_GATE_BASE_OID", "SEEDDESK_MUTATOR_WORKTREE", "SEEDDESK_MUTATOR_BASE_OID",
    "SEEDDESK_MUTATOR_BASE_BRANCH", "SEEDDESK_ISOLATED_VALIDATION", "SEEDDESK_MUTATOR_WORKSPACE",
    "GIT_REPLACE_REF_BASE"})
#: Where a whole copy of the environment may be made: the one git is run with.
WHOLE_COPIES = frozenset({"test_job_model.py:git"})
#: Only the advisory scan label uses these identifiers. They cannot affect a rule or a pass.
SCAN_LABEL_READS = frozenset({
    ("SEEDDESK_GATE_ATTEMPT_ID", "tree_check_memo.py:_publish_scan"),
    ("SEEDDESK_SDSCHEDULER_CHAT_ID", "tree_check_memo.py:_publish_scan"),
})
#: The ends of the only refusals a check of a shared checkout may meet: something it read changed while it was checked
#: (`KeptPasses.keep`) or once it had begun (`_changed_since_start`).
CONCURRENT_CHANGES = ("the tree changed while it was checked.", " changed once the check had begun.")


class StandingTests(MemoTestCase):
    """
    Full-repo outside-input audit: takes 40-70 s and 400-640 CPU-s across up to 12 processes on
    every py-test-jobs and Flake Gate run.
    Runs against the scheduler's shared checkout, so concurrent-change refusals from sibling jobs
    are ignored; only outside inputs fail.
    """

    def test_the_check_of_this_repository_keeps_its_pass_and_reads_only_known_variables(self) -> None:
        # Files, listings and programs outside the key keep no pass (`OutsideInputTests`), so a pass kept here says
        # today's rules read none; the environment cannot be audited that way, so its reads are recorded here.
        log = self.directory / "environment.log"
        with kept_pass_fixture.standing():
            completed = subprocess.run(
                [sys.executable, "-I", "-B", "-c", RECORDING, os.fspath(ROOT / "scripts/test_jobs.py"),
                 os.fspath(log), "--root", os.fspath(ROOT), "check", "--kept", os.fspath(self.store)],
                env=self.environment, cwd=ROOT, capture_output=True, text=True, timeout=900, check=False)
        self.assertEqual(completed.returncode, 0, completed.stdout[-3000:] + completed.stderr[-3000:])
        # Shared-checkout concurrent changes are expected here, but any other refusal (outside
        # input, external module, lost note, unkeyed code, failed keep)
        # must fail the test because a real gate only logs a stderr warning and silently degrades to
        # scanning every time.
        refusals = self.refusal(completed)
        self.assertEqual([line for line in refusals if not line.endswith(CONCURRENT_CHANGES)], [],
                         completed.stderr[-3000:])
        if not refusals:
            self.assertEqual(len(self.documents()), 1, completed.stderr[-3000:])
        reads = {tuple(line.split("\t", 1)) for line in log.read_text().splitlines()}
        # A whole copy reads every variable there is, one by one, to hand them all to git.
        unknown = sorted((name, frame) for name, frame in reads - SCAN_LABEL_READS
                         if frame not in WHOLE_COPIES and (name == "<all>" or name not in KNOWN_VARIABLES))
        self.assertEqual(unknown, [], "the check reads environment variables its key does not hold")


if __name__ == "__main__":
    unittest.main()
