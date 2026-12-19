from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import pwd
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
import private_terms_check  # noqa: E402

#: The facts both sides read (`crates/seeddesk-workflow/src/private_terms/tests.rs`).
FIXTURE = ROOT / "crates/seeddesk-workflow/src/private_terms_fixture.json"
FIXTURE_LIST = "/home/someone/.config/seeddesk/private-terms.json"


def fixture() -> dict:
    return json.loads(FIXTURE.read_text())


def named(terms: list[dict]) -> dict[str, str]:
    return {term["term"]: term["match"] for term in terms}


def settled(facts: dict) -> list:
    terms, problems = private_terms_check.terms_of(facts)
    assert not problems, problems
    return [[term["term"], term["match"], term["reason"], term["allowed_in"]] for term in terms]


def git_environment(directory: Path) -> dict[str, str]:
    return {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": os.fspath(directory), "LANG": "C.UTF-8",
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}


def commit(root: Path, environment: dict[str, str], message: str = "first") -> str:
    signed = {f"GIT_{who}_{what}": value for who in ("AUTHOR", "COMMITTER")
              for what, value in (("NAME", "Someone"), ("EMAIL", "someone@example.invalid"),
                                  ("DATE", "1600000000 +0000"))}

    def git(*arguments: str) -> str:
        return subprocess.run(["git", "-C", os.fspath(root), *arguments], env={**environment, **signed}, check=True,
                              capture_output=True).stdout.decode().strip()

    root.mkdir(parents=True, exist_ok=True)
    git("init", "-q")
    git("commit", "-q", "--allow-empty", "-m", message)
    return git("rev-parse", "HEAD")


class TermsTests(unittest.TestCase):
    def test_the_fixture_gives_the_derived_terms_in_their_unambiguous_form_and_the_owners_own(self) -> None:
        terms, problems = private_terms_check.terms_of(fixture())
        self.assertEqual(problems, [])
        self.assertEqual(named(terms), {
            "/home/someone": "word", "/media/someone": "word", "/run/media/someone": "word",
            "someone@example.invalid": "text",
            "team-apps": "word", "https://git.example.invalid/team/team-apps": "text", "notes-vault": "word",
            "buildhost": "word", "192.0.2.10": "word", "builder@buildhost": "text", "builder@192.0.2.10": "text",
            "/srv/vault": "text", "Example Board X1": "text", "quietword": "word",
        })
        self.assertNotIn("someone", named(terms))
        self.assertNotIn("weather", named(terms))
        self.assertNotIn("workbench7", named(terms))
        self.assertEqual([len(term["term"]) for term in terms],
                         sorted((len(term["term"]) for term in terms), reverse=True), "longest first")

    def test_a_derived_exception_can_narrow_a_term_to_a_word_and_allow_it_somewhere(self) -> None:
        facts = fixture()
        facts["hand_list"]["derived_exceptions"] = [
            {"term": "notes-vault", "match": "word", "allowed_in": ["docs/apps.md"], "reason": "named there"}]
        terms = {term["term"]: term for term in private_terms_check.terms_of(facts)[0]}
        self.assertEqual(terms["notes-vault"]["allowed_in"], ["docs/apps.md"])
        self.assertIn("workbench7", named(list(terms.values())), "without its exception the host is a term")

    def test_a_list_that_cannot_be_used_is_a_problem_of_its_own(self) -> None:
        broken = {
            "a wrong schema": {"schema": 2, "terms": []},
            "an unknown key": {"schema": 1, "terms": [], "extra": True},
            "a term without a reason": {"schema": 1, "terms": [{"terms": ["/srv/vault"]}]},
            "a short term": {"schema": 1, "terms": [{"terms": ["ab"], "reason": "too short"}]},
            "an unknown match": {"schema": 1, "terms": [{"terms": ["/srv/vault"], "reason": "r", "match": "regex"}]},
            "a broken exception": {"schema": 1, "derived_exceptions": [{"match": "off"}]},
        }
        for what, hand_list in broken.items():
            with self.subTest(what):
                facts = {**fixture(), "hand_list": hand_list}
                self.assertNotEqual(private_terms_check.terms_of(facts)[1], [], what)

    def test_facts_that_call_the_list_unusable_or_unknown_fail_even_without_a_problem(self) -> None:
        for state in ("unusable", "maybe"):
            with self.subTest(state):
                facts = {**fixture(), "list": state, "hand_list": None}
                self.assertEqual(len(private_terms_check.terms_of(facts)[1]), 1)

    def test_the_problems_a_host_handed_stay_problems(self) -> None:
        facts = {**fixture(), "problems": ["ssh -G buildhost failed, so the server's host name is unknown: x"]}
        self.assertEqual(private_terms_check.terms_of(facts)[1], facts["problems"])

    def test_only_the_lists_problems_name_the_list_and_by_its_real_path(self) -> None:
        facts = {**fixture(), "hand_list": {"schema": 1, "terms": [{"terms": ["/srv/vault"]}]},
                 "problems": ["ssh -G buildhost failed, so the server's host name is unknown: x"]}
        problems = private_terms_check.term_problems(private_terms_check.terms_of(facts)[1])
        self.assertEqual(len(problems), 2, problems)
        self.assertTrue(problems[0].startswith("ssh -G buildhost failed"), problems)
        self.assertNotIn("private-terms.json", problems[0])
        self.assertTrue(problems[1].startswith(f"the owner's list ({FIXTURE_LIST}), entry 1 of terms gives no reason"),
                        problems)

    def test_a_derived_term_names_the_exact_entry_that_switches_it_off(self) -> None:
        terms = {term["term"]: term for term in private_terms_check.terms_of(fixture())[0]}
        entry = '{"term": "buildhost", "match": "off", "reason": "not a private detail of this computer"}'
        self.assertTrue(terms["buildhost"]["reason"].endswith(
            f"; if 'buildhost' is no private detail of yours, add {entry} to \"derived_exceptions\" in {FIXTURE_LIST}"),
            terms["buildhost"]["reason"])
        self.assertNotIn("derived_exceptions", terms["/srv/vault"]["reason"], "the owner's own terms are theirs")
        facts = fixture()
        facts["hand_list"]["derived_exceptions"].append(json.loads(entry))
        self.assertNotIn("buildhost", named(private_terms_check.terms_of(facts)[0]))

    def test_the_advice_never_offers_an_example_the_check_refuses(self) -> None:
        facts = {**fixture(), "account": "user", "home": "/home/user", "host": "workstation",
                 "hand_list": {"schema": 1, "terms": []}}
        terms, problems = private_terms_check.terms_of(facts)
        self.assertEqual(problems, [])
        offered = private_terms_check.examples(terms)
        self.assertEqual(offered["home"], "/home/someone")
        self.assertEqual(offered["mount"], "/media/someone/data")
        self.assertEqual(offered["host"], "devbox")
        self.assertEqual(offered["server"], "gate-runner", "the fixture's server is buildhost")
        settled = [[term["term"], term["match"], term["reason"], term["allowed_in"]] for term in terms]
        for term in terms:
            advice = term["reason"].split("; if ", 1)[0]
            self.assertEqual(private_terms_check.findings("advice.txt", advice.encode(), settled, ""), [], advice)
        rule = private_terms_check.rule_of(terms)
        self.assertEqual(private_terms_check.findings("rule.txt", rule.encode(), settled, ""), [], rule)
        self.assertIn("/home/someone", rule)


class FindingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.terms = settled(fixture())

    def findings(self, path: str, content: bytes) -> list[str]:
        return [finding for finding, rule in private_terms_check.findings(path, content, self.terms, "rule")]

    def test_a_term_is_found_whatever_its_case_with_its_lines(self) -> None:
        found = self.findings("tests/vm/test_example.py", b"one\nvenue = 'BUILDER@buildhost'\nthree /SRV/vault/x\n")
        self.assertEqual(len(found), 3, found)
        self.assertTrue(any(line.startswith("tests/vm/test_example.py (line 2) names 'builder@buildhost': ")
                            for line in found), found)
        self.assertTrue(any("(line 3) names '/srv/vault'" in line for line in found), found)

    def test_a_word_term_is_not_found_inside_a_longer_name(self) -> None:
        self.assertEqual(self.findings("src/lib.rs", b"let buildhosts = 1; // notes-vaults are elsewhere\n"), [])
        self.assertEqual(self.findings("src/lib.rs", b"/home/someoneelse/x"), [])
        self.assertEqual(len(self.findings("src/lib.rs", b"job tests-app-notes-vault ran on buildhost.\n")), 2)

    def test_a_path_that_names_a_term_is_found(self) -> None:
        reason = {term[0]: term[2] for term in self.terms}["team-apps"]
        self.assertTrue(reason.startswith(private_terms_check._REASONS["repository"]), reason)
        self.assertEqual(self.findings("tests/team-apps/fixture.txt", b"nothing here"),
                         ["tests/team-apps/fixture.txt (its path) names 'team-apps': " + reason])

    def test_a_binary_file_is_found_by_its_byte_offset(self) -> None:
        self.assertEqual(len(found := self.findings("data/capture.bin", b"\0\1Example Board X1\0")), 1, found)
        self.assertIn("(byte 2)", found[0])

    def test_an_allowed_place_may_name_its_term(self) -> None:
        self.assertEqual(self.findings("docs/apps.md", b"the quietword stays"), [])
        self.assertEqual(len(self.findings("README.md", b"the quietword stays")), 1)

    def test_composed_repositories_and_the_spelling_dictionary_alone_are_not_scanned(self) -> None:
        self.assertEqual(private_terms_check.scanned(
            ["src/lib.rs", "app-repositories/team-apps/notes-vault/src/main.rs",
             "apps/notepad/third-party/spelling/words.txt", "third-party/smithay/src/lib.rs",
             "third-party/tjm.json", "apps/paint/third-party/upstream-base.json"]),
            ["src/lib.rs", "third-party/smithay/src/lib.rs", "third-party/tjm.json",
             "apps/paint/third-party/upstream-base.json"])


class GatherTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.home = self.directory / "home"
        self.home.mkdir()
        self.environment = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": os.fspath(self.home),
                            "LANG": "C.UTF-8", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

    def test_handed_facts_are_read_as_the_host_wrote_them(self) -> None:
        facts = private_terms_check.gather({**self.environment, private_terms_check.ENVIRONMENT: os.fspath(FIXTURE)})
        self.assertEqual(facts["source"], "handed")
        self.assertEqual(facts["host"], "workbench7")

    def test_handed_facts_that_are_missing_fail_rather_than_go_off(self) -> None:
        facts = private_terms_check.gather(
            {**self.environment, private_terms_check.ENVIRONMENT: os.fspath(self.directory / "gone.json")})
        terms, problems = private_terms_check.terms_of(facts)
        self.assertEqual(terms, [])
        self.assertEqual(len(problems), 1)
        self.assertIn("do not exist", problems[0])

    def test_without_a_host_the_check_reads_its_own_account_and_configuration(self) -> None:
        config = self.home / ".config/seeddesk"
        config.mkdir(parents=True)
        atomic_file.write_text(config / "private-terms.json", json.dumps(fixture()["hand_list"]))
        atomic_file.write_text(config / "app-repositories.json", json.dumps(
            {"schema": 1, "repositories": [{"name": "team-apps", "url": "https://git.example.invalid/t.git"}]}))
        clone = self.home / ".local/share/seeddesk/app-repositories/team-apps/notes-vault"
        clone.mkdir(parents=True)
        atomic_file.write_text(clone / "seeddesk-app.toml", "")
        facts = private_terms_check.gather(self.environment)
        self.assertEqual(facts["source"], "own")
        self.assertEqual(facts["problems"], [])
        # The configuration is read below $HOME, but the home term is the account's own, as the system records it:
        # a test's or a sandbox's $HOME names no private detail.
        self.assertEqual(facts["home"], pwd.getpwuid(os.getuid()).pw_dir)
        self.assertEqual(facts["emails"], [], "GIT_CONFIG_GLOBAL names no address")
        self.assertEqual(facts["repositories"],
                         [{"name": "team-apps", "url": "https://git.example.invalid/t.git", "apps": ["notes-vault"]}])
        self.assertEqual(facts["hand_list"], fixture()["hand_list"])
        terms = named(private_terms_check.terms_of(facts)[0])
        self.assertNotIn(os.fspath(self.home), terms)
        self.assertIn("/srv/vault", terms)

    def test_a_contributor_without_a_list_has_the_check_off_and_is_told_how_to_turn_it_on(self) -> None:
        facts = private_terms_check.gather(self.environment)
        self.assertEqual(facts["list"], private_terms_check.LIST_ABSENT)
        self.assertEqual(facts["problems"], [])
        self.assertIsNone(facts["host"], "nothing else is read")
        terms, problems = private_terms_check.terms_of(facts)
        self.assertEqual((terms, problems), ([], []))
        list_file = self.home / ".config/seeddesk/private-terms.json"
        self.assertEqual(private_terms_check.summary(terms, problems, facts),
                         f"Private terms: off, since the list {list_file} does not exist (read from this "
                         "account's configuration); to check this tree for this computer's private details and for "
                         'commit ids, create it holding {"schema": 1, "terms": []} (scripts/private_terms_check.py).')

    def test_the_list_is_found_below_xdg_config_home(self) -> None:
        config = self.directory / "elsewhere"
        (config / "seeddesk").mkdir(parents=True)
        atomic_file.write_text(config / "seeddesk/private-terms.json", '{"schema": 1, "terms": []}')
        facts = private_terms_check.gather({**self.environment, "XDG_CONFIG_HOME": os.fspath(config)})
        self.assertEqual(facts["list"], private_terms_check.LIST_READ)
        self.assertEqual(facts["list_path"], os.fspath(config / "seeddesk/private-terms.json"))

    def hand(self, facts: dict) -> dict[str, str]:
        """An environment handing `facts`, as the Mutator and the Merge Manager do."""
        path = self.directory / "facts.json"
        atomic_file.write_text(path, json.dumps({"schema": 1, **facts}))
        return {**self.environment, private_terms_check.ENVIRONMENT: os.fspath(path)}

    def test_without_a_list_common_identities_find_nothing_in_the_repository(self) -> None:
        # Fedora's fallback host with an account named `user`, and the fresh-install guests: ordinary words the
        # published tree holds. Off, the check refuses none of the repository's own files.
        for host, account in (("fedora", "user"), ("seeddesk-fresh", "seedtest")):
            identity = {"account": account, "home": f"/home/{account}", "host": host, "emails": [],
                        "repositories": [], "servers": [], "hand_list": None, "problems": []}
            for what, facts in (("handed", {**identity, "list": "absent"}),
                                ("handed by a host that names no list state", identity)):
                with self.subTest(host=host, facts=what):
                    found, summary = private_terms_check.check(ROOT, self.hand(facts))
                    self.assertEqual(found, [])
                    self.assertTrue(summary.startswith("Private terms: off, since the list "), summary)

    def test_with_a_list_a_common_identity_is_checked_as_ever(self) -> None:
        identity = {"list": "read", "list_path": "/home/user/.config/seeddesk/private-terms.json", "account": "user",
                    "home": "/home/user", "host": "fedora", "emails": [], "repositories": [], "servers": [],
                    "hand_list": {"schema": 1, "terms": []}, "problems": []}
        tree = self.tree({"docs/install.md": "Install on fedora into /home/user/seeddesk.\n"})
        found, summary = private_terms_check.check(tree, self.hand(identity))
        self.assertEqual(sorted(line.split(" names ", 1)[1].split(":", 1)[0] for line in found),
                         ["'/home/user'", "'fedora'"], found)
        self.assertIn('add {"term": "fedora", "match": "off", "reason": "not a private detail of this computer"} '
                      'to "derived_exceptions" in /home/user/.config/seeddesk/private-terms.json', "\n".join(found))
        self.assertIn("a neutral path such as /home/someone", "\n".join(found))
        self.assertEqual(summary, "Private terms: 4 checked, 4 derived and 0 from the list, handed by the "
                                  "Mutator or the Merge Manager. Commit ids: 0 hexadecimal tokens of the source files "
                                  "and documents looked up, 0 resolved to commits, 0 refused in comments or prose.")

    def test_an_unusable_list_handed_fails_the_check(self) -> None:
        facts = {"list": "unusable", "list_path": FIXTURE_LIST, "account": "user", "home": "/home/user",
                 "host": "fedora", "hand_list": None,
                 "problems": [f"the owner's list ({FIXTURE_LIST}) cannot be read: Permission denied"]}
        found, summary = private_terms_check.check(self.tree({"src/lib.rs": "fine\n"}), self.hand(facts))
        self.assertEqual(len(found), 1, found)
        self.assertTrue(found[0].startswith(f"the owner's list ({FIXTURE_LIST}) cannot be read"), found)
        self.assertIn("1 problem(s) with the terms themselves", summary)

    def test_terms_that_cannot_be_read_fail_the_check(self) -> None:
        config = self.home / ".config/seeddesk"
        config.mkdir(parents=True)
        atomic_file.write_text(config / "private-terms.json", "{ not json")
        tree = self.tree({"src/lib.rs": "fine\n"})
        found, summary = private_terms_check.check(tree, self.environment)
        self.assertEqual(len(found), 1, found)
        self.assertTrue(found[0].startswith(f"the owner's list ({config / 'private-terms.json'}) is no JSON"), found)
        self.assertIn("1 problem(s) with the terms themselves", summary)

    def tree(self, files: dict[str, str]) -> Path:
        root = self.directory / "tree"
        for path, text in {**files, ".gitignore": "ignored.txt\n", "ignored.txt": "buildhost\n"}.items():
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(root / path, text)
        commit(root, self.environment)
        return root

    def test_the_working_tree_is_checked_tracked_and_untracked_but_not_what_git_ignores(self) -> None:
        tree = self.tree({"src/lib.rs": "let venue = \"builder@buildhost\";\n", "notes/ok.txt": "nothing\n",
                          "app-repositories/team-apps/x.rs": "team-apps\n"})
        handed = {**self.environment, private_terms_check.ENVIRONMENT: os.fspath(FIXTURE)}
        found, summary = private_terms_check.check(tree, handed)
        self.assertEqual(sorted(line.split(" (", 1)[0] for line in found), ["src/lib.rs", "src/lib.rs"], found)
        rule = private_terms_check.rule_of(private_terms_check.terms_of(fixture())[0])
        self.assertTrue(all(line.endswith(rule) for line in found), found)
        self.assertTrue(summary.startswith("Private terms: 14 checked, 11 derived and 3 from the list, "
                                           "handed by the Mutator or the Merge Manager. Commit ids: "), summary)


class CommitIdTests(unittest.TestCase):

    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name) / "tree"
        self.environment = git_environment(Path(temporary.name))
        self.earlier = commit(self.root, self.environment)
        self.head = commit(self.root, self.environment, "later")
        self.nothing = "0123456789abcdef0123456789abcdef01234567"
        self.tree = self.git("rev-parse", "HEAD^{tree}")
        self.facts = Path(temporary.name) / "facts.json"
        self.hand({"list": "read", "hand_list": {"schema": 1, "terms": []}, "problems": []})

    def hand(self, facts: dict) -> None:
        atomic_file.write_text(self.facts, json.dumps({"schema": 1, **facts}))

    def git(self, *arguments: str, stdin: bytes = b"") -> str:
        return subprocess.run(["git", "-C", os.fspath(self.root), *arguments], input=stdin, check=True,
                              capture_output=True, env=self.environment).stdout.decode().strip()

    def check(self, files: dict[str, str]) -> tuple[list[str], str]:
        for path, text in files.items():
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(self.root / path, text)
        return private_terms_check.check(
            self.root, {**self.environment, private_terms_check.ENVIRONMENT: os.fspath(self.facts)})

    def places(self, files: dict[str, str]) -> list[str]:
        return sorted(line.split(": ", 1)[0] for line in self.check(files)[0])

    def test_an_id_is_refused_in_a_comment_a_docstring_a_document_and_a_code_span(self) -> None:
        short, whole = self.earlier[:8], self.earlier
        self.assertEqual(self.places({
            "src/lib.rs": f"fn a() {{}}\n// older than {short}\n/* and\n * `{whole}` */\n",
            "tool.py": f'"""Until {whole} went."""\n\n\ndef f():\n    """Also `{short}`."""\n    # {short}\n',
            "run.sh": f"echo hi # since {short}\n",
            "Cargo.toml": f"# since {whole.upper()}\nname = \"x\"\n",
            "docs/guide.md": f"The old form, {short}.\n\nThe span `{whole}`, the link (x/{short}) and _{short}_.\n",
        }), ["Cargo.toml:1", "docs/guide.md:1", "docs/guide.md:3", "docs/guide.md:3", "run.sh:1", "src/lib.rs:2",
             "src/lib.rs:4", "tool.py:1", "tool.py:5", "tool.py:6"])

    def test_an_id_in_a_fenced_or_literal_block_is_refused(self) -> None:
        self.assertEqual(self.places({
            "docs/guide.md": f"Run:\n\n```sh\ngit show {self.earlier[:9]}\n```\n",
            "src/lib.rs": f"/// ```text\n/// {self.earlier[:9]}\n/// ```\nfn a() {{}}\n",
            "tool.py": f'"""Run::\n\n    git show {self.earlier[:9]}\n"""\n',
        }), ["docs/guide.md:4", "src/lib.rs:2", "tool.py:3"])

    def test_the_refusal_names_the_file_the_line_the_token_and_what_to_do_instead(self) -> None:
        token = self.earlier[:7]
        found, summary = self.check({"docs/guide.md": f"one\n\nsince {token}\n"})
        self.assertEqual(found, [
            f"docs/guide.md:3: `{token}` is a commit id of this repository; say what the code does and why, without "
            f"the id — {private_terms_check.COMMIT_ID_RULE}"])
        self.assertIn("an id makes the reader look up what the text should say", private_terms_check.COMMIT_ID_RULE)
        self.assertTrue(summary.endswith(
            " Commit ids: 1 hexadecimal token of the source files and documents looked up, 1 resolved to commits, 1 "
            "refused in comments or prose."), summary)

    def test_string_literals_data_files_and_longer_words_are_kept(self) -> None:
        found, summary = self.check({
            "src/lib.rs": f'const A: &str = "{self.earlier}"; // the fixture\n',
            "tool.py": f'A = "{self.earlier}"\nB = """\n{self.earlier[:9]}\n"""\n',
            "data/record.json": json.dumps({"commit": self.earlier}),
            "run.sh": f"build='{self.earlier}'\n",
            "notes.txt": f"since {self.earlier}\n",
            "src/b.rs": f"// see g{self.earlier[:7]} and {self.earlier}0\n",
        })
        self.assertEqual(found, [])
        self.assertIn(" 2 resolved to commits, 0 refused", summary, "the whole id and its nine digits")

    def test_a_token_that_names_nothing_or_no_commit_is_kept(self) -> None:
        found, _summary = self.check({
            "docs/guide.md": f"the value {self.nothing[:12]}, {self.nothing}, and 1048576\n",
            "src/lib.rs": f"// the tree {self.tree} and {self.tree[:9]}\n"})
        self.assertEqual(found, [])

    def test_six_digits_are_too_few(self) -> None:
        self.assertEqual(self.check({"docs/guide.md": f"see {self.earlier[:6]}\n"})[0], [])

    def test_an_annotated_tags_own_id_is_no_commit_id(self) -> None:
        tag = self.git("mktag", stdin=(f"object {self.earlier}\ntype commit\ntag v1\n"
                                       "tagger Someone <someone@example.invalid> 1600000000 +0000\n\nv1\n").encode())
        self.assertEqual(self.check({"docs/guide.md": f"the tag object {tag}\n"})[0], [])

    def test_an_abbreviation_two_commits_share_counts(self) -> None:
        # Git answers only "missing" for it, so it is decided by the objects it abbreviates.
        bodies: dict[str, list[bytes]] = {}
        for number in range(60_000):
            body = (f"tree {self.tree}\nauthor Someone <someone@example.invalid> 1600000000 +0000\n"
                    f"committer Someone <someone@example.invalid> 1600000000 +0000\n\n{number}\n").encode()
            bodies.setdefault(hashlib.sha1(b"commit %d\0" % len(body) + body).hexdigest()[:7], []).append(body)
        token, pair = next((token, sharing) for token, sharing in bodies.items() if len(sharing) > 1)
        for body in pair:
            self.git("hash-object", "-t", "commit", "-w", "--stdin", stdin=body)
        self.assertEqual(self.places({"docs/guide.md": f"since {token}\n"}), ["docs/guide.md:1"])

    def test_composed_repositories_and_vendored_material_are_not_read(self) -> None:
        text = f"since {self.earlier[:8]}\n"
        self.assertEqual(self.places({"app-repositories/team/app/README.md": text, "third-party/x/README.md": text,
                                      "third-party/x/a.rs": f"// {text}"}), [])

    def test_objects_that_cannot_be_read_fail_the_check_rather_than_pass(self) -> None:
        objects = self.root / ".git/objects"
        objects.rename(self.root / ".git/hidden")
        objects.mkdir()
        # Git takes an empty object directory for a repository and calls every id missing: HEAD tells.
        found, summary = self.check({"docs/guide.md": f"since {self.earlier[:8]}\n"})
        self.assertEqual(len(found), 1, found)
        self.assertTrue(found[0].startswith("the repository's objects cannot be read, so no comment or document was "
                                            "checked for commit ids: "), found)
        self.assertIn("HEAD names no commit that can be read", found[0])
        self.assertTrue(summary.endswith(" Commit ids: not checked, since the repository's objects cannot be read."),
                        summary)

    def test_a_head_whose_commit_is_gone_fails_the_check(self) -> None:
        (self.root / ".git/objects" / self.head[:2] / self.head[2:]).unlink()
        found, _summary = self.check({"docs/guide.md": "nothing here\n"})
        self.assertEqual(len(found), 1, found)
        self.assertIn("HEAD names no commit that can be read", found[0])

    def test_a_git_that_fails_fails_the_check(self) -> None:
        for what, failure in (("exits", FileNotFoundError(2, "No such file or directory")),
                              ("never answers", subprocess.TimeoutExpired(["git"], 120))):
            with self.subTest(what), mock.patch.object(private_terms_check.subprocess, "run", side_effect=failure):
                found, summary = private_terms_check.commit_id_findings(self.root, [], self.environment)
                self.assertEqual(len(found), 1, found)
                self.assertIn("git cat-file did not answer", found[0])
                self.assertIn("not checked", summary)

    def test_without_the_owners_list_the_rule_is_off(self) -> None:
        self.hand({"list": "absent", "hand_list": None, "problems": []})
        found, summary = self.check({"docs/guide.md": f"since {self.earlier[:8]}\n"})
        self.assertEqual(found, [])
        self.assertNotIn("Commit ids:", summary)

    def test_an_unusable_list_leaves_the_rule_on(self) -> None:
        self.hand({"list": "unusable", "hand_list": None, "problems": ["the list is broken"]})
        found, _summary = self.check({"docs/guide.md": f"since {self.earlier[:8]}\n"})
        self.assertEqual([line.split(": ", 1)[0] for line in found[:1]], ["docs/guide.md:1"])

    def test_a_file_that_holds_an_id_but_cannot_be_parsed_fails_the_check(self) -> None:
        found, _summary = self.check({"tool.py": f"def (:  # {self.earlier[:8]}\n"})
        self.assertEqual(len(found), 1, found)
        self.assertTrue(found[0].startswith("tool.py: cannot be read, so its comments were not checked"), found)


if __name__ == "__main__":
    unittest.main()
