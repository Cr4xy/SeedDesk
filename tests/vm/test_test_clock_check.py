"""Tests scripts/test_clock_check.py (enforced by make tree-check): keeps test-clock activation keys
confined to readers/harness, readers off env vars, and HARNESS_CLOCK_VARIABLE gated under its test
feature.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import TreeCheckContractMixin
import test_clock_check  # noqa: E402
from test_clock_check import KEYS_ALLOWED, READERS, findings, scanned, tree_findings  # noqa: E402

CORE, ROOT_COPY = READERS


def _found(path: str, source: str) -> list[str]:
    return [finding.split(": ", 1)[1] for finding, _rule in findings(path, textwrap.dedent(source).encode())]


class OnlyTheReadersNameTheKeys(TreeCheckContractMixin, unittest.TestCase):
    check_module = test_clock_check

    def test_the_word_or_the_directory_elsewhere_is_refused(self):
        self.assertEqual(_found("src/bin/seeddeskctl/session/account.rs", """
            fn held() -> bool {
                std::fs::read_to_string("/proc/cmdline").unwrap().contains("seeddesk.test_clock=allowed")
            }
            """), ['std::fs::read_to_string("/proc/cmdline").unwrap().contains("seeddesk.test_clock=allowed")'])
        self.assertEqual(_found("tools/fresh-install/login.py", """
            guest.ssh('sudo touch /run/seeddesk-test-clock/clock')
            """), ["guest.ssh('sudo touch /run/seeddesk-test-clock/clock')"])
        self.assertEqual(_found("root/package/kernel/unit.service", "ExecStart=/bin/rm -f /run/seeddesk-test-clock/clock\n"),
                         ["ExecStart=/bin/rm -f /run/seeddesk-test-clock/clock"])

    def test_the_readers_the_harness_tests_and_documents_may_name_them(self):
        for path in KEYS_ALLOWED:
            self.assertEqual(_found(path, 'const WORD: &str = "seeddesk.test_clock=allowed";\n'), [], path)
        for path in ("crates/seeddesk-core/src/clock/held_tests.rs", "tests/vm/test_held_clock.py",
                     "root/tests/test_console_login.py", "docs/agents/reference/TESTING.md", "README.md"):
            self.assertEqual(scanned([path]), [], path)
        self.assertEqual(scanned(["root/package/console/console-login", "src/a.rs", "picture.png"]),
                         ["root/package/console/console-login", "src/a.rs"])


class TheReadersReadNoEnvironment(unittest.TestCase):
    def test_an_environment_read_in_a_reader_is_refused_outside_its_tests(self):
        for path in READERS:
            self.assertEqual(_found(path, """
                fn allowed() -> bool {
                    std::env::var_os("SEEDDESK_TEST_CLOCK").is_some()
                }
                #[cfg(test)]
                mod tests {
                    fn child() { std::env::var_os("SEEDDESK_HELD_CLOCK_CHILD"); }
                }
                """), ['std::env::var_os("SEEDDESK_TEST_CLOCK").is_some()'], path)
        # Elsewhere the environment is no business of this check.
        self.assertEqual(_found("src/bin/seeddeskctl.rs", 'fn f() { std::env::var_os("HOME"); }\n'), [])


class TheHarnessClockStaysUnderItsFeature(unittest.TestCase):
    def test_an_ungated_read_of_its_variable_is_refused(self):
        self.assertEqual(_found("crates/seeddesk-desktop/src/launch.rs", """
            fn harness() -> Option<std::ffi::OsString> {
                std::env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE)
            }
            fn literal() { std::env::var("SEEDDESK_HARNESS_CLOCK").ok(); }
            #[cfg(not(feature = "harness-clock"))]
            fn negated() { env::var_os(HARNESS_CLOCK_VARIABLE); }
            """), ["std::env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE)",
                   'fn literal() { std::env::var("SEEDDESK_HARNESS_CLOCK").ok(); }',
                   "fn negated() { env::var_os(HARNESS_CLOCK_VARIABLE); }"])

    def test_a_read_under_the_feature_a_test_or_a_gated_module_passes(self):
        self.assertEqual(_found("crates/seeddesk-merge-manager/src/cli.rs", """
            /// Only a harness-clock build reads it.
            #[cfg(feature = "harness-clock")]
            fn harness_validation_command() -> Option<()> {
                env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE)?;
                None
            }
            #[cfg(any(test, feature = "harness-clock"))]
            pub mod harness {
                pub(super) fn current() {
                    let path = std::env::var_os(super::HARNESS_CLOCK_VARIABLE);
                }
            }
            #[cfg(test)]
            mod tests {
                fn t() { std::env::var_os(HARNESS_CLOCK_VARIABLE); }
            }
            """), [])
        helper = "crates/seeddesk-desktop/src/network_locations_harness.rs"
        contents = {"crates/seeddesk-desktop/src/main.rs": b"#[cfg(test)]\nmod network_locations_harness;\n",
                    helper: b"fn f() { std::env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE); }\n"}
        self.assertEqual([path for path, _finding, _rule in tree_findings(contents)], [])
        contents["crates/seeddesk-desktop/src/main.rs"] = b"mod network_locations_harness;\n"
        self.assertEqual([path for path, _finding, _rule in tree_findings(contents)], [helper])
        contents["crates/seeddesk-desktop/src/main.rs"] = (
            b'#[cfg(test)]\n#[path = "network_locations_harness.rs"]\nmod harness;\n')
        self.assertEqual([path for path, _finding, _rule in tree_findings(contents)], [])


class TheReviewedGapsStayClosed(unittest.TestCase):
    def test_the_readers_vectors_stay_equal(self):
        from test_clock_check import VECTORS
        same = {VECTORS[0]: b'[{"file": "hold login.*", "verdict": "on"}]', VECTORS[1]: b'[{"file": "hold login.*", "verdict": "on"}]'}
        self.assertEqual(tree_findings(same), [])
        differs = dict(same)
        differs[VECTORS[1]] = b'[]'
        self.assertEqual([path for path, _finding, _rule in tree_findings(differs)], [VECTORS[1]])

    def test_a_user_space_watchdog_named_like_a_login_wait_is_refused(self):
        self.assertEqual(_found("crates/seeddesk-desktop/src/session.rs",
                                'const WAIT: Watchdog = Watchdog::named("login.ready");\n'),
                         ['const WAIT: Watchdog = Watchdog::named("login.ready");'])
        self.assertEqual(_found("root/spawner/login.rs", 'fn f() { "login.opened"; }\n'), [])

    def test_a_split_or_aliased_taking_of_the_keys_or_a_split_login_watchdog_is_refused(self):
        self.assertEqual(len(_found("tests/vm/vm_acceptance/other.py",
                                    "from .held_clock import (\n    rules,\n    CLOCK_FILE,\n)\n")), 1)
        self.assertEqual(len(_found("tests/vm/vm_acceptance/other.py",
                                    "import vm_acceptance.held_clock as h\nprint(h.KERNEL_WORD)\n")), 1)
        self.assertEqual(len(_found("tests/vm/vm_acceptance/other.py",
                                    "from vm_acceptance import held_clock\nprint(held_clock.CLOCK_FILE)\n")), 1)
        self.assertEqual(_found("tests/vm/vm_acceptance/other.py",
                                "from vm_acceptance import held_clock\nprint(held_clock.rules)\n"), [])
        self.assertEqual(len(_found("crates/seeddesk-desktop/src/session.rs",
                                    'const WAIT: Watchdog = Watchdog::named(\n    "login.ready",\n);\n')), 1)

    def test_a_python_file_the_rule_cannot_parse_fails_it(self):
        found = _found("tests/vm/vm_acceptance/other.py", "def broken(:\n")
        self.assertEqual(len(found), 1)
        self.assertIn("cannot be read", findings("tests/vm/vm_acceptance/other.py", b"def broken(:\n")[0][0])

    def test_another_module_taking_the_harness_keys_is_refused(self):
        self.assertEqual(len(_found("tests/vm/vm_acceptance/other.py",
                                    "from .held_clock import CLOCK_FILE, rules\n")), 1)
        self.assertEqual(_found("tests/vm/vm_acceptance/provisioning.py", "from .held_clock import KERNEL_WORD\n"), [])
        self.assertEqual(_found("tests/vm/vm_acceptance/other.py", "from .held_clock import TestClock\n"), [])


if __name__ == "__main__":
    unittest.main()
