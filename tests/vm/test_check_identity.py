"""Contract tests for scripts/check_identity.py check identities and body-change rules, which key
check history and reports; verifies the VM side against the live harness registry so static parsing
and runtime cannot drift.
"""

from __future__ import annotations

import os
from pathlib import Path
import sys
import unittest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import check_identity  # noqa: E402


class IdentityStringTests(unittest.TestCase):
    def test_an_identity_names_its_tier_and_carries_no_whitespace(self) -> None:
        self.assertEqual(
            check_identity.check_identity("root", "seeddesk::a::b"),
            "root:seeddesk::a::b",
        )
        with self.assertRaises(ValueError):
            check_identity.check_identity("nonsense", "a")
        with self.assertRaises(ValueError):
            check_identity.check_identity("root", "a b")
        with self.assertRaises(ValueError):
            check_identity.check_identity("root", "")

    def test_the_tier_order_is_cheapest_first(self) -> None:
        # The lane runs tiers in this order so a failure that costs seconds is
        # reported before one that costs an hour is started.
        self.assertEqual(
            check_identity.TIERS, ("harness", "root", "app", "vm")
        )


class HarnessIdentityTests(unittest.TestCase):
    module = """
import unittest


DEADLINE_SECONDS = 4.0


class Helper:
    def test_not_collected(self):
        pass


class OneCase(unittest.TestCase):
    def test_first(self):
        self.assertTrue(True)

    def test_second(self):
        wait(deadline_seconds=2.0)

    @unittest.skip("deliberately not run")
    def test_skipped(self):
        pass

    def helper(self):
        pass


class Derived(OneCase):
    def test_third(self):
        pass
"""

    def checks(self, source: str, path: str = "tests/vm/test_example.py"):
        return {
            check.identity: check
            for check in check_identity.harness_checks(path, source)
        }

    def test_a_method_is_named_by_the_dotted_name_unittest_takes(self) -> None:
        found = self.checks(self.module)
        self.assertIn("harness:test_example.OneCase.test_first", found)
        self.assertEqual(
            found["harness:test_example.OneCase.test_first"].selector,
            "test_example.OneCase.test_first",
        )

    def test_a_class_that_only_extends_a_local_test_case_is_collected(self) -> None:
        self.assertIn("harness:test_example.Derived.test_third", self.checks(self.module))

    def test_a_class_that_is_not_a_test_case_is_not_collected(self) -> None:
        self.assertNotIn(
            "harness:test_example.Helper.test_not_collected", self.checks(self.module)
        )

    def test_a_declared_skip_is_excluded_rather_than_selected(self) -> None:
        # A check the gate never executes cannot fail the gate, so admission
        # control neither admits nor refuses it.
        excluded = self.checks(self.module)["harness:test_example.OneCase.test_skipped"]
        self.assertIsNotNone(excluded.excluded)
        self.assertIn("never executes it", excluded.excluded or "")

    def test_a_comment_or_a_reflow_is_not_a_change_to_the_body(self) -> None:
        before = self.checks(self.module)
        after = self.checks(
            self.module.replace(
                "    def test_first(self):\n        self.assertTrue(True)\n",
                "    def test_first(self):\n        # a new comment\n"
                "        self.assertTrue(\n            True\n        )\n",
            )
        )
        self.assertEqual(
            before["harness:test_example.OneCase.test_first"].body,
            after["harness:test_example.OneCase.test_first"].body,
        )

    def test_a_changed_assertion_is_a_change_to_the_body(self) -> None:
        before = self.checks(self.module)
        after = self.checks(self.module.replace("self.assertTrue(True)", "self.assertTrue(False)"))
        self.assertNotEqual(
            before["harness:test_example.OneCase.test_first"].body,
            after["harness:test_example.OneCase.test_first"].body,
        )

    def test_a_budget_is_read_from_the_call_site_and_from_the_module(self) -> None:
        budgets = dict(self.checks(self.module)["harness:test_example.OneCase.test_second"].budgets)
        self.assertEqual(budgets["DEADLINE_SECONDS"], 4.0)
        self.assertEqual(budgets["OneCase.test_second(deadline_seconds)"], 2.0)


class RustIdentityTests(unittest.TestCase):
    source = """
//! A module of tests.

fn production() -> u32 { 1 }

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT_SECONDS: u64 = 5;

    #[test]
    fn a_plain_check() {
        assert_eq!(production(), 1);
    }

    #[test]
    #[ignore]
    fn a_check_the_gate_never_runs() {
        assert!(true);
    }

    #[test]
    fn a_check_with_a_deadline() {
        std::thread::sleep(Duration::from_secs(3));
    }

    mod nested {
        #[test]
        fn a_nested_check() {}
    }

    fn a_helper() {}
}
"""

    def checks(self, source: str, path: str = "src/thing.rs"):
        return {
            check.identity: check
            for check in check_identity.rust_checks(
                path, source, package="seeddesk", tier="root", container="seeddesk"
            )
        }

    def test_a_check_is_named_by_its_package_and_libtest_name(self) -> None:
        found = self.checks(self.source)
        self.assertIn("root:seeddesk::thing::tests::a_plain_check", found)
        self.assertEqual(
            found["root:seeddesk::thing::tests::a_plain_check"].selector,
            "thing::tests::a_plain_check",
        )

    def test_a_nested_module_is_part_of_the_name(self) -> None:
        self.assertIn(
            "root:seeddesk::thing::tests::nested::a_nested_check",
            self.checks(self.source),
        )

    def test_the_names_alone_are_the_checks_selectors_in_order(self) -> None:
        # `rust_test_names` reads a file through the same walk as `rust_checks`,
        # for a reader that needs a whole package's names and nothing else.
        checks = check_identity.rust_checks(
            "src/thing.rs", self.source, package="seeddesk", tier="root", container="seeddesk"
        )
        self.assertEqual(
            check_identity.rust_test_names("src/thing.rs", self.source),
            tuple(check.selector for check in checks),
        )
        masked, _comment = check_identity.mask_rust(self.source)
        self.assertEqual(
            check_identity.rust_test_names("src/thing.rs", self.source, module="desktop::tests", masked=masked),
            tuple("desktop::tests::" + check.selector.removeprefix("thing::") for check in checks),
        )
        self.assertEqual(check_identity.rust_test_names("README.md", self.source), ())

    def test_a_helper_beside_the_checks_is_not_one(self) -> None:
        self.assertNotIn("root:seeddesk::thing::tests::a_helper", self.checks(self.source))

    def test_an_ignored_check_is_excluded_rather_than_selected(self) -> None:
        excluded = self.checks(self.source)[
            "root:seeddesk::thing::tests::a_check_the_gate_never_runs"
        ]
        self.assertIn("#[ignore]", excluded.excluded or "")

    def test_a_file_and_its_mod_form_carry_the_same_identities(self) -> None:
        # `src/thing.rs` and `src/thing/mod.rs` are one module, so moving a
        # check between the two keeps every identity inside it.
        self.assertEqual(
            set(self.checks(self.source)),
            set(self.checks(self.source, "src/thing/mod.rs")),
        )

    def test_a_comment_is_not_a_change_and_a_string_is(self) -> None:
        commented = self.checks(
            self.source.replace(
                "assert_eq!(production(), 1);",
                "// explaining the assertion\n        assert_eq!(production(), 1);",
            )
        )
        self.assertEqual(
            self.checks(self.source)["root:seeddesk::thing::tests::a_plain_check"].body,
            commented["root:seeddesk::thing::tests::a_plain_check"].body,
        )
        retyped = self.checks(
            self.source.replace(
                "assert_eq!(production(), 1);",
                'assert_eq!(production(), 1, "a message the reader sees");',
            )
        )
        self.assertNotEqual(
            self.checks(self.source)["root:seeddesk::thing::tests::a_plain_check"].body,
            retyped["root:seeddesk::thing::tests::a_plain_check"].body,
        )

    def test_a_test_attribute_inside_a_string_or_comment_is_not_a_check(self) -> None:
        decoy = '''
fn documentation() {
    let sample = "#[test] fn not_a_check() {}";
    // #[test] fn also_not_a_check() {}
    /* #[test] fn nor_this() {} */
    let _ = sample;
}
'''
        self.assertEqual(self.checks(decoy), {})

    def test_a_raw_string_holding_braces_does_not_confuse_the_scanner(self) -> None:
        tricky = '''
#[cfg(test)]
mod tests {
    #[test]
    fn a_check_with_a_raw_string() {
        let _ = r#"} #[test] fn decoy() {} {"#;
        assert!(true);
    }

    #[test]
    fn the_check_after_it() {}
}
'''
        found = self.checks(tricky)
        self.assertIn("root:seeddesk::thing::tests::a_check_with_a_raw_string", found)
        self.assertIn("root:seeddesk::thing::tests::the_check_after_it", found)
        self.assertNotIn("root:seeddesk::thing::tests::decoy", found)

    def test_a_check_behind_a_visibility_keyword_keeps_its_attribute(self) -> None:
        found = self.checks(
            """
#[cfg(test)]
mod tests {
    #[test]
    pub fn a_public_check() {}
}
"""
        )
        self.assertIn("root:seeddesk::thing::tests::a_public_check", found)

    def test_a_duration_inside_the_check_is_read_as_a_budget(self) -> None:
        budgets = dict(
            self.checks(self.source)[
                "root:seeddesk::thing::tests::a_check_with_a_deadline"
            ].budgets
        )
        self.assertEqual(budgets["from_secs"], 3.0)
        self.assertEqual(budgets["WAIT_SECONDS"], 5.0)

    def test_a_module_path_is_derived_from_the_file(self) -> None:
        for path, expected in (
            ("src/lib.rs", ""),
            ("src/main.rs", ""),
            ("src/foo.rs", "foo"),
            ("src/foo/mod.rs", "foo"),
            ("src/foo/bar.rs", "foo::bar"),
            ("crates/seeddesk-mutator-backend/src/gate/broker.rs", "gate::broker"),
            ("apps/notepad/src/main.rs", ""),
        ):
            self.assertEqual(check_identity.rust_module_path(path), expected, path)
        self.assertIsNone(check_identity.rust_module_path("scripts/build.sh"))


class RustModulePathTests(unittest.TestCase):
    """Files are named by their compiled module path, not file path: desktop tests in src/tests/*.rs
    are include!d into desktop::tests, so file-based names (tests::status_bar::...) would match
    nothing under --exact.
    """

    MANIFEST = """
[package]
name = "demo"

[[bin]]
name = "probe"
path = "tests/probe/client.rs"
"""

    FILES = {
        "demo/src/lib.rs": "pub mod shell;\nmod flat;\n",
        "demo/src/shell/mod.rs": (
            "#[cfg(test)]\n#[path = \"../suite/mod.rs\"]\nmod tests;\n"
        ),
        "demo/src/suite/mod.rs": 'include!("cases.rs");\nmod helpers;\n',
        "demo/src/suite/cases.rs": "#[test]\nfn a_case() {}\n",
        "demo/src/suite/helpers.rs": "#[test]\nfn a_helper_check() {}\n",
        "demo/src/flat.rs": "mod inner;\n#[cfg(test)]\nmod tests {\n    mod deeper;\n}\n",
        "demo/src/flat/inner.rs": "#[test]\nfn an_inner_check() {}\n",
        "demo/src/flat/tests/deeper.rs": "#[test]\nfn a_deeper_check() {}\n",
        "demo/src/main.rs": "fn main() {}\n#[test]\nfn a_binary_check() {}\n",
        "demo/src/bin/tool.rs": '#[path = "tool/parts.rs"]\nmod parts;\nfn main() {}\n',
        "demo/src/bin/tool/parts.rs": "mod sub;\n#[test]\nfn a_part_check() {}\n",
        "demo/src/bin/tool/sub.rs": "#[test]\nfn a_sub_check() {}\n",
        "demo/tests/wire.rs": "#[test]\nfn a_wire_check() {}\n",
        "demo/tests/probe/client.rs": "fn main() {}\n#[test]\nfn a_probe_check() {}\n",
        "demo/src/never_declared.rs": "#[test]\nfn an_orphan() {}\n",
    }

    def modules(self) -> dict[str, tuple[str, ...]]:
        roots = check_identity.rust_crate_roots("demo", self.MANIFEST, self.FILES)
        return check_identity.rust_module_paths(roots, self.FILES.get)

    def names(self) -> set[str]:
        modules = self.modules()
        return {
            check.selector
            for path, source in self.FILES.items()
            if path in modules
            for check in check_identity.rust_checks(
                path,
                source,
                package="demo",
                tier="root",
                container="demo",
                module=modules[path][0],
            )
        }

    def test_every_target_is_a_crate_root_of_its_own(self) -> None:
        roots = check_identity.rust_crate_roots("demo", self.MANIFEST, self.FILES)
        self.assertEqual(roots[0], "demo/src/lib.rs", "the library is read first")
        self.assertEqual(
            set(roots),
            {
                "demo/src/lib.rs",
                "demo/tests/probe/client.rs",
                "demo/src/main.rs",
                "demo/src/bin/tool.rs",
                "demo/tests/wire.rs",
            },
        )

    def test_an_included_file_is_named_by_the_module_that_includes_it(self) -> None:
        self.assertEqual(self.modules()["demo/src/suite/cases.rs"], ("shell::tests",))
        self.assertIn("shell::tests::a_case", self.names())

    def test_a_path_attribute_file_looks_for_its_children_beside_itself(self) -> None:
        # rustc reads every `#[path]` file as if it were a `mod.rs`, so the
        # `mod sub;` in `tool/parts.rs` is `tool/sub.rs`, not `tool/parts/sub.rs`.
        self.assertEqual(self.modules()["demo/src/bin/tool/sub.rs"], ("parts::sub",))
        self.assertEqual(
            self.modules()["demo/src/suite/helpers.rs"], ("shell::tests::helpers",)
        )

    def test_what_an_included_file_declares_is_found_beside_that_file(self) -> None:
        # rustc reads an `include!`d file's own `mod` declarations from the
        # directory that file is in, not from the including module's, so
        # `mod piece;` here is `woven_parts/piece.rs` and `woven::piece`.
        files = {
            "demo/src/main.rs": "mod woven;\nfn main() {}\n",
            "demo/src/woven.rs": 'include!("woven_parts/body.rs");\n',
            "demo/src/woven_parts/body.rs": "mod piece;\n",
            "demo/src/woven_parts/piece.rs": "#[test]\nfn a_woven_check() {}\n",
        }
        roots = check_identity.rust_crate_roots("demo", '[package]\nname = "demo"\n', files)
        modules = check_identity.rust_module_paths(roots, files.get)
        self.assertEqual(modules.get("demo/src/woven_parts/piece.rs"), ("woven::piece",))

    def test_declarations_are_read_wherever_code_puts_them(self) -> None:
        # Numbers, punctuation and a lone `#` stand between items without a
        # space; each walk of one revision may share the declarations it read.
        files = {
            "src/lib.rs": 'const A: u32 = 0x1f;mod first;#[path = "other.rs"]mod second;\n'
                          'fn f() -> u8 { 1u8 }pub(crate)mod third;# not an attribute\n'
                          'mod inline { mod nested; }\ninclude!("pasted.rs");',
            "src/first.rs": "", "src/other.rs": "", "src/third.rs": "", "src/inline/nested.rs": "",
            "src/pasted.rs": "mod beside;", "src/beside.rs": "",
        }
        expected = {"src/lib.rs": ("",), "src/first.rs": ("first",), "src/other.rs": ("second",),
                    "src/third.rs": ("third",), "src/inline/nested.rs": ("inline::nested",),
                    "src/pasted.rs": ("",), "src/beside.rs": ("beside",)}
        self.assertEqual(check_identity.rust_module_paths(("src/lib.rs",), files.get), expected)
        declarations = {"src/lib.rs": check_identity.rust_declarations(
            files["src/lib.rs"], check_identity.mask_rust(files["src/lib.rs"])[0])}
        self.assertEqual(check_identity.rust_module_paths(("src/lib.rs",), files.get, declarations=declarations),
                         expected)
        self.assertEqual(set(declarations), set(expected))

    def test_a_flat_file_looks_for_its_children_below_its_own_name(self) -> None:
        names = self.names()
        self.assertIn("flat::inner::an_inner_check", names)
        self.assertIn("flat::tests::deeper::a_deeper_check", names)

    def test_a_target_root_names_its_checks_at_the_top(self) -> None:
        names = self.names()
        for name in ("a_binary_check", "a_wire_check", "a_probe_check", "parts::a_part_check"):
            self.assertIn(name, names)

    def test_a_file_no_target_reaches_is_left_to_its_path(self) -> None:
        self.assertNotIn("demo/src/never_declared.rs", self.modules())

    def test_a_discovery_the_manifest_switched_off_is_not_made(self) -> None:
        roots = check_identity.rust_crate_roots(
            "demo", '[package]\nname = "demo"\nautotests = false\n', self.FILES
        )
        self.assertNotIn("demo/tests/wire.rs", roots)

    def test_the_desktop_suite_is_named_by_the_module_it_is_included_into(self) -> None:
        # Held against the real tree, because that is where it went wrong.
        directory = "crates/seeddesk-desktop"
        files = [
            path.relative_to(ROOT).as_posix()
            for path in (ROOT / directory).rglob("*.rs")
        ]

        def read(path: str) -> str | None:
            try:
                return (ROOT / path).read_text(encoding="utf-8")
            except OSError:
                return None

        roots = check_identity.rust_crate_roots(
            directory, read(f"{directory}/Cargo.toml") or "", files
        )
        modules = check_identity.rust_module_paths(roots, read)
        self.assertEqual(
            modules[f"{directory}/src/tests/status_bar.rs"][0], "desktop::tests"
        )
        self.assertEqual(modules[f"{directory}/tests/protocol_compatibility.rs"], ("",))


class BudgetComparisonTests(unittest.TestCase):
    def test_only_a_budget_that_grew_is_reported(self) -> None:
        widened = check_identity.widened_budgets(
            (("deadline_seconds", 2.0), ("interval", 0.5)),
            (("deadline_seconds", 8.0), ("interval", 0.5)),
        )
        self.assertEqual([change.name for change in widened], ["deadline_seconds"])
        self.assertEqual((widened[0].before, widened[0].after), (2.0, 8.0))

    def test_a_tightened_budget_is_not_a_widening(self) -> None:
        self.assertEqual(
            check_identity.widened_budgets(
                (("deadline_seconds", 8.0),), (("deadline_seconds", 2.0),)
            ),
            (),
        )

    def test_a_budget_only_the_candidate_states_is_not_a_widening(self) -> None:
        # It is new, and the repetitions are what say whether it is enough.
        self.assertEqual(
            check_identity.widened_budgets((), (("deadline_seconds", 8.0),)), ()
        )

    def test_two_budgets_written_with_one_keyword_stay_distinguishable(self) -> None:
        widened = check_identity.widened_budgets(
            (("seconds", 1.0), ("seconds", 5.0)),
            (("seconds", 1.0), ("seconds", 9.0)),
        )
        self.assertEqual([(c.before, c.after) for c in widened], [(5.0, 9.0)])


class VmCaseIdentityTests(unittest.TestCase):
    registry = (ROOT / "tests/vm/vm_acceptance/registry.py").read_text(encoding="utf-8")

    def declarations(self):
        return check_identity.vm_case_declarations(self.registry)

    @staticmethod
    def _live_graphs():
        from vm_acceptance.registry import VM_SCENARIO_GRAPHS
        return VM_SCENARIO_GRAPHS

    def _live_cases(self):
        return [(mode, case) for mode, graph in self._live_graphs().items() for case in graph.cases]

    def test_the_static_reading_names_exactly_the_registry_the_harness_imports(
        self,
    ) -> None:
        # The selector parses the registry source instead of importing it so it can inspect either
        # candidate revision, and must match the live harness cases or the lane qualifies the wrong
        # set.
        imported = {(mode, case.case_id) for mode, case in self._live_cases()}
        self.assertEqual(
            {(entry.mode, entry.case_id) for entry in self.declarations()}, imported
        )

    def test_named_checks_match_the_callable_checks_in_the_live_registry(self) -> None:
        graphs = self._live_graphs()
        for entry in self.declarations():
            case = graphs[entry.mode].case(entry.case_id)
            self.assertEqual(entry.checks, tuple(check.check_id for check in case.checks))
            self.assertTrue(all(callable(check.function) for check in case.checks))

    def test_each_case_names_the_phase_function_the_registry_binds(self) -> None:
        bound = {(mode, case.case_id): case.function.__name__ for mode, case in self._live_cases()}
        for entry in self.declarations():
            self.assertEqual(bound[(entry.mode, entry.case_id)], entry.phase)

    def test_stress_and_machine_ending_cases_are_read_from_the_declaration(self) -> None:
        cases = self._live_cases()
        stress = {(mode, case.case_id) for mode, case in cases if case.kind.name == "STRESS"}
        ends = {(mode, case.case_id) for mode, case in cases if case.repetition.name == "ENDS_THE_MACHINE"}
        declarations = self.declarations()
        self.assertEqual(
            {(e.mode, e.case_id) for e in declarations if e.stress}, stress
        )
        self.assertEqual(
            {(e.mode, e.case_id) for e in declarations if e.ends_the_machine}, ends
        )

    def test_the_fixtures_a_case_requires_are_read_from_the_declaration(self) -> None:
        imported = {
            (mode, case.case_id): tuple(f"VmFixture.{fixture.name}" for fixture in case.requires)
            for mode, case in self._live_cases()
        }
        read = {
            (entry.mode, entry.case_id): entry.requires
            for entry in self.declarations()
        }
        self.assertEqual(read, imported)
        # A case that provides a fixture does not thereby require it.
        self.assertNotIn("VmFixture.DESKTOP_UID", read[("desktop", "services")])
        self.assertIn("VmFixture.DESKTOP_UID", read[("desktop", "reload")])

    def test_a_stress_case_is_excluded_because_no_acceptance_route_runs_it(self) -> None:
        stress = next(entry for entry in self.declarations() if entry.stress)
        check = check_identity.vm_check(stress, source_path="tests/vm/vm_acceptance/registry.py")
        self.assertEqual(check.identity, f"vm:{stress.mode}/{stress.case_id}")
        self.assertIn("STRESS", check.excluded or "")
