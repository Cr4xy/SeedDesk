"""Rust sources compiling in env-var-named wrapper-generated files break cross-checkout checked-test
comparison because other checkouts lack those files; scripts/compiled_input_check.py (via make
tree-check) rejects such includes unless checked-test records compare the variable's file properly.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import app_api  # noqa: E402
import compiled_input_check  # noqa: E402
from compiled_input_check import COMPARED  # noqa: E402


class TheCheckerFindsIncludesOfGeneratedFiles(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = compiled_input_check
    default_path = "crates/example/src/lib.rs"
    scanned_cases = [(
        ["crates/a/src/lib.rs", "src/main.rs", "apps/b/src/main.rs", "root/controller/lib.rs",
         "third-party/smithay/src/lib.rs", "crates/c/third-party/x/lib.rs",
         "app-repositories/ours/app/src/main.rs", "scripts/x.py", "crates/a/Cargo.toml"],
        ["crates/a/src/lib.rs", "src/main.rs", "apps/b/src/main.rs", "root/controller/lib.rs"],
    )]

    def test_an_include_of_a_file_a_wrapper_generates_is_refused(self):
        self.assertEqual(self.found('''
            const LICENCES: &str = include_str!(env!("SEEDDESK_GENERATED_LICENCES"));
            static TABLE: &[u8] = include_bytes!(
                concat!(env!("SEEDDESK_GENERATED_TABLE"), "/table.bin")
            );
            include!(concat!(env!("SEEDDESK_GENERATED_CODE"), "/code.rs"));
            '''), ["includes a file named by SEEDDESK_GENERATED_LICENCES",
                   "includes a file named by SEEDDESK_GENERATED_TABLE",
                   "includes a file named by SEEDDESK_GENERATED_CODE"])

    def test_source_build_script_output_and_the_compared_generated_files_are_accepted(self):
        self.assertEqual(self.found('''
            const MANIFEST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
            include!(concat!(env!("OUT_DIR"), "/generated.rs"));
            const CATALOG: &str = include_str!(env!("SEEDDESK_APP_CATALOG_JSON"));
            const NOTICES: &str = include_str!(env!("SEEDDESK_APP_NOTICE_INVENTORY"));
            const PLAIN: &str = include_str!("../data/plain.txt");
            const NAMED: &str = env!("SEEDDESK_BUILD_ID");
            '''), [])

    def test_the_notice_inventory_is_compared_under_the_name_the_app_interface_gives_it(self):
        self.assertIn(app_api.NOTICE_INVENTORY, COMPARED)


if __name__ == "__main__":
    unittest.main()
