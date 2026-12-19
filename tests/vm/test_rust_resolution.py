"""Tests scripts/rust_resolution.py using a fake scripts/cargo.sh that logs invoked arguments on
stderr and emits planted tree/metadata outputs after the wrapper's stdout prefix.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
import test_job_model  # noqa: E402

SCRIPT = ROOT / "scripts" / "rust_resolution.py"
PYTHON = "/usr/bin/python3"

FAKE_CARGO = textwrap.dedent("""\
    #!/usr/bin/python3
    import json, pathlib, sys
    here = pathlib.Path(__file__).resolve().parent
    arguments = sys.argv[1:]
    print("fake cargo.sh called with " + json.dumps(arguments), file=sys.stderr)
    answer = json.loads((here / "answers.json").read_text())[arguments[0]]
    print("Dependency supply-chain precheck passed: 3 exact crates.io versions.")
    print(answer["stdout"], end="")
    sys.exit(answer["status"])
""")


def metadata(*targets: dict) -> str:
    return json.dumps({"packages": [
        {"name": "seeddesk", "targets": [{"kind": ["lib"], "name": "seeddesk"}]},
        {"name": "seeddesk-mutator", "targets": list(targets)},
    ]}) + "\n"


MUTATOR_BINARY = {"kind": ["bin"], "name": "seeddesk-mutator", "required-features": ["mutator"]}
# Cargo lists a package's build script as a target with no required features,
# though it compiles it only for another target of the package.
BUILD_SCRIPT = {"kind": ["custom-build"], "name": "build-script-build"}


class ResolutionCheckTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory(prefix="rust-resolution-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        atomic_file.write_text(scripts / "cargo.sh", FAKE_CARGO)
        os.chmod(scripts / "cargo.sh", 0o755)

    def answer(self, *, tree: str, metadata_document: str, tree_status: int = 0) -> None:
        atomic_file.write_text(self.root / "scripts" / "answers.json", json.dumps({
            "tree": {"stdout": tree, "status": tree_status},
            "metadata": {"stdout": metadata_document, "status": 0},
        }))

    def check(self, *selection: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [PYTHON, "-B", os.fspath(SCRIPT), "--root", os.fspath(self.root),
             "--package", "seeddesk-mutator", *selection],
            capture_output=True, text=True, check=False,
        )

    @staticmethod
    def calls(result: subprocess.CompletedProcess) -> list[list[str]]:
        marker = "fake cargo.sh called with "
        return [json.loads(line[len(marker):]) for line in result.stderr.splitlines() if line.startswith(marker)]

    def test_a_selection_that_builds_nothing_passes_after_resolving_it(self) -> None:
        self.answer(tree="seeddesk-resolved-features:\n", metadata_document=metadata(MUTATOR_BINARY, BUILD_SCRIPT))
        result = self.check("--no-default-features")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("enabled features: none", result.stdout)
        tree, described = self.calls(result)
        # Resolution is asked for exactly the selection the old `cargo test`
        # compiled, against the lock as it is, and no command builds.
        self.assertEqual(tree[0], "tree")
        for argument in ("--locked", "--no-default-features"):
            self.assertIn(argument, tree)
        self.assertEqual(tree[tree.index("--package") + 1], "seeddesk-mutator")
        self.assertEqual(described[:1], ["metadata"])
        self.assertIn("--no-deps", described)
        for call in self.calls(result):
            self.assertNotIn(call[0], {"build", "check", "clippy", "test"})
            self.assertNotIn("--target-dir", call)

    def test_a_target_without_the_required_feature_fails_by_name(self) -> None:
        # Removing `required-features` used to make the job compile the
        # binary with the feature off; a check that compiles nothing must
        # refuse instead of passing without that compilation.
        unguarded = {"kind": ["bin"], "name": "seeddesk-mutator"}
        self.answer(tree="seeddesk-resolved-features:\n", metadata_document=metadata(unguarded, BUILD_SCRIPT))
        result = self.check("--no-default-features")
        self.assertEqual(result.returncode, 1)
        self.assertIn("would compile its bin target 'seeddesk-mutator'", result.stderr)

    def test_a_required_feature_the_selection_still_enables_fails(self) -> None:
        # Something else in the graph can turn the feature back on; the
        # target would then compile even with default features off.
        self.answer(tree="seeddesk-resolved-features:fault-injection,mutator\n",
                    metadata_document=metadata(MUTATOR_BINARY, BUILD_SCRIPT))
        result = self.check("--no-default-features")
        self.assertEqual(result.returncode, 1)
        self.assertIn("seeddesk-mutator", result.stderr)

    def test_a_selection_that_does_not_resolve_fails(self) -> None:
        self.answer(tree="", metadata_document=metadata(MUTATOR_BINARY, BUILD_SCRIPT), tree_status=101)
        result = self.check("--no-default-features")
        self.assertEqual(result.returncode, 1)
        self.assertIn("cargo tree failed with exit status 101", result.stderr)
        self.assertEqual([call[0] for call in self.calls(result)], ["tree"])

    def test_the_features_line_must_be_found_exactly_once(self) -> None:
        self.answer(tree="seeddesk-mutator v0.1.0\n", metadata_document=metadata(MUTATOR_BINARY, BUILD_SCRIPT))
        result = self.check("--no-default-features")
        self.assertEqual(result.returncode, 1)
        self.assertIn("0 feature lines", result.stderr)

    def test_the_mutator_job_resolves_with_the_feature_off_and_compiles_nothing(self) -> None:
        jobs = {job["id"]: job for job in test_job_model.definitions_document(ROOT)["jobs"]}
        command = jobs["mutator-no-default-features"]["command"]
        self.assertIn("scripts/rust_resolution.py", command)
        self.assertIn("--package seeddesk-mutator", command)
        self.assertIn("--no-default-features", command)
        self.assertNotIn("--target-dir", command)
