"""
Tests scripts/unused_dependencies.py (run by make tree-check in every gate) and holds the repository
to it.
Neither Cargo nor Clippy flags declared Cargo.toml dependencies that a package's code never
references.
"""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
from app_location import HostRepository  # noqa: E402
from test_job_model import EmptyTree, with_repositories  # noqa: E402
from unused_dependencies import (  # noqa: E402
    EXEMPTION_TABLE,
    gated_findings,
    tree_findings,
    unchanged_repositories,
    working_tree_findings,
)

PACKAGE = '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2021"\n'
UNUSED = "alpha in [dependencies] is named by no code of package probe"
GIT_ENVIRONMENT = {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@example.invalid",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@example.invalid",
}


def _found(files: dict[str, str], manifests: list[str] | None = None) -> list[str]:
    contents = {path: text.encode() for path, text in files.items()}

    def read_many(paths):
        return {path: contents[path] for path in paths}

    if manifests is None:
        manifests = [path for path in contents if path.endswith("Cargo.toml")]
    return [finding.split(": ", 1)[1] for _path, finding, _rule in tree_findings(contents, read_many, manifests)]


def _package(code: str, dependencies: str = 'alpha = "1"\n', tail: str = "") -> dict[str, str]:
    return {"Cargo.toml": f"{PACKAGE}\n[dependencies]\n{dependencies}{tail}", "src/lib.rs": code}


class WhatCountsAsAUse(unittest.TestCase):
    def test_a_path_a_use_or_an_extern_crate_names_the_crate(self):
        for code in ("fn f() { alpha::run(); }\n",
                     "use alpha;\n",
                     "pub use alpha as _;\n",
                     "use ::alpha::Thing;\n",
                     "fn f() { ::alpha::run(); }\n",
                     "extern crate alpha;\n",
                     "#[derive(alpha::Probe)]\nstruct S;\n",
                     "#[alpha::main]\nfn main() {}\n",
                     "fn f() -> Vec<alpha::Thing> { alpha::mac!() }\n",
                     "use {alpha::x, other::y};\n",
                     "fn f() { alpha\n    ::run(); }\n"):
            with self.subTest(code=code):
                self.assertEqual(_found(_package(code)), [])

    def test_a_hyphen_in_the_key_is_an_underscore_in_the_code(self):
        self.assertEqual(_found(_package("use alpha_beta::Thing;\n", 'alpha-beta = "1"\n')), [])
        self.assertEqual(_found(_package("use alpha::Thing;\n", 'alpha-beta = "1"\n')),
                         ["alpha-beta in [dependencies] is named by no code of package probe"])

    def test_a_name_in_a_comment_or_a_literal_is_no_use(self):
        for code in ("// alpha::run() used to stand here\n",
                     "/// Calls `alpha::run`.\nfn f() {}\n",
                     "/* alpha::run() /* nested */ alpha::stop() */\nfn f() {}\n",
                     'fn f() -> &str { "alpha::run" }\n',
                     'fn f() -> &[u8] { b"use alpha;" }\n',
                     'fn f() -> &str { r#"extern crate alpha; "quoted" "# }\n',
                     "fn f() -> char { '\"' }\nconst S: &str = \"alpha::run\";\n"):
            with self.subTest(code=code):
                self.assertEqual(_found(_package(code)), [UNUSED])

    def test_a_lifetime_opens_no_literal(self):
        self.assertEqual(_found(_package("fn f<'a>(x: &'a str) -> &'a str { alpha::id(x) }\n")), [])

    def test_the_same_word_that_names_something_else_is_no_use(self):
        for code in ("fn f() { crate::alpha::run(); }\n",
                     "fn f() { super::alpha::run(); }\n",
                     "fn f(alpha: u8) -> u8 { alpha + 1 }\n",
                     "fn f(x: S) { x.alpha(); }\n",
                     "fn f() { my_alpha::run(); alpha_two::run(); }\n",
                     "macro_rules! m { ($alpha:ident) => { $alpha::run() } }\n"):
            with self.subTest(code=code):
                self.assertEqual(_found(_package(code)), [UNUSED])


class WhichCodeCounts(unittest.TestCase):
    def test_the_sources_of_a_nested_package_are_its_own(self):
        tree = {**_package("pub fn f() {}\n"),
                "nested/Cargo.toml": '[package]\nname = "nested"\nversion = "0.1.0"\n',
                "nested/src/lib.rs": "pub fn f() { other::run(); }\n",
                "src/bin/tool.rs": "fn main() { alpha::run(); }\n"}
        self.assertEqual(_found(tree, ["Cargo.toml"]), [])
        tree["nested/src/lib.rs"] = "pub fn f() { alpha::run(); }\n"
        tree["src/bin/tool.rs"] = "fn main() {}\n"
        self.assertEqual(_found(tree, ["Cargo.toml"]), [UNUSED])

    def test_a_file_reached_by_path_or_include_counts_with_its_modules(self):
        tree = {"pkg/Cargo.toml": f'{PACKAGE}\n[dependencies]\nalpha = "1"\nbeta = "1"\ngamma = "1"\n',
                "pkg/src/lib.rs": ('#[path = "../../other/src/probe.rs"]\nmod probe;\n'
                                   'include!("../../generated/table.rs");\n'),
                "other/Cargo.toml": '[package]\nname = "other"\nversion = "0.1.0"\n',
                "other/src/probe.rs": "mod inner;\npub fn f() { alpha::run(); }\n",
                "other/src/probe/inner.rs": "pub fn g() { beta::run(); }\n",
                "generated/table.rs": "const T: u8 = gamma::VALUE;\n"}
        self.assertEqual(_found(tree, ["pkg/Cargo.toml"]), [])
        tree["pkg/src/lib.rs"] = "pub fn f() {}\n"
        self.assertEqual(_found(tree, ["pkg/Cargo.toml"]),
                         [f"{name} in [dependencies] is named by no code of package probe"
                          for name in ("alpha", "beta", "gamma")])

    def test_a_target_outside_the_package_counts(self):
        tree = {"pkg/Cargo.toml": (f'{PACKAGE}\n[[bin]]\nname = "tool"\npath = "../tools/tool.rs"\n\n'
                                   '[dependencies]\nalpha = "1"\n'),
                "pkg/src/lib.rs": "pub fn f() {}\n",
                "tools/tool.rs": "fn main() { alpha::run(); }\n"}
        self.assertEqual(_found(tree), [])

    def test_a_build_dependency_counts_only_in_the_build_script(self):
        manifest = f'{PACKAGE}\n[dependencies]\nalpha = "1"\n\n[build-dependencies]\ngamma = "1"\n'
        self.assertEqual(_found({"Cargo.toml": manifest, "src/lib.rs": "pub fn f() { alpha::run(); }\n",
                                 "build.rs": "fn main() { gamma::generate(); }\n"}), [])
        self.assertEqual(_found({"Cargo.toml": manifest, "src/lib.rs": "pub fn f() { gamma::run(); }\n",
                                 "build.rs": "fn main() { alpha::generate(); }\n"}),
                         [UNUSED, "gamma in [build-dependencies] is named by no code of package probe"])

    def test_a_build_script_the_manifest_names_reaches_its_modules(self):
        manifest = (f'{PACKAGE}build = "tools/generate.rs"\n\n[dependencies]\nalpha = "1"\n\n'
                    '[build-dependencies]\ngamma = "1"\n')
        tree = {"Cargo.toml": manifest, "src/lib.rs": "pub fn f() { alpha::run(); }\n",
                "tools/generate.rs": "mod helper;\nfn main() { helper::go(); }\n",
                "tools/helper.rs": "pub fn go() { gamma::generate(); }\n"}
        self.assertEqual(_found(tree), [])
        tree["Cargo.toml"] = manifest.replace('build = "tools/generate.rs"\n', "build = false\n")
        self.assertEqual(_found(tree), ["gamma in [build-dependencies] is named by no code of package probe"])

    def test_every_table_and_target_is_checked(self):
        manifest = (f'{PACKAGE}\n[dev-dependencies]\ndelta = "1"\n\n[dev_dependencies]\nzeta = "1"\n\n'
                    "[target.'cfg(unix)'.dependencies]\nepsilon = \"1\"\n")
        self.assertEqual(_found({"Cargo.toml": manifest, "src/lib.rs": "pub fn f() {}\n"}),
                         ["delta in [dev-dependencies] is named by no code of package probe",
                          "zeta in [dev_dependencies] is named by no code of package probe",
                          "epsilon in [target.'cfg(unix)'.dependencies] is named by no code of package probe"])

    def test_a_path_dependency_is_named_by_its_library_and_a_renamed_one_by_its_key(self):
        tree = {"pkg/Cargo.toml": (f'{PACKAGE}\n[dependencies]\nprobe-core = {{ path = "../core" }}\n'
                                   'short = { package = "long-name", version = "1" }\n'),
                "pkg/src/lib.rs": "pub fn f() { core_impl::run(); short::run(); }\n",
                "core/Cargo.toml": '[package]\nname = "probe-core"\nversion = "0.1.0"\n\n[lib]\nname = "core_impl"\n'}
        self.assertEqual(_found(tree, ["pkg/Cargo.toml"]), [])
        tree["pkg/src/lib.rs"] = "pub fn f() { probe_core::run(); long_name::run(); }\n"
        self.assertEqual(_found(tree, ["pkg/Cargo.toml"]),
                         ["probe-core in [dependencies] is named by no code of package probe",
                          "short in [dependencies] is named by no code of package probe"])


class AnExemptionSaysWhy(unittest.TestCase):
    def test_a_reason_keeps_a_dependency_no_code_names(self):
        tail = '\n[package.metadata.seeddesk.unused-dependencies]\nalpha = "switches on a feature beta needs"\n'
        self.assertEqual(_found(_package("pub fn f() {}\n", tail=tail)), [])

    def test_an_entry_needs_a_reason_a_declaration_and_a_dependency_no_code_names(self):
        tail = ('\n[package.metadata.seeddesk.unused-dependencies]\nalpha = " "\nbeta = "kept for a feature"\n'
                'zeta = "kept for a feature"\n')
        self.assertEqual(_found(_package("pub fn f() { beta::run(); }\n", 'alpha = "1"\nbeta = "1"\n', tail)),
                         [f"{EXEMPTION_TABLE} gives alpha no reason",
                          f"{EXEMPTION_TABLE} names beta, which the code of package probe does name: remove the entry",
                          f"{EXEMPTION_TABLE} names zeta, which the manifest does not declare"])

    def test_the_exemptions_are_a_table(self):
        tail = '\n[package.metadata.seeddesk]\nunused-dependencies = "all of them"\n'
        self.assertEqual(_found(_package("pub fn f() {}\n", tail=tail)),
                         [f"{EXEMPTION_TABLE} is not a table of dependency names and reasons", UNUSED])


class WhichPackagesAreChecked(unittest.TestCase):
    def test_only_the_packages_named_are_checked(self):
        tree = {**_package("pub fn f() { alpha::run(); }\n"),
                "tests/fixtures/app/Cargo.toml": f'{PACKAGE}\n[dependencies]\nunread = "1"\n',
                "tests/fixtures/app/src/main.rs": "fn main() {}\n"}
        self.assertEqual(_found(tree, ["Cargo.toml"]), [])

    def test_a_workspace_without_a_package_or_an_unreadable_manifest_is_left_to_other_checks(self):
        self.assertEqual(_found({"Cargo.toml": '[workspace]\nmembers = []\n\n[dependencies]\nalpha = "1"\n'}),
                         [])
        self.assertEqual(_found({"Cargo.toml": "[package\n", "src/lib.rs": "\n"}), [])

    def test_a_repository_that_keeps_its_own_dependencies_is_left_out(self):
        tree = {"app-repositories/mine/probe/Cargo.toml": f'{PACKAGE}\n[dependencies]\nalpha = "1"\n',
                "app-repositories/mine/probe/src/main.rs": "fn main() {}\n"}
        self.assertEqual(_found(tree), [UNUSED])
        settings = "app-repositories/mine/seeddesk-app-repository.toml"
        self.assertEqual(_found({**tree, settings: "dependency_policy = true\n"}), [UNUSED])
        self.assertEqual(_found({**tree, settings: "dependency_policy = false\n"}), [])


class AnUnchangedRepositoryAddsNothing(unittest.TestCase):
    """
    Gated beside an unrelated SeedDesk change, an unchanged configured clone has checkout == base so
    pre-existing declarations are ignored.
    The first gated change in that repository makes it answer for all of its manifests.
    """

    MANIFEST = "app-repositories/mine/probe/Cargo.toml"

    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory(prefix="unused-dependencies-")
        self.addCleanup(temporary.cleanup)
        self.checkout = Path(temporary.name) / "mine"
        self.checkout.mkdir()
        self._git("init", "-q", "-b", "main")
        self.base = self._commit({"probe/Cargo.toml": f'{PACKAGE}\n[dependencies]\nalpha = "1"\n',
                                  "probe/src/main.rs": "fn main() {}\n"})

    def _git(self, *arguments: str) -> str:
        completed = subprocess.run(["git", "-C", os.fspath(self.checkout), *arguments], capture_output=True,
                                   text=True, env={**os.environ, **GIT_ENVIRONMENT}, check=False)
        if completed.returncode != 0:
            raise AssertionError(f"git {arguments}: {completed.stderr}")
        return completed.stdout.strip()

    def _write(self, files: dict[str, str]) -> None:
        for path, text in files.items():
            target = self.checkout / path
            target.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(target, text, encoding="utf-8")

    def _commit(self, files: dict[str, str]) -> str:
        self._write(files)
        self._git("add", "-A")
        self._git("commit", "-q", "-m", "change")
        return self._git("rev-parse", "HEAD")

    def _composed(self, base: str | None):
        return with_repositories(self.checkout, EmptyTree(), side="working",
                                 repositories=(HostRepository("mine", self.checkout, base),))

    def _found(self, base: str | None) -> list[str]:
        return [finding.split(": ", 1)[1] for _path, finding, _rule in
                gated_findings(self._composed(base), [self.MANIFEST])]

    def test_a_repository_at_its_base_is_left_out(self) -> None:
        self.assertEqual(unchanged_repositories(self._composed(self.base)), {"mine"})
        self.assertEqual(self._found(self.base), [])

    def test_a_commit_anywhere_in_it_checks_it_whole(self) -> None:
        self._commit({"README.md": "Probe.\n"})
        self.assertEqual(unchanged_repositories(self._composed(self.base)), frozenset())
        self.assertEqual(self._found(self.base), [UNUSED])

    def test_a_commit_that_restores_the_bases_tree_changes_nothing(self) -> None:
        self._commit({"README.md": "Probe.\n"})
        self._git("rm", "-q", "README.md")
        self._git("commit", "-q", "-m", "back")
        self.assertEqual(self._found(self.base), [])

    def test_an_uncommitted_change_checks_it_whole(self) -> None:
        self._write({"README.md": "Probe.\n"})
        self.assertEqual(self._found(self.base), [UNUSED])

    def test_a_repository_without_a_base_or_with_one_it_lacks_is_checked_whole(self) -> None:
        self.assertEqual(self._found(None), [UNUSED])
        self.assertEqual(self._found("0" * 40), [UNUSED])

    def test_a_tree_of_seeddesk_alone_leaves_nothing_out(self) -> None:
        self.assertEqual(unchanged_repositories(EmptyTree()), frozenset())


class TheRepositoryDeclaresOnlyWhatItsCodeNames(unittest.TestCase):
    def test_every_package_of_the_working_tree_names_every_dependency_it_declares(self):
        found = [f"{finding} — {rule}" for _path, finding, rule in working_tree_findings(ROOT)]
        self.assertEqual(found, [], "\n".join(found))
