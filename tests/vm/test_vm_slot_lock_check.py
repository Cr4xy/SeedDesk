"""Tests scripts/vm_slot_lock_check.py (run in every gate via make tree-check) and holds the repo to
it: a VM plan without its own forwarding-port lock derives one from Git storage, passing in a chat
checkout but failing from a sealed source copy.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import vm_slot_lock_check  # noqa: E402


class TheCheckerFindsPlansWithoutALockOfTheirOwn(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = vm_slot_lock_check
    default_path = "tests/vm/test_example.py"
    scanned_cases = [(
        ["tests/vm/test_vm_interactive.py", "tests/vm/vm_substrate.py",
         "tests/vm/vm_acceptance/slot_locking.py", "tests/vm/vm_acceptance/test_x.py",
         "scripts/test_jobs.py", "tests/vm/test_notes.txt",
         "tests/vm/test_vm_slot_lock_check.py"],
        ["tests/vm/test_vm_interactive.py", "tests/vm/vm_acceptance/test_x.py"],
    )]

    def test_a_plan_built_without_a_lock_of_its_own_is_refused(self):
        self.assertEqual(self.found('''
            class Plans(unittest.TestCase):
                def test_in_process(self):
                    vm_substrate.build_plan(arguments)

                def test_the_slot_layout(self):
                    vm_substrate.slot_layout()

                def test_in_a_child(self):
                    script = """
            import vm_substrate
            status = vm_substrate.main(['plan', '--cache', '/fixture/cache'])
            """
                    subprocess.run([sys.executable, '-c', script])

                def test_as_a_command(self):
                    subprocess.run([sys.executable, 'tests/vm/vm_substrate.py', 'slots'])
            '''), ["builds a VM plan without a slot lock of its own"] * 4)

    def test_a_plan_whose_test_owns_its_lock_or_says_why_it_needs_none_is_accepted(self):
        self.assertEqual(self.found('''
            class Plans(unittest.TestCase):
                def test_owned_in_the_environment(self):
                    with tempfile.TemporaryDirectory() as directory:
                        lock = Path(directory) / "vm-acceptance.lock"
                        environment = {**os.environ, vm_test.VM_LOCK_PATH_ENV: str(lock)}
                        subprocess.run([sys.executable, 'tests/vm/vm_substrate.py', 'plan'], env=environment)

                def test_owned_by_name(self):
                    with mock.patch.dict(os.environ, {"SEEDDESK_VALIDATION_VM_LOCK": "/owned/lock"}):
                        def build():
                            return vm_substrate.build_plan(arguments)
                        build()

                def test_stopped_before_the_slot_layout(self):
                    vm_substrate.build_plan(arguments)  # vm slot lock: exempt stopped at its lab fixtures

                def test_another_command(self):
                    vm_substrate.interactive_qemu_arguments(overlay=Path("/w/guest.qcow2"))
            '''), [])

if __name__ == "__main__":
    unittest.main()
