"""Tests scripts/forbidden_text_check.py (run in make tree-check) for credential patterns and
retired terms; every credential sample here is assembled from parts so this file itself never
triggers the check.
"""

from __future__ import annotations

import unittest
from unittest import mock

from tree_check_test_support import ROOT, TreeCheckContractMixin
import forbidden_text_check  # noqa: E402
from forbidden_text_check import CREDENTIAL_RULE, TRANSITION, findings, gone, scanned, stale_findings  # noqa: E402


def _words(path: str, text: str) -> list[str]:
    return [finding for finding, _replacement in findings(path, text.encode())]


def _alnum(count: int) -> str:
    return ("Ab3" * count)[:count]


def _header(label: str) -> str:
    return "-----BEGIN " + label + "PRIVATE KEY" + (" BLOCK" if label == "PGP " else "") + "-----"


_OPENSSH_BODY_PREFIX = "b3BlbnNzaC1r" + "ZXktdjE"
REAL_SHAPED = (
    ("sk-ant-" + "api03-" + _alnum(93) + "AA", "an Anthropic API key (sk-ant-api03-…)"),
    ("sk-ant-" + "oat01-" + _alnum(80), "an Anthropic API key (sk-ant-oat01-…)"),
    ("sk-" + "proj-" + _alnum(74) + "T3Blbk" + "FJ" + _alnum(74), "an OpenAI API key (sk-proj-…)"),
    ("sk-" + "svcacct-" + _alnum(64), "an OpenAI API key (sk-svcacct-…)"),
    ("sk-" + _alnum(48), "an OpenAI API key (sk-…)"),
    ("gh" + "p_" + _alnum(36), "a GitHub token (ghp_…)"),
    ("gh" + "o_" + _alnum(36), "a GitHub token (gho_…)"),
    ("gh" + "s_" + _alnum(36), "a GitHub token (ghs_…)"),
    ("gh" + "u_" + _alnum(36), "a GitHub token (ghu_…)"),
    ("gh" + "r_" + _alnum(36), "a GitHub token (ghr_…)"),
    ("github" + "_pat_" + _alnum(22) + "_" + _alnum(59), "a GitHub token (github_pat_…)"),
    ("AK" + "IA" + "IOSFODNN7EXAMPLE", "an AWS access key id (AKIA…)"),
    ("AS" + "IA" + "Q3EGUJ4KQ7CCWX2Z", "an AWS access key id (ASIA…)"),
    ("AI" + "za" + _alnum(33) + "-_", "a Google API key (AIza…)"),
    ("ya" + "29." + _alnum(40), "a Google access token (ya29.…)"),
    ("1" + "//" + _alnum(40), "a Google refresh token (1//…)"),
    ("cr" + "sr_" + _alnum(64), "a Cursor API key (crsr_…)"),
    ("xo" + "xb-" + "1234567890-1234567890123-" + _alnum(24), "a Slack token (xoxb-…)"),
    ("xo" + "xp-" + "123456789012-123456789012-1234567890123-" + _alnum(32), "a Slack token (xoxp-…)"),
    ("hf" + "_" + _alnum(34), "a Hugging Face token (hf_…)"),
    ("np" + "m_" + _alnum(36), "an npm token (npm_…)"),
    ("ey" + "J" + _alnum(17) + "." + "ey" + "J" + _alnum(10) + "." + _alnum(20), "a JSON Web Token (eyJ…)"),
    (_OPENSSH_BODY_PREFIX + _alnum(24), f"a private key ({_OPENSSH_BODY_PREFIX})"),
    *((_header(label), f"a private key ({_header(label)})")
      for label in ("", "RSA ", "EC ", "OPENSSH ", "ENCRYPTED ", "PGP ")),
)


class TheCheckerFindsRealShapedCredentials(unittest.TestCase):
    def test_each_provider_format_is_refused_by_kind_and_prefix(self):
        for value, shown in REAL_SHAPED:
            with self.subTest(shown=shown):
                content = f"first line\nconst TOKEN: &str = \"{value}\";\n".encode()
                self.assertEqual(findings("crates/x/src/lib.rs", content),
                                 [(f"crates/x/src/lib.rs:2: looks like {shown}", CREDENTIAL_RULE)])

    def test_a_github_jwt_token_is_refused_as_a_jwt(self):
        jwt = "ey" + "J" + _alnum(18) + "." + "ey" + "J" + _alnum(12) + "." + _alnum(22)
        value = "gh" + "s_12345_" + jwt
        self.assertEqual(findings("a.txt", value.encode()),
                         [("a.txt:1: looks like a JSON Web Token (eyJ…)", CREDENTIAL_RULE)])

    def test_each_credential_format_is_refused_directly_after_common_escapes(self):
        escapes = (b"\\n", b"\\t", b"\\x0a", b"\\u000a", b"\\x1b[31m", b"\x1b[0m", b"%0A")
        for value, shown in REAL_SHAPED:
            for escape in escapes:
                with self.subTest(shown=shown, escape=escape):
                    content = b"prefix" + escape + value.encode() + b" suffix\n"
                    self.assertEqual(findings("a.txt", content),
                                     [(f"a.txt:1: looks like {shown}", CREDENTIAL_RULE)])

    def test_a_refusal_never_repeats_the_value(self):
        for value, shown in REAL_SHAPED:
            if shown.endswith(f"({value})"):
                continue
            with self.subTest(value=value[:8]):
                (finding, rule), = findings("a.txt", value.encode())
                self.assertNotIn(value, finding + rule)
                self.assertNotIn(value[-12:], finding + rule)

    def test_the_refusal_says_it_must_never_be_committed_and_how_to_write_a_fake(self):
        self.assertIn("real credential", CREDENTIAL_RULE)
        self.assertIn("must never be committed", CREDENTIAL_RULE)
        self.assertIn("from parts", CREDENTIAL_RULE)

    def test_short_placeholders_and_ordinary_names_pass(self):
        text = "\n".join([
            "gh" + "p_secret0123456789", "gh" + "o_test_secret_token_987654321", "gh" + "o_never_leak_this_token_999",
            "gh" + "s_the_work_leaf_between_a_job_and_a_guest",
            "np" + "m_global_canon npm_prefix_is_explicitly_granted",
            "sk-" + _alnum(47), "gh" + "p_" + _alnum(35), "AK" + "IA" + _alnum(15).upper(), "AI" + "za" + _alnum(34),
            "hf" + "_" + _alnum(33), "np" + "m_" + _alnum(35), "seeddesk-" + _alnum(48), "task-" + _alnum(48),
            r"\task-" + _alnum(48), "task-proj-" + _alnum(48),
            "ey" + "J" + _alnum(16) + "." + "ey" + "J" + _alnum(10) + "." + _alnum(20),
            "ey" + "J" + _alnum(17) + "." + "ey" + "J" + _alnum(9) + "." + _alnum(20),
            "ey" + "J" + _alnum(17) + "." + "ey" + "J" + _alnum(10) + "." + _alnum(19),
            "ya" + "29.short", "ya" + "29." + _alnum(39),
            "11" + "//" + _alnum(50), "1" + "//" + _alnum(39),
            "cr" + "sr_" + _alnum(63), "cr" + "sr_" + _alnum(65),
            "xo" + "xb-" + "short", "-----BEGIN " + "PUBLIC KEY-----", "-----BEGIN " + "CERTIFICATE-----",
            "hf" + "_" + "a" * 34 + "_tail", "AK" + "IA" + "A" * 17])
        self.assertEqual(_words("crates/x/src/lib.rs", text), [])

    def test_a_credential_is_refused_where_the_retired_words_are_not_looked_for(self):
        content = ("gh" + "p_" + _alnum(36)).encode() + b" stand_id = canal"
        for path in ("apps/settings/crates/ui/src/locales/service_es.json",
                     "app-repositories/example/src/lib.rs",
                     "scripts/forbidden_text_check.py",
                     "tests/vm/test_forbidden_text_check.py"):
            with self.subTest(path=path):
                expected = [f"{path}:1: looks like a GitHub token (ghp_…)"]
                if path.endswith("service_es.json"):
                    expected.append(f"{path}:1: 'stand_id'")
                self.assertEqual([finding for finding, _ in findings(path, content)], expected)

    def test_an_asset_repository_refuses_a_credential_but_not_retired_words(self):
        path = "app-repositories/example/src/lib.rs"
        self.assertEqual(_words(path, "stand_id = canal; High Prio; person-approved"), [])
        token = "gh" + "p_" + _alnum(36)
        self.assertEqual(_words(path, f"stand_id = canal; {token}"),
                         [f"{path}:1: looks like a GitHub token (ghp_…)"])

    def test_a_credential_in_a_file_that_is_not_utf8_is_still_found(self):
        (finding, _rule), = findings("a.txt", b"\xff\xfe " + ("np" + "m_" + _alnum(36)).encode())
        self.assertEqual(finding, "a.txt:1: looks like an npm token (npm_…)")


class TheCheckerFindsTheRetiredWords(unittest.TestCase):
    def test_the_queue_word_is_refused_alone_and_inside_identifiers(self):
        text = "\n".join(["Move to side canal", "let side_canal = SIDE_CANAL;", "runnerCanalVRuntime",
                          "Canals share the CPU", "wait code canal_fairness", "CANALS"])
        self.assertEqual(_words("crates/x/src/lib.rs", text), [
            "crates/x/src/lib.rs:1: 'canal'", "crates/x/src/lib.rs:2: 'canal'", "crates/x/src/lib.rs:2: 'CANAL'",
            "crates/x/src/lib.rs:3: 'Canal'", "crates/x/src/lib.rs:4: 'Canals'", "crates/x/src/lib.rs:5: 'canal'",
            "crates/x/src/lib.rs:6: 'CANALS'"])

    def test_words_that_only_hold_it_are_left_alone(self):
        self.assertEqual(_words("docs/x.md", "Guadalcanal, canalize, canalization, Canaletto, Nebenkanal"), [])

    def test_the_abbreviated_class_is_refused_in_every_spelling_but_high_priority_stays(self):
        text = "High Prio Topic\nHighPrio\nhigh_prio_root\nHigh-Prio\nhighprio\nHigh\nPrio\nHigh priority high_priority HighPriority"
        self.assertEqual(_words("docs/x.md", text), [
            "docs/x.md:1: 'High Prio'", "docs/x.md:2: 'HighPrio'", "docs/x.md:3: 'high_prio'",
            "docs/x.md:4: 'High-Prio'", "docs/x.md:5: 'highprio'", "docs/x.md:6: 'High\\nPrio'"])

    def test_a_saved_build_named_a_stand_is_refused_in_prose_commands_identifiers_and_files(self):
        lines = ["Saved stands", "the loaded stand is active", "switching to the selected stand.",
                 "make load-stand", "/usr/lib/seeddesk/seeddesk-stand list",
                 "seeddeskctl --stand-controller-v1 verify-stand", "record-ready-stand",
                 "let stand_id = read_stand_record_at(stand_dir)?;", "artifact/.stand-meta.json and stand.json",
                 "StandRecord SavedStandsStore", "SAVED_STANDS_DIRECTORY STAND_CLI_RELATIVE_PATH",
                 "root/stands/cli.py host_stands", "the stand helper", "pinned_stand"]
        self.assertEqual(_words("docs/x.md", "\n".join(lines)), [
            "docs/x.md:1: 'Saved stands'", "docs/x.md:2: 'loaded stand'", "docs/x.md:3: 'selected stand'",
            "docs/x.md:4: 'load-stand'", "docs/x.md:5: 'seeddesk-stand'", "docs/x.md:6: 'stand-controller'",
            "docs/x.md:6: 'verify-stand'", "docs/x.md:7: 'ready-stand'", "docs/x.md:8: 'stand_id'",
            "docs/x.md:8: 'stand_record'", "docs/x.md:8: 'stand_dir'", "docs/x.md:9: 'stand-meta'",
            "docs/x.md:9: 'stand.json'", "docs/x.md:10: 'StandRecord'", "docs/x.md:10: 'SavedStands'",
            "docs/x.md:11: 'SAVED_STANDS'", "docs/x.md:11: 'STAND_CLI'", "docs/x.md:12: 'root/stands'",
            "docs/x.md:12: 'host_stands'", "docs/x.md:13: 'stand helper'", "docs/x.md:14: 'pinned_stand'"])

    def test_the_verb_and_a_stand_in_are_left_alone(self):
        text = "\n".join([
            "A window stands on the screen the pointer stands on; see where things stand.",
            "fn the_switcher_stands_on_the_screen_the_pointer_is_on() {}",
            "let card_stands = attention_silence_stands;",
            "a stand-in, the stand_in, StandIn, STAND_IN, selected_stand_in_preserves, recorded stand-ins",
            "already stands, understand, standard, standing, standalone, outstanding",
            "Gespeicherte Stände, Desktop-Stand, Früheren Stand laden",
            "A microphone on its stand."])
        self.assertEqual(_words("crates/x/src/lib.rs", text), [])

    def test_each_refusal_names_the_replacement(self):
        (_finding, queue), = findings("a.txt", b"side canal")
        (_finding, priority), = findings("a.txt", b"High Prio")
        (_finding, saved_build), = findings("a.txt", b"saved stand")
        self.assertIn("queue", queue)
        self.assertIn("Priority", priority)
        self.assertIn("saved build", saved_build)

    def test_the_canal_refusal_says_what_to_do_for_a_waterway_or_a_foreign_word(self):
        (_finding, queue), = findings("a.txt", b"canal")
        self.assertIn("waterway", queue)
        self.assertIn("FOREIGN", queue)
        self.assertIn("locale.es.json", queue)
        self.assertTrue(queue.endswith("where it is an ordinary English word, add the file's path to FOREIGN"), queue)

    def test_the_stand_refusal_says_how_to_exempt_an_ordinary_stand_id(self):
        (_finding, saved_build), = findings("a.txt", b"stand_id")
        self.assertTrue(
            saved_build.endswith(
                "where stand is an ordinary word (a monitor's stand_id), name the file's path in place of None "
                "in this entry of WORDS in scripts/forbidden_text_check.py"
            ),
            saved_build,
        )

    def test_past_maintainer_decisions_phrased_as_the_persons_are_refused(self):
        text = "\n".join([
            "The person-approved check.",
            "Person-approved builds.",
            "Removed by the person's decision.",
            "Omitted by  the\nperson's   request.",
            "Kept by the person's rule.",
            "By the person's invitation, propose it.",
        ])
        self.assertEqual(_words("docs/x.md", text), [
            "docs/x.md:1: 'person-approved'",
            "docs/x.md:2: 'Person-approved'",
            "docs/x.md:3: \"by the person's decision\"",
            "docs/x.md:4: \"by  the\\nperson's   request\"",
            "docs/x.md:6: \"by the person's rule\"",
            "docs/x.md:7: \"By the person's invitation\"",
        ])
        (_finding, guidance), = findings("docs/x.md", b"person-approved")
        self.assertIn("maintainer", guidance)
        self.assertIn("whoever uses this copy", guidance)

    def test_ordinary_uses_of_the_person_pass(self):
        text = "\n".join([
            "The person approved this card.",
            "Where each program's new windows open, by the person's rules.",
            "The budget is the person's decision.",
            "Wait for the person's request.",
        ])
        self.assertEqual(_words("docs/x.md", text), [])

    def test_a_word_in_a_file_that_is_not_text_is_not_read(self):
        self.assertEqual(findings("a.bin", b"\xff canal"), [])

    def test_canal_is_left_alone_in_every_spanish_french_italian_and_brazilian_catalog_and_app_manifest(self):
        for path in ("apps/hardware-inspector/src/locale.es.json",
                     "apps/settings/crates/ui/src/locales/service_fr.json",
                     "apps/settings/src/pages/camera/camera-it.json", "apps/notepad/locales/pt_BR.json",
                     "apps/new-app/src/strings.es.json",
                     "apps/example/seeddesk-app.toml", "seeddesk-app.toml"):
            with self.subTest(path=path):
                self.assertEqual(_words(path, '{"channel": "Canal 2"}'), [])
                self.assertEqual(_words(path, '{"x": "High Prio"}'), [f"{path}:1: 'High Prio'"])
        for path in ("apps/settings/crates/ui/src/locales/service_de.json", "apps/notepad/locales/en.json",
                     "apps/x/src/notes.json", "apps/x/src/locale.es.toml", "apps/x/src/does.json"):
            with self.subTest(path=path):
                self.assertEqual(_words(path, '{"channel": "Canal 2"}'), [f"{path}:1: 'Canal'"])

    def test_the_words_are_not_looked_for_in_the_rule_itself(self):
        for path in ("scripts/forbidden_text_check.py", "tests/vm/test_forbidden_text_check.py"):
            with self.subTest(path=path):
                self.assertEqual(_words(path, "side canal, High Prio"), [])
        self.assertEqual(len(_words("scripts/notes.md", "side canal")), 1)

    def test_third_party_material_and_files_without_text_are_not_read_and_footage_is_scanned(self):
        paths = ["third-party/x/canal.txt", "apps/notepad/third-party/spelling/en_US.txt", "assets/key.der",
                 "assets/icon.PNG", "demos/clip.footage", "apps/settings/crates/ui/src/locales/service_es.json",
                 "scripts/forbidden_text_check.py", "tests/vm/test_forbidden_text_check.py"]
        self.assertEqual(scanned(paths), ["demos/clip.footage",
                                          "apps/settings/crates/ui/src/locales/service_es.json",
                                          "scripts/forbidden_text_check.py",
                                          "tests/vm/test_forbidden_text_check.py"])
        token = "gh" + "p_" + _alnum(36)
        self.assertEqual(_words("demos/clip.footage", f"note {token}\n"),
                         ["demos/clip.footage:1: looks like a GitHub token (ghp_…)"])


class TransitionLinesOnlyShrink(unittest.TestCase):
    LISTED = {"scripts/x.py": ('LEGACY_QUEUE_FIELD = "canal"',)}

    def test_a_listed_line_passes_wherever_it_stands_and_only_that_line(self):
        content = b'    LEGACY_QUEUE_FIELD = "canal"\nother = "canal"\n'
        with mock.patch.object(forbidden_text_check, "TRANSITION", self.LISTED):
            self.assertEqual([finding for finding, _ in findings("scripts/x.py", content)], ["scripts/x.py:2: 'canal'"])
            self.assertEqual([finding for finding, _ in findings("scripts/y.py", content)],
                             ["scripts/y.py:1: 'canal'", "scripts/y.py:2: 'canal'"])

    def test_a_listed_line_its_file_no_longer_holds_is_stale(self):
        with mock.patch.object(forbidden_text_check, "TRANSITION", self.LISTED):
            self.assertEqual(stale_findings({"scripts/x.py": b'LEGACY_QUEUE_FIELD = "canal"\n'}), [])
            (path, finding, rule), = stale_findings({"scripts/x.py": b"LEGACY_QUEUE_FIELD = 'queue'\n"})
            self.assertEqual(path, "scripts/x.py")
            self.assertIn("no longer holds the transition line", finding)
            self.assertIn("TRANSITION", rule)
            # A tree that holds none of the listed files, as a test's own small checkout, says nothing.
            self.assertEqual(stale_findings({}), [])

    def test_every_listed_file_is_one_the_rule_reads(self):
        self.assertEqual(scanned(TRANSITION), sorted(TRANSITION, key=list(TRANSITION).index))


class TheRepositoryHoldsNoForbiddenText(TreeCheckContractMixin, unittest.TestCase):
    check_module = forbidden_text_check

    def test_every_listed_transition_file_is_still_there(self):
        self.assertEqual(gone(ROOT), [])


class GeneralGuidesDoNotLeadToTheWishlist(unittest.TestCase):
    """Agents outside Maintainer Mode read these guides, and the mode is what offers the wishlist."""

    def test_every_general_guide_is_held_to_it(self):
        for path in ("AGENTS.md", "docs/agents/mutator.md", "docs/agents/README.md", "docs/agents/new-guide.md"):
            for word in ("Harness wishlist", "wish list", "harness_wishlist", "Wish-List"):
                with self.subTest(path=path, word=word):
                    self.assertEqual(len(findings(path, f"One line.\nRead the {word} first.\n".encode())), 1)

    def test_its_own_guide_reference_manuals_and_code_may_name_it(self):
        for path in ("docs/agents/wishlist.md", "docs/agents/reference/HARNESS_WISHLIST.md", "docs/MUTATOR.md",
                     "crates/seeddesk-mutator-backend/src/harness_wishlist.rs", "apps/x/AGENTS.md"):
            with self.subTest(path=path):
                self.assertEqual(findings(path, b"The Harness wishlist."), [])


if __name__ == "__main__":
    unittest.main()
