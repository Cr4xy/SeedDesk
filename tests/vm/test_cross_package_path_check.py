"""
Cross-package #[path = "..."] or include! bypasses Cargo, its dependency graph, and package
boundaries.
Tests scripts/cross_package_path_check.py (run via make tree-check with
scripts/tree_check_shadow.py) and holds the repo to it.
"""

from __future__ import annotations

import builtins
import textwrap
import unittest
from unittest import mock

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import cross_package_path_check as check  # noqa: E402
import tree_check_shadow  # noqa: E402


def _tree(**files: str) -> dict[str, bytes]:
    tree = {name: b"[package]\n" for name in (
        "Cargo.toml", "crates/alpha/Cargo.toml", "crates/beta/Cargo.toml", "apps/gamma/Cargo.toml",
        "apps/gamma/helper/Cargo.toml", "root/Cargo.toml", "root/spawner/Cargo.toml")}
    for name, source in files.items():
        tree[name] = textwrap.dedent(source).encode()
    return tree


def _found(tree: dict[str, bytes | str]) -> list[str]:
    tree = {path: content if isinstance(content, bytes) else textwrap.dedent(content).encode()
            for path, content in tree.items()}
    return [finding.split(": ", 1)[1] for _path, finding, _rule in check.tree_findings(tree)]


class SamePackagePathsPass(unittest.TestCase):
    def test_outlined_tests_submodules_build_scripts_and_shared_test_modules_pass(self) -> None:
        self.assertEqual(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": '''
                #[cfg(test)]
                #[path = "lib_tests.rs"]
                mod tests;
                #[path = "wire/socket.rs"]
                pub(crate) mod socket;
                #[cfg_attr(test, path = "fake.rs")]
                mod backend;
                ''',
            "crates/alpha/build.rs": '#[path = "src/digest.rs"]\nmod digest;\n',
            "crates/alpha/tests/one.rs": '#[path = "../tests/support/mod.rs"]\nmod support;\n',
            "apps/gamma/src/lib.rs": '#[path = "../native_inputs.rs"]\nmod native_inputs;\n',
            "crates/alpha/src/generated.rs": 'include!(concat!(env!("OUT_DIR"), "/table.rs"));\n',
            "crates/alpha/src/local.rs": 'include!("local_table.rs");\n'
                                         'include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/more.rs"));\n',
        }), [])

    def test_a_path_in_a_string_comment_or_other_attribute_is_no_module_path(self) -> None:
        self.assertEqual(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": r'''
                // #[path = "../../beta/src/lib.rs"] mod borrowed;
                const FIXTURE: &str = "#[path = \"../../beta/src/lib.rs\"] mod borrowed;";
                const RAW: &str = r#"include!("../../beta/src/lib.rs");"#;
                #[doc = "path = ../../beta/src/lib.rs"]
                pub struct Documented;
                ''',
        }), [])


class CrossPackagePathsAreRefused(unittest.TestCase):
    def test_a_module_path_into_another_package_is_refused(self) -> None:
        self.assertEqual(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": '#[path = "../../beta/src/wire.rs"]\npub mod wire;\n',
        }), ["#[path] '../../beta/src/wire.rs' names crates/beta/src/wire.rs, which lies in package crates/beta/, "
             "not in this file's package crates/alpha/"])

    def test_a_module_path_into_a_file_of_the_checkouts_own_package_is_refused(self) -> None:
        # The broker/desktop case: the root package's VM probe borrowing the desktop's file, and the reverse.
        found = _found({
            **_tree(),
            "tests/vm/probe.rs": '#[allow(dead_code)]\n#[path = "../../crates/alpha/src/dbus.rs"]\nmod dbus;\n',
            "crates/alpha/src/lib.rs": '#[path = "../../client.rs"]\nmod client;\n',
        })
        self.assertEqual(found, [
            "#[path] '../../client.rs' names crates/client.rs, which lies in the checkout's own package "
            "(Cargo.toml), not in this file's package crates/alpha/",
            "#[path] '../../crates/alpha/src/dbus.rs' names crates/alpha/src/dbus.rs, which lies in package "
            "crates/alpha/, not in this file's the checkout's own package (Cargo.toml)",
        ])

    def test_a_nested_package_and_its_parent_are_different_packages(self) -> None:
        self.assertEqual(len(_found({
            **_tree(),
            "apps/gamma/helper/src/main.rs": '#[path = "../../src/disks.rs"]\nmod disks;\n',
            "root/controller/main.rs": '#[path = "../spawner/frame.rs"]\nmod frame;\n',
        })), 2)

    def test_cfg_attr_paths_and_visibility_are_read_too(self) -> None:
        self.assertEqual(len(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": '''
                #[cfg_attr(feature = "x", path = "../../beta/src/x.rs")]
                pub(crate) mod x;
                #[cfg(test)]
                #[allow(dead_code)]
                #[path = "../../beta/src/y.rs"]
                pub mod y;
                ''',
        })), 2)

    def test_a_path_leaving_the_checkout_or_absolute_is_refused(self) -> None:
        self.assertEqual(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": '#[path = "../../../../elsewhere.rs"]\nmod a;\n#[path = "/abs/b.rs"]\nmod b;\n',
        }), ["#[path] '../../../../elsewhere.rs' names a file outside the checkout",
             "#[path] '/abs/b.rs' names a file outside the checkout"])

    def test_includes_of_another_packages_source_are_refused(self) -> None:
        self.assertEqual(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": '''
                include!("../../beta/src/table.rs");
                include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../beta/src/more.rs"));
                ''',
        }), ["include! '../../beta/src/table.rs' names crates/beta/src/table.rs, which lies in package "
             "crates/beta/, not in this file's package crates/alpha/",
             "include! '../beta/src/more.rs' names crates/beta/src/more.rs, which lies in package crates/beta/, "
             "not in this file's package crates/alpha/"])


class InlineModulesAreReadAsRustcReadsThem(unittest.TestCase):
    def test_a_module_root_adds_the_inline_names(self) -> None:
        # crates/alpha/src/outer/inner/../../../beta.rs is crates/alpha/beta.rs: still alpha's.
        self.assertEqual(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": 'mod outer { mod inner { #[path = "../../../beta.rs"] mod b; } }\n',
        }), [])
        self.assertEqual(len(_found({
            **_tree(),
            "crates/alpha/src/lib.rs": 'mod outer { #[path = "../../../beta/src/b.rs"] mod b; }\n',
        })), 1)

    def test_another_file_is_read_both_ways_and_refused_if_either_leaves(self) -> None:
        # As a crate root or a path-loaded file: crates/alpha/src/inner/../../../x.rs, which is crates/x.rs,
        # the checkout's own package's. As a non-root module: crates/alpha/src/wire/inner/../../../x.rs, alpha's.
        self.assertEqual(len(_found({
            **_tree(),
            "crates/alpha/src/wire.rs": 'mod inner { #[path = "../../../x.rs"] mod x; }\n',
        })), 1)


class TheRuleFitsTheTreeCheck(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = check
    scanned_cases = [(
        ["Cargo.toml", "crates/alpha/Cargo.toml", "crates/alpha/src/lib.rs", "README.md",
         "third-party/smithay/src/lib.rs", "app-repositories/one/app/src/main.rs",
         "apps/gamma/third-party/vendored/src/lib.rs", "scripts/check.py"],
        ["Cargo.toml", "crates/alpha/Cargo.toml", "crates/alpha/src/lib.rs"],
    )]

    def test_it_is_one_of_the_rules_every_tree_check_runs_file_by_file(self) -> None:
        import test_jobs

        self.assertIn(check, test_jobs.WHOLE_FILE_RULES)
        self.assertTrue(hasattr(test_jobs, "cross_package_path_problems"))

    def test_its_settled_context_is_canonical_whatever_order_the_files_came_in(self) -> None:
        tree = _tree(**{"crates/alpha/src/lib.rs": "pub fn a() {}\n"})
        forward = check.settle(tree)
        backward = check.settle(dict(reversed(list(tree.items()))))
        self.assertEqual(forward, backward)
        self.assertEqual(tree_check_shadow._digest(forward), tree_check_shadow._digest(backward))
        self.assertEqual(forward["packages"][0], "", "the checkout's own package is the empty directory")

    def test_a_file_is_judged_from_its_content_and_the_settled_context_alone(self) -> None:
        tree = _tree(**{"crates/alpha/src/lib.rs": '#[path = "../../beta/src/w.rs"]\nmod w;\n'})
        settled = check.settle({path: tree[path] for path in check.scanned(tree)})
        with mock.patch.object(builtins, "open", side_effect=AssertionError("a rule reads no file itself")):
            first = check.findings("crates/alpha/src/lib.rs", tree["crates/alpha/src/lib.rs"], **settled)
            second = check.findings("crates/alpha/src/lib.rs", tree["crates/alpha/src/lib.rs"], **settled)
        self.assertEqual(first, second)
        self.assertEqual([finding for _path, finding, _rule in check.tree_findings(tree)],
                         [finding for finding, _rule in first])
        self.assertEqual(check.findings("crates/alpha/Cargo.toml", b"[package]\n", **settled), [])

    def test_an_unreadable_source_is_reported_rather_than_passed(self) -> None:
        tree = _tree()
        tree["crates/alpha/src/lib.rs"] = b"\xff\xfe"
        tree["crates/beta/src/lib.rs"] = b"fn broken() { /* never closed\n"
        self.assertEqual(len(check.tree_findings(tree)), 2)


if __name__ == "__main__":
    unittest.main()
