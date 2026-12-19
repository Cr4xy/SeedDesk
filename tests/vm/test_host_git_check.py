"""Tests scripts/host_git_check.py and enforces per-file raw-Git counts via make tree-check: Git on
agent/gate-writable folders must use crates/seeddesk-agent-git (treeGit), which disables programs
Git could spawn.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import ListedCheckContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import host_git_check  # noqa: E402


class TheCheckerFindsRawGitCalls(
    TreeCheckContractMixin, UnreadableFileContractMixin, ListedCheckContractMixin, unittest.TestCase
):
    check_module = host_git_check
    default_path = "crates/seeddesk-mutator-backend/src/workspace/t.rs"
    unreadable_samples = (b"\xff git\n",)
    unreadable_kwargs = {"listed": {}}
    listed_two_sites_source = """
        let a = Command::new("git").arg("status");
        let b = Command::new(GIT_PATH).arg("diff");
        """
    listed_two_sites_lines = "2, 3"
    listed_two_unlisted_expected = [
        'crates/seeddesk-mutator-backend/src/workspace/t.rs:2: let a = Command::new("git").arg("status");',
        'crates/seeddesk-mutator-backend/src/workspace/t.rs:3: let b = Command::new(GIT_PATH).arg("diff");',
    ]
    listed_clean_source = b"fn nothing() {}\n"
    listed_count_label = "raw Git calls"
    listed_self_path = "scripts/host_git_check.py"
    listed_other_path = "crates/seeddesk-mutator/src/frontend/t.rs"
    listed_gone_path = "crates/seeddesk-workflow/src/gone.rs"
    listed_non_scanned_path = "crates/seeddesk-agent-git/src/command.rs"
    listed_gone_message = "remove the entries of files that are gone from LISTED (scripts/host_git_check.py)"
    repo_failure_message = (
        "run Git on a folder an agent can write through seeddesk-agent-git (SDScheduler: treeGit), and lower "
        "its file's count in LISTED when a raw call goes (scripts/host_git_check.py)"
    )

    def sites_of(self, path: str, source: str) -> list[str]:
        return [text for _line, text in host_git_check.sites(path, textwrap.dedent(source))]

    def test_every_spelling_of_git_in_rust_is_a_site(self):
        self.assertEqual(self.sites_of("crates/seeddesk-workflow/src/x.rs", """
            let a = Command::new("git");
            let b = std::process::Command::new("/usr/bin/git");
            let c = Command::new( GIT_PATH );
            let d = Command::new("gitk");
            let e = Command::new(program);
            """), ['let a = Command::new("git");', 'let b = std::process::Command::new("/usr/bin/git");',
                   "let c = Command::new( GIT_PATH );"])

    def test_a_test_module_at_the_end_of_a_file_is_not_read(self):
        self.assertEqual(self.sites_of("crates/seeddesk-workflow/src/x.rs", """
            fn product() {}

            #[cfg(test)]
            mod tests {
                fn fixture() { Command::new("git"); }
            }
            """), [])

    def test_a_test_module_declaration_does_not_hide_product_code_below_it(self):
        self.assertEqual(self.sites_of("crates/seeddesk-workflow/src/x.rs", """
            #[cfg(test)]
            mod tests;

            #[cfg(test)]
            #[path = "extra_tests.rs"]
            mod extra;

            fn product() {
                Command::new("git");
            }
            """), ['Command::new("git");'])

    def test_only_the_four_crates_non_test_sources_and_sdscheduler_are_read(self):
        self.assertEqual(host_git_check.scanned([
            "crates/seeddesk-mutator-backend/src/workspace/merge.rs",
            "crates/seeddesk-mutator-backend/src/workspace/tests/merge.rs",
            "crates/seeddesk-mutator-backend/src/host/wire_tests.rs",
            "crates/seeddesk-mutator-backend/src/tests_prelude.rs",
            "crates/seeddesk-mutator/src/frontend/changed_files.rs",
            "crates/seeddesk-merge-manager/src/git.rs",
            "crates/seeddesk-workflow/src/chat_range.rs",
            "crates/seeddesk-agent-git/src/command.rs",
            "crates/seeddesk-core/src/lib.rs",
            "sdscheduler/src/host.cpp",
            "sdscheduler/tests/tests.cpp",
        ]), [
            "crates/seeddesk-mutator-backend/src/workspace/merge.rs",
            "crates/seeddesk-mutator/src/frontend/changed_files.rs",
            "crates/seeddesk-merge-manager/src/git.rs",
            "crates/seeddesk-workflow/src/chat_range.rs",
            "sdscheduler/src/host.cpp",
        ])

    def test_an_sdscheduler_argument_vector_starting_with_git_is_a_site(self):
        self.assertEqual(self.sites_of("sdscheduler/src/x.cpp", """
            auto a = runLocal({"git", "-C", root, "rev-parse", "HEAD"});
            auto b = treeGit(tree, {"rev-parse", "HEAD"});
            std::vector<std::string> c{"git"};
            """), ['auto a = runLocal({"git", "-C", root, "rev-parse", "HEAD"});',
                   'std::vector<std::string> c{"git"};'])

    def test_a_script_line_runs_git_only_with_the_repository_it_was_given(self):
        self.assertEqual(self.sites_of("sdscheduler/src/x.cpp", '''
            const char* script = R"SH(
            set -eu
            git --git-dir="$origin" clone --shared -q "$origin" "$snap"
            git -C "$origin" rev-parse HEAD
            echo "git is not run here" # git status
            cd "$x" && git status
            )SH";
            '''), ['git -C "$origin" rev-parse HEAD', 'cd "$x" && git status'])

    def test_an_unclosed_raw_string_cannot_be_read(self):
        found = host_git_check.findings("sdscheduler/src/x.cpp", b'const char* s = R"SH(\ngit status\n', {})
        self.assertEqual(len(found), 1)
        self.assertIn("cannot be read", found[0][0])


if __name__ == "__main__":
    unittest.main()
