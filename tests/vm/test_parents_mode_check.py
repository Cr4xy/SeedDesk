"""
Tests and enforces scripts/parents_mode_check.py via make tree-check.
Path.mkdir(parents=True, mode=...) applies mode only to the leaf directory while parents use umask
(making Rust test private homes group-writable under 002).
"""

from __future__ import annotations

import textwrap
import unittest
from unittest import mock

from tree_check_test_support import ROOT, TreeCheckContractMixin
import parents_mode_check as check  # noqa: E402

PATH = "scripts/fixture.py"
TEST_PATH = "tests/vm/fixture.py"
TEST_SHELL = "tests/vm/fixture.sh"
REFUSED = "gives its parents a mode they do not take"


def _lines(source: str, path: str = PATH) -> list[str]:
    return [finding for finding, _rule in check.findings(path, textwrap.dedent(source).encode())]


def _test_lines(source: str, path: str = TEST_PATH) -> list[int]:
    found = check.findings(path, textwrap.dedent(source).encode())
    return [int(finding.split(":")[1]) for finding, _rule in found]


class AModeTheParentsDoNotTakeIsRefused(unittest.TestCase):
    def test_every_spelling_of_a_mode_with_its_parents_is_refused(self):
        self.assertEqual(_lines('''
            import os
            from os import makedirs
            home.mkdir(parents=True, mode=0o700)
            home.mkdir(mode=0o700, parents=True, exist_ok=True)
            Path(home).mkdir(0o700, True)
            os.makedirs(home, mode=0o700)
            os.makedirs(home, 0o700, exist_ok=True)
            makedirs(home, mode=0o700)
            home.mkdir(
                parents=True,
                mode=PRIVATE,
            )
        '''), [f"{PATH}:{line}: gives its parents a mode they do not take" for line in (4, 5, 6, 7, 8, 9, 10)])

    def test_a_call_whose_mode_reaches_every_directory_it_makes_passes(self):
        self.assertEqual(_lines('''
            import os
            home.mkdir(mode=0o700)
            home.mkdir(mode=0o700, parents=False)
            home.mkdir(parents=True, exist_ok=True)
            os.makedirs(home, exist_ok=True)
            os.mkdir(home, 0o700)
            for part in parts:
                home = home / part
                home.mkdir()
                home.chmod(0o700)
        '''), [])

    def test_the_mark_with_a_reason_exempts_one_call_and_an_empty_one_does_not(self):
        self.assertEqual(_lines(f'''
            home.mkdir(parents=True, mode=0o700)  # {check.MARKER} its parent is the job's private scratch
            # {check.MARKER} the account home exists and is private before this runs
            # and nothing else makes its parents
            state.mkdir(parents=True, mode=0o700)
            cache.mkdir(parents=True, mode=0o700)  # {check.MARKER}
        '''), [f"{PATH}:6: gives its parents a mode they do not take"])

    def test_a_listed_file_may_keep_its_count_and_must_lower_it(self):
        path, allowed = next(iter(check.LISTED.items()))
        call = b"home.mkdir(parents=True, mode=0o700)\n"
        self.assertEqual(check.findings(path, call * allowed), [])
        self.assertEqual(len(check.findings(path, call * (allowed + 1))), allowed + 1)
        self.assertEqual(check.findings(path, b"home.mkdir(parents=True)\n"),
                         [(f"{path}: has 0 such calls, {allowed} listed",
                           "the list only shrinks: remove its entry in LISTED (scripts/parents_mode_check.py)")])

    def test_python_files_are_read_but_not_this_rules_own(self):
        self.assertEqual(check.scanned(["a.py", "b.rs", "c.sh", *check.OWN_FILES]), ["a.py", check.TESTS])

    def test_a_file_that_cannot_be_parsed_is_named(self):
        self.assertEqual(check.findings(PATH, b"home.mkdir(parents=True, mode=\n")[0][1],
                         "its directory modes cannot be checked")


class InTestCodeAModeThePythonParentsDoNotTakeIsRefused(unittest.TestCase):
    def test_every_spelling_of_a_mode_with_its_parents_is_refused(self):
        self.assertEqual(_test_lines('''
            import os
            import os as system
            from os import makedirs as make_all
            home.mkdir(parents=True, mode=0o700)
            home.mkdir(mode=0o700, parents=True, exist_ok=True)
            Path(home).mkdir(0o700, True)
            home.mkdir(0o700, parents=flag)
            Path.mkdir(home, 0o700, True)
            Path.mkdir(home, parents=True, mode=0o700)
            os.makedirs(home, mode=0o700)
            os.makedirs(home, 0o700, exist_ok=True)
            system.makedirs(home, mode=0o700)
            make_all(home, 0o700)
            home.mkdir(
                parents=True,
                mode=PRIVATE,
            )
        '''), [5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15])

    def test_a_call_that_is_not_this_pattern_passes(self):
        self.assertEqual(_test_lines('''
            import os
            import os as _os
            from os import mkdir
            home.mkdir(mode=0o700)
            home.mkdir(mode=0o700, parents=False)
            home.mkdir(parents=True, exist_ok=True)
            Path.mkdir(home, parents=True)
            os.makedirs(home, exist_ok=True)
            os.makedirs(home, *arguments)
            os.mkdir(home, 0o700)
            _os.mkdir(home, 0o700)
            mkdir(home, 0o700)
            mkdir(part, *arguments, **options)
            sftp.mkdir(path, 0o700)
            archive.mkdir(name, 0o755)
            storage.makedirs(path, 0o700)
            makedirs(path, 0o700)
            home.mkdir(*arguments, parents=True)
            for part in parts:
                home = home / part
                home.mkdir()
                home.chmod(0o700)
        '''), [])

    def test_there_is_no_exemption(self):
        self.assertEqual(_test_lines('''
            home.mkdir(parents=True, mode=0o700)  # parents mode: its parent is the job's private scratch
            # parents mode: the account home exists and is private before this runs
            state.mkdir(parents=True, mode=0o700)
        '''), [2, 4])

    def test_os_bound_by_import_os_path_and_command_lists_are_read(self):
        self.assertEqual(_test_lines('''
            import os.path
            import subprocess
            os.makedirs(home, mode=0o700)
            subprocess.run(["mkdir", "-p", "-m", "700", home], check=True)
            subprocess.run(("/usr/bin/install", "-d", "-m", "0700", home), check=True)
            subprocess.run(["mkdir", "-m", "700", home], check=True)
        '''), [4, 5, 6])

    def test_a_file_that_cannot_be_parsed_is_named(self):
        self.assertEqual(check.findings(PATH, b"home.mkdir(parents=True, mode=\n")[0][1],
                         "its directory modes cannot be checked")


class AShellMkdirGivenItsParentsAndAModeIsRefused(unittest.TestCase):
    def test_every_spelling_of_both_options_is_refused(self):
        self.assertEqual(_test_lines('''
            mkdir -p -m 700 "$home/.local/share"
            /usr/bin/mkdir -m 700 -p -- "$home/.local/share"
            mkdir -pm 700 "$home/a/b"
            mkdir -m700 -p "$home/a/b"
            mkdir --parents --mode=0700 "$home/a/b"
            mkdir --mode 0700 --parents "$home/a/b"
            mkdir "$home/a/b" -p -m 700
            test -d "$home" || mkdir -vpm 700 "$home/a/b"
            /usr/bin/mkdir -m 700 -p -- "$home/.claude" \\
                "$home/.local/share" "$home/.local/state"
        ''', TEST_SHELL), [2, 3, 4, 5, 6, 7, 8, 9, 10])

    def test_a_command_whose_mode_reaches_every_directory_passes(self):
        self.assertEqual(_test_lines('''
            mkdir -p "$home/.local/share"
            mkdir -m 700 -- "$home" "$home/.local" "$home/.local/share"
            mkdir -p -- "$home/-m"
            mkdir -p "$home/a"; chmod -R go-w "$home"
            echo "make it with mkdir -p -m 700"
            # mkdir -p -m 700 "$home/a/b"
        ''', TEST_SHELL), [])

    def test_makefiles_and_install_d_are_read_too(self):
        self.assertEqual(_test_lines('''
            all:
            \t@mkdir -p -m 700 $(OUT)/a/b
            \tinstall -d -m 0700 $(OUT)/c/d
            \tinstall -m 0644 -D notes $(OUT)/e/notes
        ''', "tests/vm/fixture/Makefile"), [3, 4])


class ProgramsCarriedInStringsAreRead(unittest.TestCase):
    def test_python_sent_as_text_is_read_however_deeply_carried(self):
        self.assertEqual(_test_lines('''
            BOOTSTRAP = """
            from pathlib import Path
            Path(home).mkdir(parents=True, mode=0o700)
            """
            INSTALLER = f"""
            work = {work!r}
            Path(work).mkdir(mode=0o700, parents=True, exist_ok=True)
            """
            NESTED = "import subprocess; subprocess.run(['sh', '-c', 'mkdir -p -m 700 /x/y'])"
            FINE = """
            from pathlib import Path
            Path(home).mkdir(mode=0o700)
            """
        '''), [4, 8, 10])

    def test_shell_sent_as_text_is_read(self):
        self.assertEqual(_test_lines('''
            guest.ssh(f"rm -rf {state}; install -d -m 0700 {state}; printf %s {quoted!r} | tee {target}")
            guest.ssh("mkdir -p -m 700 /home/fixture/.config/x")
            guest.ssh("mkdir -m 700 /home/fixture/.config && mkdir -m 700 /home/fixture/.config/x")
            remote = "install -d -m 0755 /x/y; echo 'a quote another line closes"
        '''), [2, 3, 5])


class EveryCallInTestCodeIsRefused(unittest.TestCase):
    def test_no_call_may_stand_in_test_code_and_no_mark_or_count_lets_one_stand(self):
        source = f"def make(home):\n    home.mkdir(parents=True, mode=0o700)  # {check.MARKER} a reason\n"
        for path in (TEST_PATH, "tests/vm/vm_acceptance/fixture.py", "tools/fresh-install/fixture.py"):
            with self.subTest(path=path):
                self.assertEqual(check.findings(path, source.encode()), [(f"{path}:2: {REFUSED}", check.TEST_RULE)])
        with mock.patch.dict(check.LISTED, {TEST_PATH: 1}):
            self.assertEqual(check.findings(TEST_PATH, source.encode())[0],
                             (f"{TEST_PATH}: test code has no listed count",
                              "remove its entry from LISTED: in test code every call is refused "
                              "(scripts/parents_mode_check.py)"))
        # Product code keeps the mark and its listed count, as when the rule began; so does a test fixture
        # outside tests/ and tools/, which changes only with an install.
        self.assertEqual(check.findings(PATH, source.encode()), [])
        self.assertEqual(check.findings("src/compositor/headless/fixture.py", source.encode()), [])

    def test_test_code_is_tests_their_tools_and_their_machinery(self):
        tests = ["tests/vm/a.py", "tests/vm/b.sh", "tests/vm/fixture/Makefile", "tools/fresh-install/c.py",
                 "scripts/rust_test_runtime.py", "scripts/private_directories.py",
                 "scripts/checkpoint_unittest.py"]
        # Product: the gate's programs (even when named test_*), services, installers, the build wrapper and
        # other tools. Every file under src/, crates/, root/ and apps/, test fixtures and test files included,
        # changes only with an install and keeps its listed count until then.
        product = ["scripts/test_job_runner.py", "scripts/test_jobs.py", "scripts/gate_runner_remote.py",
                   "scripts/scheduler_hosts.py", "scripts/cargo.sh", "root/tests/test_root_setup.py",
                   "root/package/ddc/access.py", "tools/other/g.py", "src/locations.py", "apps/x/test_e.py",
                   "crates/y/f_tests.py", "src/compositor/headless/printing_services.py",
                   "src/compositor/headless/test_h.py"]
        self.assertEqual([path for path in tests if not check._test_code(path)], [])
        self.assertEqual([path for path in product if check._test_code(path)], [])
        self.assertEqual(check.scanned(["tests/vm/b.sh", "scripts/cargo.sh", "tests/vm/a.py", "scripts/x.py"]),
                         ["tests/vm/b.sh", "tests/vm/a.py", "scripts/x.py"])


class EveryCopyOfTheHelperHoldsItsText(unittest.TestCase):
    HELPER = "def private_directory(path, mode=0o700):\n    return make(path, mode)\n"

    def test_a_copy_that_drifted_or_is_missing_is_refused(self):
        with mock.patch.object(check, "COPIES", ("tools/guest.py", "root/scripts/atomic_file.py")):
            tree = {check.HELPER: self.HELPER.encode(), check.TESTS: b"",
                    "tools/guest.py": b"import os\n\n" + self.HELPER.replace("0o700", "0o755").encode()}
            self.assertEqual([finding for _path, finding, _rule in check.copy_findings(tree)],
                             ["tools/guest.py: its private_directory differs from the helper's",
                              "root/scripts/atomic_file.py: the listed copy is not in the repository"])
            tree["tools/guest.py"] = b"import os\n\n" + self.HELPER.encode()
            tree["root/scripts/atomic_file.py"] = b"def other():\n    pass\n"
            self.assertEqual([finding for _path, finding, _rule in check.copy_findings(tree)],
                             ["root/scripts/atomic_file.py: defines no private_directory"])
            tree["root/scripts/atomic_file.py"] = self.HELPER.encode()
            self.assertEqual(check.copy_findings(tree), [])
            self.assertEqual(check.copy_findings({"tools/guest.py": b""}), [], "a fixture tree is not judged")

    def test_the_repositorys_copies_hold_the_helpers_text(self):
        contents = check.working_tree_contents(ROOT)
        self.assertEqual(check.copy_findings(contents), [])



class TextThatBuildsAGuestImageIsNotRead(unittest.TestCase):
    RECIPE = "tests/vm/vm_acceptance/fixture_guest.py"

    def test_a_new_host_side_site_is_refused_while_the_image_text_reads_clean(self):
        self.assertEqual(_test_lines('''
            import subprocess
            class FixtureRecipe:
                def cache_identity(self, public_key):
                    return self.cloud_config(public_key, "CACHE_KEY")
                def cloud_config(self, public_key, cache_key) -> str:
                    Path(home).mkdir(parents=True, mode=0o700)
                    return render(public_key) + "install -d -m 0755 /opt/fixture"
                def boot(self, guest):
                    guest.ssh("install -d -m 0700 /run/fixture/state")
            def render(public_key) -> str:
                return f"runcmd: [mkdir -p -m 0700 /opt/{public_key}]"
            def prepare():
                subprocess.run("mkdir -p -m 700 /tmp/fixture/a", shell=True, check=True)
        ''', self.RECIPE), [7, 10, 14])

    def test_the_image_functions_are_the_text_the_cache_key_reaches(self):
        import ast
        tree = ast.parse(textwrap.dedent('''
            class Recipe:
                def cache_identity(self, key):
                    return self._identity(key)
                def _identity(self, key):
                    self.plan(key)
                    return digest(self.cloud_config(key))
                def plan(self, key):
                    return capture_host(key)
                def cloud_config(self, key) -> str:
                    return render(key)
                def boot(self) -> str:
                    return "runtime"
            def render(text) -> str:
                return text + sizes(text)
            def sizes(text):
                return label(text)
            def label(text) -> str:
                return text
            def capture_host(key):
                return host_command(key)
            def host_command(key) -> str:
                return key
            def digest(text):
                return text
            def unrelated() -> str:
                return render("x")
        '''))
        # Text is what a `-> str` function returns: entered from the recipe's own methods, followed only into more
        # text. A module function that is not text (`capture_host`, `digest`) is the host's, and nothing past it is
        # image text, whatever it returns.
        self.assertEqual(check.image_functions(tree), {"Recipe.cloud_config", "render"})

    def test_host_side_code_the_cache_key_reaches_is_read(self):
        self.assertEqual(_test_lines('''
            import subprocess
            class FixtureRecipe:
                def cache_identity(self, public_key):
                    return self._identity(public_key)
                def _identity(self, public_key):
                    self.plan()
                    return self.cloud_config(public_key)
                def plan(self):
                    subprocess.run("mkdir -p -m 0700 /var/cache/fixture/plan", shell=True, check=True)
                    return capture_host()
                def cloud_config(self, public_key) -> str:
                    return "install -d -m 0755 /opt/fixture"
            def capture_host():
                return run(host_command())
            def host_command() -> str:
                return "mkdir -p -m 0700 /var/cache/fixture/host"
        ''', self.RECIPE), [10, 17])

    def test_the_repositorys_image_recipes_keep_their_text_and_read_clean(self):
        for name in ("arch_guest", "fedora_guest", "ubuntu_guest"):
            path = f"tests/vm/vm_acceptance/{name}.py"
            with self.subTest(recipe=name):
                source = (ROOT / path).read_bytes()
                self.assertIn(b"install -d -m 0755", source)
                self.assertEqual(check.findings(path, source), [])


class TheRepositoryHoldsToIt(TreeCheckContractMixin, unittest.TestCase):
    check_module = check
    repo_include_path = True

    def test_every_listed_file_is_in_the_repository(self):
        contents = check.working_tree_contents(ROOT)
        self.assertEqual(sorted(set(check.LISTED) - set(contents)), [])

    def test_the_rust_test_runtime_makes_its_homes_private_itself(self):
        self.assertNotIn("scripts/rust_test_runtime.py", check.LISTED)
        self.assertEqual(check.findings("scripts/rust_test_runtime.py",
                                        (ROOT / "scripts/rust_test_runtime.py").read_bytes()), [])

    def test_no_test_code_holds_a_listed_count(self):
        self.assertEqual([path for path in check.LISTED if check._test_code(path)], [])


if __name__ == "__main__":
    unittest.main()
