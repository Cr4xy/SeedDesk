"""Host Rust must read gate outputs via `seeddesk_workflow::gate_outputs` (no pipe blocking or
symlink following; `.artifacts` literals refused by `make tree-check`) and other files via
`seeddesk_core::beneath` (enforced by `config/clippy-host-open/clippy.toml`); tests
`scripts/gate_output_check.py` and both Clippy configs.
"""

from __future__ import annotations

from pathlib import Path
import tomllib
import unittest

from tree_check_test_support import ROOT, ScannedPathsContractMixin, TreeCheckContractMixin
import gate_output_check  # noqa: E402
from gate_output_check import MARKER  # noqa: E402


class TheCheckerFindsEveryGateOutputName(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = gate_output_check
    default_path = "crates/seeddesk-merge-manager/src/landing.rs"
    dedent_source = False
    scanned_cases = [(
        ["crates/seeddesk-workflow/src/live_gate.rs",
         "crates/seeddesk-workflow/src/gate_outputs.rs",
         "crates/seeddesk-workflow/src/check_history/tests.rs",
         "crates/seeddesk-workflow/src/worktree_storage/journal_fold_tests.rs",
         "crates/seeddesk-merge-manager/src/validation.rs",
         "crates/seeddesk-merge-manager/src/tests/validation.rs",
         "crates/seeddesk-mutator-backend/src/gate/flake.rs",
         "crates/seeddesk-mutator-backend/src/host/runtime/flake_gate.rs",
         "crates/seeddesk-mutator-backend/src/host/wire_tests.rs",
         "crates/seeddesk-mutator-backend/src/agents/provider_state.rs",
         "crates/seeddesk-mutator/src/ui/view/status.rs",
         "scripts/test_job_gate.py"],
        ["crates/seeddesk-workflow/src/live_gate.rs",
         "crates/seeddesk-merge-manager/src/validation.rs",
         "crates/seeddesk-mutator-backend/src/gate/flake.rs",
         "crates/seeddesk-mutator-backend/src/host/runtime/flake_gate.rs"],
    )]
    repo_failure_message = (
        "read a gate's file through seeddesk_workflow::gate_outputs, or mark a name the host only writes, "
        f"removes or shows with `{MARKER} <reason>` (scripts/gate_output_check.py)"
    )

    def test_a_name_spelled_outside_gate_outputs_is_refused(self):
        read = 'let path = worktree.join(".artifacts/gate-status").join(name);\n'
        self.assertEqual(self.found(read), [".artifacts/gate-status"])
        joined = 'let state = root.join(".artifacts/flake-gate/state.json");\n'
        self.assertEqual(self.found(joined), [".artifacts/flake-gate/state.json"])
        formatted = 'let p = format!("{}/.artifacts/gate-progress/{attempt}/checks.json", root);\n'
        self.assertEqual(self.found(formatted), ["{}/.artifacts/gate-progress/{attempt}/checks.json"])

    def test_a_marked_name_stays_and_a_reasonless_mark_exempts_nothing(self):
        above = (f"// {MARKER} the host writes diagnostic logs here\n"
                 'pub const LOGS: &str = ".artifacts/diagnostic-output";\n')
        self.assertEqual(self.found(above), [])
        same_line = f'let p = root.join(".artifacts/x"); // {MARKER} the host only removes it\n'
        self.assertEqual(self.found(same_line), [])
        reasonless = f'// {MARKER}\nlet p = root.join(".artifacts/x");\n'
        self.assertEqual(self.found(reasonless), [".artifacts/x"])
        separated = f'// {MARKER} a reason\nlet x = 1;\nlet p = root.join(".artifacts/x");\n'
        self.assertEqual(self.found(separated), [".artifacts/x"])
        wrapped = (f"// {MARKER} names the folder in a log header\n"
                   "let header = json!(\n"
                   '    worktree.join(".artifacts/gate-progress"),\n'
                   ");\n")
        self.assertEqual(self.found(wrapped), [])

    def test_test_code_is_not_read(self):
        module = ("fn product() {}\n"
                  "#[cfg(test)]\n"
                  "mod tests {\n"
                  "    fn fixture() {\n"
                  '        let p = root.join(".artifacts/gate-status");\n'
                  "    }\n"
                  "}\n")
        self.assertEqual(self.found(module), [])
        item = ("#[cfg(test)]\n"
                'const FIXTURE: &str = ".artifacts/flake-gate";\n'
                'const PRODUCT: &str = ".artifacts/gate-status";\n')
        self.assertEqual(self.found(item), [".artifacts/gate-status"])
        declared = ('#[cfg(test)]\n#[path = "x_tests.rs"]\nmod tests;\n'
                    'const PRODUCT: &str = ".artifacts/gate-status";\n')
        self.assertEqual(self.found(declared), [".artifacts/gate-status"])
        spelled = 'let p = root.join(".artifacts/gate-status");\n'
        for path in ("crates/seeddesk-merge-manager/src/tests/validation.rs",
                     "crates/seeddesk-workflow/src/check_history/tests.rs",
                     "crates/seeddesk-mutator-backend/src/host/wire_tests.rs"):
            with self.subTest(path=path):
                self.assertEqual(gate_output_check.scanned([path]), [])
        self.assertEqual(self.found(spelled), [".artifacts/gate-status"])

    def test_text_that_only_mentions_the_folder_is_none(self):
        self.assertEqual(self.found("// reads .artifacts/gate-status/<attempt>.json\nfn f() {}\n"), [])
        self.assertEqual(self.found("/// below `.artifacts/`, which Git ignores\nfn f() {}\n"), [])


#: What every host-open entry's reason names: the opener, and the mark that exempts a statement.
OPENER = "seeddesk_core::beneath::open_regular_file"
HOST_OPEN_MARK = "// host-open:"


def _entries(path: Path) -> dict[str, dict]:
    document = tomllib.loads(path.read_text(encoding="utf-8"))
    return {entry["path"]: entry for entry in document.get("disallowed-methods", [])}


class HostOpenConfiguration(unittest.TestCase):
    """Ensures `config/clippy-host-open/clippy.toml` bans every host-open item for Merge Manager and
    `seeddesk-workflow`; alias/path resolution enforcement is tested in
    `tests/vm/test_clippy_early.py`.
    """

    configuration = ROOT / "config/clippy-host-open/clippy.toml"

    def assert_refused(self, *items: str) -> None:
        entries = _entries(self.configuration)
        for item in items:
            with self.subTest(item=item):
                self.assertIn(item, entries)
                reason = entries[item]["reason"]
                self.assertIn(OPENER, reason)
                self.assertIn("open_regular_file_at", reason)
                self.assertIn(HOST_OPEN_MARK, reason)

    def test_file_open(self):
        self.assert_refused("std::fs::File::open")

    def test_every_open_options_however_it_was_made(self):
        # `OpenOptions::new().read(true).open(p)`, `File::options().read(true).open(p)` and
        # `fs::File::options()…open(p)` all call this one method.
        self.assert_refused("std::fs::OpenOptions::open")

    def test_the_whole_file_helpers(self):
        self.assert_refused("std::fs::read", "std::fs::read_to_string", "std::fs::copy", "std::fs::write",
                            "std::fs::File::create")

    def test_sqlite_opens(self):
        self.assert_refused("rusqlite::Connection::open", "rusqlite::Connection::open_with_flags",
                            "rusqlite::Connection::open_with_flags_and_vfs",
                            "rusqlite::Connection::open_in_memory_with_flags")

    def test_rustix_opens(self):
        self.assert_refused("rustix::fs::open", "rustix::fs::openat", "rustix::fs::openat2")

    def test_libc_opens(self):
        self.assert_refused("libc::open", "libc::open64", "libc::openat", "libc::openat64", "libc::creat",
                            "libc::fopen")

    def test_items_a_package_may_lack_resolve_once_it_has_them(self):
        entries = _entries(self.configuration)
        for path, entry in entries.items():
            with self.subTest(path=path):
                core_std = path.startswith("std::") and not path.endswith(("_buffered",))
                self.assertEqual(entry.get("allow-invalid", False), not core_std)

    def test_the_configuration_changes_no_other_lint(self):
        document = tomllib.loads(self.configuration.read_text(encoding="utf-8"))
        self.assertEqual(set(document), {"disallowed-methods"})

    def test_the_root_configuration_refuses_a_fixture_path_outside_a_marked_test(self):
        entries = _entries(ROOT / "clippy.toml")
        entry = entries["seeddesk_workflow::gate_outputs::fixture_path"]
        self.assertIn("gate_outputs::open or read", entry["reason"])
        self.assertIn("// gate-output: writes a test fixture", entry["reason"])
        self.assertTrue(entry["allow-invalid"])


if __name__ == "__main__":
    unittest.main()
