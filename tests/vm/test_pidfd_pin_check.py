"""
Tests and enforces scripts/pidfd_pin_check.py via make tree-check; only process_scope.pin_process
may interpret pidfd_open failures.
pidfd_open returns EINVAL (kernels <6.16, e.g. guest 6.8 for reaped group/session leaders with live
members) or ENOENT, not just ESRCH, which broke supervision_restart.
"""

from __future__ import annotations

import unittest
from unittest import mock

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import pidfd_pin_check  # noqa: E402


class TheCheckerFindsFailuresReadAsAnswers(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = pidfd_pin_check
    default_path = "scripts/example.py"
    repo_check_tracked_gone = True
    scanned_cases = [(
        ["scripts/process_scope.py", "tests/vm/directory_watch.py", "src/x.py", "root/y.py",
         "tools/fresh-install/fresh_install.py", "scripts/run.sh", "README.md",
         "tests/vm/test_pidfd_pin_check.py"],
        ["scripts/process_scope.py", "tests/vm/directory_watch.py", "src/x.py", "root/y.py",
         "tools/fresh-install/fresh_install.py"],
    )]

    def test_the_cleanup_that_failed_supervision_restart_is_refused(self):
        self.assertEqual(self.found('''
            def _kill_tree(pid, parent_pid=None):
                try:
                    descriptor = os.pidfd_open(pid)
                except ProcessLookupError:
                    return
            '''), ["pidfd_open catches ProcessLookupError"])

    def test_every_guard_that_reads_a_failure_as_an_answer_is_refused(self):
        self.assertEqual(self.found('''
            from os import pidfd_open

            def gone_by_type(pid):
                try:
                    return os.pidfd_open(pid)
                except (FileNotFoundError, ProcessLookupError, PermissionError):
                    return None

            def gone_converted(pid):
                try:
                    return os.pidfd_open(pid)
                except ProcessLookupError as error:
                    raise Gone(pid) from error

            def gone_by_number(pid):
                try:
                    return os.pidfd_open(pid)
                except OSError as error:
                    if error.errno == errno.ESRCH:
                        return None
                    raise

            def silenced(pid):
                try:
                    return pidfd_open(pid)
                except OSError:
                    return None

            def silenced_more(pid):
                try:
                    return os.pidfd_open(pid)
                except Exception:
                    pass

            def silenced_all(pid):
                try:
                    return os.pidfd_open(pid)
                except:
                    pass

            def suppressed(pid):
                with contextlib.suppress(ProcessLookupError):
                    return os.pidfd_open(pid)

            def suppressed_more(pid):
                with suppress(OSError, ValueError):
                    return os.pidfd_open(pid)

            def outer_guard(pid):
                try:
                    try:
                        return os.pidfd_open(pid)
                    except TimeoutError:
                        raise
                except ProcessLookupError:
                    return None
            '''), ["pidfd_open catches ProcessLookupError", "pidfd_open catches ProcessLookupError",
                   "pidfd_open tells ESRCH apart", "pidfd_open goes on past OSError", "pidfd_open goes on past Exception",
                   "pidfd_open goes on past <bare>", "pidfd_open suppresses ProcessLookupError",
                   "pidfd_open suppresses OSError", "pidfd_open catches ProcessLookupError"])

    def test_the_helper_a_failure_passed_on_and_a_marked_pin_are_accepted(self):
        self.assertEqual(self.found('''
            def through_the_helper(pid):
                try:
                    return process_scope.pin_process(pid)
                except ProcessLookupError:
                    return None

            def unguarded(pid):
                return os.pidfd_open(pid)

            def passed_on(pid):
                try:
                    handle = os.pidfd_open(pid)
                except BaseException:
                    cleanup()
                    raise
                try:
                    return os.pidfd_open(pid)
                except OSError as error:
                    raise Refused(pid) from error

            def other_failures(pid):
                try:
                    return os.pidfd_open(pid)
                except (TimeoutError, KeyboardInterrupt):
                    return None

            def after_the_guard(pid):
                try:
                    started()
                except OSError:
                    return None
                else:
                    return os.pidfd_open(pid)
                finally:
                    os.pidfd_open(pid)

            def defined_under_a_guard(pid):
                try:
                    def later():
                        return os.pidfd_open(pid)
                except OSError:
                    return None
                return later

            def expected_by_a_test(self, pid):
                with self.assertRaises(OSError):
                    os.pidfd_open(pid)

            def own_child(process):
                try:
                    return os.pidfd_open(process.pid)  # pidfd pin: exempt a child not yet waited for keeps its number
                except OSError:
                    return None
            '''), [])

    def test_only_the_helper_itself_reads_the_kernels_answers(self):
        helper = '''
            def pin_process(pid):
                try:
                    return os.pidfd_open(pid)
                except OSError as error:
                    if error.errno in (errno.EINVAL, errno.ENOENT) and pid > 0:
                        raise ProcessLookupError(errno.ESRCH, "gone") from error
                    raise
            '''
        self.assertEqual(self.found(helper, "scripts/process_scope.py"), [])
        self.assertEqual(self.found(helper, "scripts/elsewhere.py"), ["pidfd_open tells ESRCH apart"])

    def test_a_listed_file_may_only_lose_calls(self):
        source = '''
            def first(pid):
                try:
                    return os.pidfd_open(pid)
                except ProcessLookupError:
                    return None

            def second(pid):
                try:
                    return os.pidfd_open(pid)
                except ProcessLookupError:
                    return None
            '''
        with mock.patch.dict(pidfd_pin_check.LISTED, {"root/listed.py": 2}):
            self.assertEqual(self.found(source, "root/listed.py"), [])
        with mock.patch.dict(pidfd_pin_check.LISTED, {"root/listed.py": 1}):
            self.assertEqual(self.found(source, "root/listed.py"), ["pidfd_open catches ProcessLookupError"] * 2)
        with mock.patch.dict(pidfd_pin_check.LISTED, {"root/listed.py": 3}):
            self.assertEqual(self.found(source, "root/listed.py"), ["has 2 such pidfd_open calls, 3 listed"])
        with mock.patch.dict(pidfd_pin_check.LISTED, {"root/listed.py": 1}):
            self.assertEqual(self.found("x = 1\n", "root/listed.py"), ["has 0 such pidfd_open calls, 1 listed"])

if __name__ == "__main__":
    unittest.main()
