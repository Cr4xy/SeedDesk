"""
Tests `scripts/desktop_neighbour_check.py` (`make tree-check`): refuses desktop-store neighbours
missing from either purge list and Mutator account providers lacking a per-user store.
Guards against unpurged sidecar files like clipboard history left behind when omitted from removal
tables.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import ROOT, TreeCheckContractMixin
import desktop_neighbour_check as check  # noqa: E402

LOCATIONS = b"# names\nUSER_APPLICATION_STORE_NAME=user-applications\nOTHER=/var/lib/other\n"
FOOTPRINT = textwrap.dedent('''
    PROVIDER_HOMES = (
        ("claude", "CLAUDE_CONFIG_DIR", ".claude"),
        ("gemini", "ANTIGRAVITY_GEMINI_DIR", ".gemini"),
    )
    FOOTPRINT = (
        Entry("claude", "seeddesk-accounts", "Claude profiles", "Mutator", "credential", provider=True),
        Entry("gemini", "seeddesk-accounts", "Gemini profiles", "Mutator", "credential", provider=True),
        Entry("account", "data/state/desktop.json", "Remembered desktop layout", "desktop", "configuration"),
        Entry("account", "data/state/" + locations.resolve("USER_APPLICATION_STORE_NAME"), "Apps", "manager", "state"),
        Entry("account", "data/state/kept", "Kept", "broker", "state", True),
        Entry("home", "data/state/elsewhere", "Not the account", "broker", "state", True),
        *(Entry("account", "data/" + name, name, "broker", "state", True) for name in ("reports",)),
    )
''').encode()
ACCOUNT = b'''
    for name in ["data/state/desktop.json", "data/state/user-applications", "data/state/kept",
                 "data/state/elsewhere", "data/state/listed-only"] {}
'''
ACCOUNTS = b'''
/// A provider whose subscriptions can be connected several at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountProvider {
    // The first provider.
    Claude,
    #[allow(dead_code)]
    Gemini,
}
'''
BROKER = "src/compositor.rs"


def _findings(source: str, *, footprint: bytes = FOOTPRINT, account: bytes = ACCOUNT,
              accounts: bytes | None = ACCOUNTS) -> list[str]:
    contents = {check.LOCATIONS: LOCATIONS, check.FOOTPRINT: footprint, check.ACCOUNT: account,
                BROKER: textwrap.dedent(source).encode()}
    if accounts is not None:
        contents[check.ACCOUNTS] = accounts
    return [finding for path, finding, rule in check.tree_findings(contents)]


class Reader(unittest.TestCase):
    def test_settle_reads_account_rows_literals_and_resolved_names(self):
        settled = check.settle({check.LOCATIONS: LOCATIONS, check.FOOTPRINT: FOOTPRINT, check.ACCOUNT: ACCOUNT})
        self.assertEqual(settled["footprint"], {"data/state/desktop.json", "data/state/user-applications",
                                                "data/state/kept"})
        self.assertIn("data/state/listed-only", settled["purged"])
        self.assertEqual(settled["locations"]["USER_APPLICATION_STORE_NAME"], "user-applications")

    def test_a_neighbour_in_both_lists_is_accepted(self):
        self.assertEqual(_findings('''
            let kept = desktop_store
                .path
                .parent()
                .expect("settings directory")
                .join("kept");
            fn beside(desktop_store: &Path) -> PathBuf {
                desktop_store.with_file_name(USER_APPLICATION_STORE)
            }
            const USER_APPLICATION_STORE: &str = crate::locations::USER_APPLICATION_STORE_NAME;
        '''), [])

    def test_a_neighbour_missing_from_both_lists_is_refused(self):
        self.assertEqual(_findings('''
            wayland.clipboard_history = ClipboardHistory::open(
                desktop_store
                    .path
                    .parent()
                    .expect("settings directory")
                    .join("clipboard-history"),
                sender,
            );
        '''), [f"{BROKER}:3: makes `clipboard-history` beside the desktop store, but FOOTPRINT has no account row "
               "`data/state/clipboard-history` and the account --purge list does not name "
               "\"data/state/clipboard-history\""])

    def test_each_list_is_required_on_its_own(self):
        self.assertEqual(_findings('let path = self.desktop_store.path.parent()?.join("listed-only");\n'),
                         [f"{BROKER}:1: makes `listed-only` beside the desktop store, but FOOTPRINT has no account "
                          "row `data/state/listed-only`"])
        self.assertEqual(_findings('let path = desktop_store.path.with_file_name("elsewhere");\n'),
                         [f"{BROKER}:1: makes `elsewhere` beside the desktop store, but FOOTPRINT has no account "
                          "row `data/state/elsewhere`"])
        footprint = FOOTPRINT.replace(b'"data/state/kept"', b'"data/state/kept-too"')
        self.assertEqual(_findings('let path = desktop_store.path.parent().unwrap().join("kept-too");\n',
                                   footprint=footprint),
                         [f"{BROKER}:1: makes `kept-too` beside the desktop store, but the account --purge list "
                          "does not name \"data/state/kept-too\""])

    def test_a_name_that_cannot_be_read_is_refused(self):
        found = _findings('let path = desktop_store.path.parent().unwrap().join(format!("{name}"));\n')
        self.assertEqual(len(found), 1)
        self.assertIn("cannot be read", found[0])
        found = _findings('let path = desktop_store.path.parent().unwrap().join(UNKNOWN_NAME);\n')
        self.assertEqual(len(found), 1)
        self.assertIn("`UNKNOWN_NAME` cannot be read", found[0])

    def test_other_paths_and_files_are_not_read(self):
        self.assertEqual(_findings('let path = other_store.path.parent().unwrap().join("anything");\n'), [])
        self.assertEqual(check.findings("scripts/user_footprint.py", b"desktop_store.path.parent().join('x')"), [])


class AccountProviders(unittest.TestCase):
    def test_settle_reads_the_provider_table_rows_and_variants(self):
        settled = check.settle({check.FOOTPRINT: FOOTPRINT, check.ACCOUNTS: ACCOUNTS})
        self.assertEqual(settled["provider_homes"], {"claude", "gemini"})
        self.assertEqual(settled["provider_rows"], {("claude", "seeddesk-accounts"), ("gemini", "seeddesk-accounts")})
        self.assertEqual(settled["providers"], ("Claude", "Gemini"))

    def test_every_provider_with_both_rows_is_accepted(self):
        self.assertEqual(_findings(""), [])

    def test_a_provider_missing_either_row_is_refused(self):
        accounts = ACCOUNTS.replace(b"Gemini,", b"Gemini,\n    Codex,")
        self.assertEqual(_findings("", accounts=accounts),
                         [f"{check.FOOTPRINT}: the account provider Codex has no PROVIDER_HOMES row `codex` and no "
                          "provider Entry(\"codex\", \"seeddesk-accounts\", …)"])
        footprint = FOOTPRINT.replace(b'    ("gemini", "ANTIGRAVITY_GEMINI_DIR", ".gemini"),\n', b"")
        self.assertEqual(_findings("", footprint=footprint),
                         [f"{check.FOOTPRINT}: the account provider Gemini has no PROVIDER_HOMES row `gemini`"])
        footprint = FOOTPRINT.replace(b'Entry("gemini", "seeddesk-accounts"', b'Entry("gemini", "elsewhere"')
        self.assertEqual(_findings("", footprint=footprint),
                         [f"{check.FOOTPRINT}: the account provider Gemini has no provider "
                          "Entry(\"gemini\", \"seeddesk-accounts\", …)"])

    def test_a_missing_provider_list_or_unreadable_table_is_refused(self):
        for accounts in (None, b"pub enum Backend { Codex }\n"):
            found = _findings("", accounts=accounts)
            self.assertEqual(len(found), 1)
            self.assertIn("the account provider list moved", found[0])
        footprint = FOOTPRINT.replace(b'("claude", "CLAUDE_CONFIG_DIR", ".claude"),', b"ROW,")
        found = _findings("", footprint=footprint)
        self.assertEqual(len(found), 1)
        self.assertIn("PROVIDER_HOMES cannot be read", found[0])

    def test_without_settled_context_nothing_is_judged(self):
        self.assertEqual(check.findings(check.FOOTPRINT, FOOTPRINT), [])


class TheRepositoryKeepsTheRule(TreeCheckContractMixin, unittest.TestCase):
    check_module = check

    def test_the_broker_clipboard_neighbours_are_seen(self):
        source = (ROOT / BROKER).read_text()
        settled = check.settle({path: (ROOT / path).read_bytes()
                                for path in (check.FOOTPRINT, check.LOCATIONS, check.ACCOUNT)})
        names = {check._name(match.group("argument"), source, settled["locations"])
                 for match in (*check._PARENT.finditer(source), *check._SIBLING.finditer(source))}
        self.assertLessEqual({"clipboard-history", "clipboard-spool"}, names)


if __name__ == "__main__":
    unittest.main()
