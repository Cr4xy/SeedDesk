"""Gate jobs mutate the job's checkout concurrently, poisoning kept-pass keys computed from it.
Guards scripts/kept_pass_checker_check.py (run by make tree-check), which requires
tests/vm/kept_pass_fixture.py and rejects checkout-derived checkers or trees.
"""

from __future__ import annotations

import textwrap
import unittest
from unittest import mock

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import kept_pass_checker_check  # noqa: E402
from kept_pass_checker_check import CHECKOUT_RULE, FIXTURE_RULE, findings  # noqa: E402

PATH = "tests/vm/test_example.py"
HEAD = '''
    import os
    from pathlib import Path
    import subprocess
    import sys
    ROOT = Path(__file__).resolve().parents[2]
    sys.path.insert(0, os.fspath(ROOT / "scripts"))
    import tree_check_memo
'''
FIXTURE = "from kept_pass_fixture import setUpModule, tearDownModule  # noqa: F401\n"


def _found(source: str, path: str = PATH) -> list[tuple[str, str]]:
    standing = getattr(kept_pass_checker_check, "STANDING_RULE", None)
    return [(finding.split(": ", 1)[1], "fixture" if rule == FIXTURE_RULE else "checkout" if rule == CHECKOUT_RULE
             else "standing" if rule == standing else rule)
            for finding, rule in findings(path, textwrap.dedent(source).encode())]


def _checked(body: str) -> str:
    return textwrap.dedent(HEAD) + FIXTURE + textwrap.dedent(body)


class TheCheckerFindsKeptPassTestsOnTheJobsCheckout(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = kept_pass_checker_check
    scanned_cases = [(
        ["tests/vm/test_tree_check_memo.py", "tests/vm/kept_pass_fixture.py",
         "tests/vm/notes.md", "scripts/tree_check_memo.py", "tests/vm/gate_script_fixture.py"],
        ["tests/vm/test_tree_check_memo.py", "tests/vm/gate_script_fixture.py"],
    )]

    def test_a_module_that_reaches_a_kept_pass_without_the_fixture_is_refused(self):
        # As tests/vm/test_flake_gate.py's tree check test did: it kept and took a pass in-process, keyed on the
        # job's checkout as the checker its import of tree_check_memo named.
        for case, source in {
            "the module": textwrap.dedent(HEAD),
            "a kept pass by name": "import os\ndef test(store):\n    KeptPasses(store, by='a gate')\n",
            "a store named to a check": "def test(self):\n    self.check('--kept', 'store')\n",
            "a take named to a check": "def test(self):\n    self.check('--take-only')\n",
            "the words a take says": "def said(line):\n    return line.startswith('Tree check: kept pass')\n",
            "an import of the class": "from tree_check_memo import KeptPasses\n",
            "a store named with its value": "def test(self, store):\n    self.check(f'--kept={store}')\n",
            "a check an assertion runs": "import subprocess, sys\ndef test(self, store):\n"
                                         "    self.assertRaises(SystemExit, subprocess.check_call, "
                                         "[sys.executable, 'check.py', 'check', '--kept', store])\n",
            "the kept-pass tests' test case": "from test_tree_check_memo import MemoTestCase\n"
                                              "class Tests(MemoTestCase):\n    pass\n",
            "the kept-pass tests' module": "import test_tree_check_memo as memo\n"
                                           "class Tests(memo.MemoTestCase):\n    pass\n",
            "the Flake Gate tests' test case": "import test_flake_gate\n"
                                               "class Tests(test_flake_gate.FlakeGateTestCase):\n    pass\n",
            "a store named inside a shell line": "import subprocess\ndef test(self, store):\n"
                                                 "    subprocess.run(f'check.py check --kept {store}', shell=True)\n",
            "a take inside a shell's line": "def test(self):\n"
                                            "    self.run(['sh', '-c', 'check.py check --take-only'])\n",
        }.items():
            with self.subTest(case=case):
                self.assertEqual([rule for _line, rule in _found(source)], ["fixture"])

    def test_a_store_option_in_documentation_or_an_expected_line_is_no_trigger(self):
        # A command line is one line of text with the option as one of its words; a docstring runs nothing, and an
        # assertion's expected value is what a test looks for.
        self.assertEqual(_found('''
            \"\"\"Runs the check as a gate does: check --kept STORE.\"\"\"
            def test_said(self):
                \"\"\"Each run says check --kept STORE first.\"\"\"
                self.assertIn("check --take-only", line)
        '''), [])

    def test_a_command_text_of_several_lines_handed_to_a_start_reaches_a_kept_pass(self):
        # A script handed to a shell is a command text though it has several lines: as what a program is started
        # with, as its input, or through a name the module binds to it.
        for case, source in {
            "a script a shell is started with": "import subprocess\ndef test(self):\n"
                                                "    subprocess.run('cd tree\\ncheck.py check --kept store\\n', "
                                                "shell=True)\n",
            "a script handed to sh -c": "def test(self):\n"
                                        "    self.run(['sh', '-c', 'cd tree\\ncheck.py check --take-only\\n'])\n",
            "a script as a shell's input": "import subprocess\ndef test(self):\n    subprocess.run(['sh'], "
                                           "input='cd tree\\ncheck.py check --kept store\\n', text=True)\n",
            "a script by a name of the module": "import subprocess\n"
                                                "SCRIPT = 'cd tree\\ncheck.py check --kept=store\\n'\n"
                                                "def test(self):\n"
                                                "    subprocess.check_call(['bash', '-c', SCRIPT])\n",
            "a script built with its store": "import subprocess\ndef test(self, store):\n"
                                             "    script = f'cd tree\\ncheck.py check --kept {store}\\n'\n"
                                             "    subprocess.Popen(script, shell=True)\n",
        }.items():
            with self.subTest(case=case):
                self.assertEqual([rule for _line, rule in _found(source)], ["fixture"])
        # A source text a test reads, compiles or hands to anything that starts no program is none.
        self.assertEqual(_found(
            "SOURCE = 'def test(self):\\n    pass\\ncheck.py check --kept store\\n'\n"
            "def test_read(self):\n"
            "    self.assertEqual(findings(PATH, SOURCE), [])\n"
            "    compile(SOURCE, 'example', 'exec')\n"
            "    self.write('notes', 'first\\ncheck.py check --take-only\\n')\n"), [])

    def test_only_a_standing_test_lets_the_programs_it_starts_check_the_jobs_checkout(self):
        # kept_pass_fixture.standing() switches the refusal of a started check off for whatever starts inside it: only
        # a test STANDING names may call it, however the module names the fixture.
        calling = _checked('''
            import kept_pass_fixture
            class StandingTests:
                def test_the_check_of_this_repository_keeps_its_pass_and_reads_only_known_variables(self):
                    with kept_pass_fixture.standing():
                        pass
        ''')
        self.assertEqual(_found(calling, "tests/vm/test_tree_check_memo.py"), [])
        self.assertEqual(_found(calling), [("with kept_pass_fixture.standing():", "standing")])
        for case, source in {
            "imported by name": "from kept_pass_fixture import standing\n"
                                "def test(self):\n    with standing('a reason'):\n        pass\n",
            "imported under another name": "from kept_pass_fixture import standing as on_purpose\n"
                                           "def test(self):\n    with on_purpose():\n        pass\n",
            "the fixture under another name": "import kept_pass_fixture as fixture\n"
                                              "def test(self):\n    context = fixture.standing()\n",
        }.items():
            with self.subTest(case=case):
                self.assertEqual([rule for _line, rule in _found(source)], ["standing"])
        # A function of the module's own with that name is another thing.
        self.assertEqual(_found("def standing():\n    return 1\n"
                                "def test(self):\n    standing()\n    self.standing()\n"), [])

    def test_what_an_assertion_runs_is_no_expected_value(self):
        # The callable form of assertRaises and assertWarns runs the callable with the arguments after it: they are
        # what the test does, not what it expects. The exception and the pattern stay expected values.
        self.assertEqual([rule for _line, rule in _found(_checked('''
            def test_refused(self, store):
                self.assertRaises(SystemExit, subprocess.check_call,
                                  [sys.executable, os.fspath(ROOT / "scripts/test_jobs.py"), "check", "--kept", store])
                self.assertWarnsRegex(UserWarning, "kept", subprocess.run, [sys.executable, "check.py"], cwd=ROOT)
        '''))], ["checkout", "checkout"])
        self.assertEqual(_found('''
            def test_said(self):
                with self.assertRaisesRegex(SystemExit, "--kept"):
                    pass
                self.assertRaisesRegex(SystemExit, "--take-only", exit, 2)
        '''), [])

    def test_a_module_that_takes_the_fixture_its_own_way_is_no_finding(self):
        for case, fixture in {
            "imported": FIXTURE,
            "its own functions call it": "import kept_pass_fixture\n"
                                         "def setUpModule():\n    kept_pass_fixture.setUpModule()\n"
                                         "def tearDownModule():\n    kept_pass_fixture.tearDownModule()\n",
            "imported under other names": "from kept_pass_fixture import setUpModule as up, tearDownModule as down\n"
                                          "setUpModule = up\ntearDownModule = down\n",
        }.items():
            with self.subTest(case=case):
                self.assertEqual(_found(textwrap.dedent(HEAD) + fixture), [])
        for case, fixture in {
            "one of the two": "from kept_pass_fixture import setUpModule  # noqa: F401\n",
            "a fixture of its own": "def setUpModule():\n    pass\ndef tearDownModule():\n    pass\n",
            "the shared one replaced later": FIXTURE + "def tearDownModule():\n    pass\n",
        }.items():
            with self.subTest(case=case):
                self.assertEqual([rule for _line, rule in _found(textwrap.dedent(HEAD) + fixture)], ["fixture"])

    def test_a_checker_program_built_from_the_jobs_checkout_is_refused(self):
        # The three of tests/vm/test_tree_check_memo.py before its private checker: the program, the import path of
        # one run in-process by another program, and the scripts handed to a program that runs them.
        found = _found(_checked('''
            SCRIPTS = ROOT / "scripts"
            class Tests:
                def command(self, *arguments, program=None):
                    return subprocess.run([*(program or [sys.executable, "-I", "-B", os.fspath(ROOT / "scripts/test_jobs.py")]), *arguments])
                def test_imported(self):
                    imported = [sys.executable, "-c", "import test_jobs", os.fspath(ROOT / "scripts")]
                def test_refusing(self):
                    refusing = [sys.executable, "-c", REFUSING, str(SCRIPTS)]
                def test_spellings(self):
                    joined = ROOT.joinpath("scripts", "test_jobs.py")
                    path_joined = os.path.join(ROOT, "scripts", "flake_gate.py")
                    nested = ROOT / "scripts" / "test_jobs.py"
                    written = f"{ROOT}/scripts/test_jobs.py"
                    through = SCRIPTS / "test_jobs.py"
                    child = f"import sys; sys.path.insert(0, {str(SCRIPTS)!r})"
            '''))
        self.assertEqual(found, [
            ('return subprocess.run([*(program or [sys.executable, "-I", "-B", os.fspath(ROOT / '
             '"scripts/test_jobs.py")]), *arguments])', "checkout"),
            ('imported = [sys.executable, "-c", "import test_jobs", os.fspath(ROOT / "scripts")]', "checkout"),
            ("refusing = [sys.executable, \"-c\", REFUSING, str(SCRIPTS)]", "checkout"),
            ('joined = ROOT.joinpath("scripts", "test_jobs.py")', "checkout"),
            ('path_joined = os.path.join(ROOT, "scripts", "flake_gate.py")', "checkout"),
            ('nested = ROOT / "scripts" / "test_jobs.py"', "checkout"),
            ('written = f"{ROOT}/scripts/test_jobs.py"', "checkout"),
            ('through = SCRIPTS / "test_jobs.py"', "checkout"),
            ('child = f"import sys; sys.path.insert(0, {str(SCRIPTS)!r})"', "checkout"),
        ])

    def test_the_jobs_checkout_handed_as_the_tree_to_check_is_refused(self):
        found = _found(_checked('''
            def test_check(self):
                subprocess.run([sys.executable, "check.py", "--root", os.fspath(ROOT), "check", "--kept", "store"])
                subprocess.run(["make", "tree-check"], cwd=ROOT)
                test_jobs.check(ROOT, kept=kept)
                tree_check_memo.key(Path(ROOT), tree)
        '''))
        self.assertEqual([rule for _line, rule in found], ["checkout"] * 4)

    def test_reading_the_jobs_checkout_and_building_other_paths_is_no_finding(self):
        # This process's import path, the text or metadata of a program, and paths below the checkout that are no
        # scripts: nothing there checks the checkout or runs from it.
        self.assertEqual(_found(_checked('''
            SCRIPTS = ROOT / "scripts"
            if os.fspath(SCRIPTS) not in sys.path:
                sys.path.insert(0, os.fspath(SCRIPTS))
            if os.fspath(ROOT / "tests" / "vm") not in sys.path:
                sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
            REQUIREMENTS = ROOT / "config/host-requirements.json"
            def test_wiring(self):
                script = (SCRIPTS / "test-all.sh").read_text(encoding="utf-8")
                text = (ROOT / "scripts" / name).read_text()
                self.assertFalse((SCRIPTS / "retired.py").exists())
                with open(ROOT / "scripts/account.mk") as stream:
                    stream.read()
                data = (ROOT / "tests/vm/data.json").read_bytes()
                vm = os.path.join(ROOT, "tests", "vm")
                checker = private_checker() / "scripts/test_jobs.py"
                self.assertEqual(recorded, ["test_jobs.py", "--root", root, "check", "--kept", store])
        ''')), [])

    def test_a_standing_test_may_check_the_jobs_checkout(self):
        source = _checked('''
            class StandingTests:
                def test_the_check_of_this_repository_keeps_its_pass_and_reads_only_known_variables(self):
                    subprocess.run([sys.executable, os.fspath(ROOT / "scripts/test_jobs.py"), "--root", os.fspath(ROOT),
                                    "check", "--kept", "store"], cwd=ROOT)
        ''')
        self.assertEqual(_found(source, "tests/vm/test_tree_check_memo.py"), [])
        self.assertEqual([rule for _line, rule in _found(source)], ["checkout", "checkout"])
        with mock.patch.dict(kept_pass_checker_check.STANDING, {PATH: {"elsewhere": "another test"}}):
            self.assertEqual([rule for _line, rule in _found(source)], ["checkout", "checkout"])

    def test_a_module_that_only_asserts_what_a_check_was_handed_reaches_no_kept_pass(self):
        self.assertEqual(_found('''
            import os
            from pathlib import Path
            ROOT = Path(__file__).resolve().parents[2]
            SCRIPTS = ROOT / "scripts"
            def test_handed(self):
                self.assertEqual(named, [*check, "--kept", str(store), "--kept-by", "a gate"])
                assert recorded == ["check", "--take-only"]
                started.assert_called_once_with([str(SCRIPTS / "quick_check.py"), "--root", root])
                subprocess.run([str(SCRIPTS / "quick_check.py")])
        '''), [])


if __name__ == "__main__":
    unittest.main()
