"""Real children exercise cancellation, deadline finalization and inherited leases."""
from __future__ import annotations

import contextlib
import io
import os
from pathlib import Path
import signal
import select
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from types import SimpleNamespace


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import process_scope as scope
import bounded_scheduler
from lock_context import LockPurpose, acquire_ofd_write_lock_byte, read_slot_context
from vm_acceptance import slot_locking
from vm_acceptance import provisioning
from vm_acceptance.core import create_private_file
from vm_acceptance.ubuntu_guest import UBUNTU_24_04
from background_priority_fixture import fake_background_priority
from vm_acceptance.guest_facts import GuestHostKey

#: A stand-in for the guests' host key pair; this test never boots a real guest.
HOST_KEY = GuestHostKey(private="fixture private key\n", public="ssh-ed25519 AAAAfixture")


class ExecutionLifetimeTests(unittest.TestCase):
    def test_provisioning_launch_inherits_its_lease_and_cleans_up_on_failure_or_cancellation(self):
        for cancelled, reached in ((False, False), (True, False), (False, True)):
            with self.subTest(cancelled=cancelled, reached=reached), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                ready_read, ready_write = os.pipe()
                self.addCleanup(os.close, ready_read)
                self.addCleanup(os.close, ready_write)
                with tempfile.TemporaryFile() as backing:
                    backing.write(b"owned slot"); backing.flush()
                    lease = slot_locking.VmSlotLease(os.dup(backing.fileno()), 0)
                    self.addCleanup(lease.close)
                    children, watches, commands = [], [], []
                    actual_popen = subprocess.Popen
                    def launch(command, **options):
                        self.assertEqual(command[0], "qemu-system-x86_64")
                        commands.append(command)
                        self.assertEqual(options["pass_fds"], lease.pass_fds)
                        source = (f"import os, signal; os.write({ready_write}, "
                                  f"os.pread({lease.pass_fds[0]}, 32, 0)); signal.pause()")
                        child = actual_popen([sys.executable, "-c", source],
                            **dict(options, pass_fds=(*options["pass_fds"], ready_write)))
                        children.append(child)
                        return child
                    def ready(*args, watch):
                        watches.append(watch)
                        self.assertEqual(watch.console, root / "artifacts" / watch.evidence.name / "serial.log")
                        self.assertIn(f"unix:{watch.qmp},server=on,wait=off", commands[0])
                        self.assertTrue(watch.qmp.parent.is_dir())
                        self.assertTrue(select.select([ready_read], [], [], 10)[0])
                        self.assertEqual(os.read(ready_read, 32), b"owned slot")
                        if cancelled:
                            os.kill(os.getpid(), signal.SIGTERM)
                        if not reached:
                            raise RuntimeError("injected startup failure")
                    def retain(*args):
                        self.assertIsNone(children[0].poll(), 'guest must still be alive during evidence collection')
                    expected = scope.CommandCancelled if cancelled else RuntimeError
                    with (mock.patch.object(provisioning, "ARTIFACTS", root / "artifacts"),
                          mock.patch.object(provisioning, "CACHE", root / "cache"),
                          mock.patch.object(provisioning, "selected_guest_recipe", return_value=UBUNTU_24_04),
                          mock.patch.object(provisioning, "provisioning_store_config", return_value=SimpleNamespace(log=root / "store.log")),
                          mock.patch.object(provisioning.builder_status, "BuilderStatus"),
                          mock.patch.object(provisioning, "provisioning_cloud_config", return_value="fixture"),
                          mock.patch.object(provisioning, "run"),
                          mock.patch.object(provisioning.package_store, "prepare_store", return_value=True),
                          mock.patch.object(provisioning.package_store, "summarize_log", return_value=None),
                          mock.patch.object(provisioning, "provisioning_netdev", return_value="fixture"),
                          fake_background_priority(provisioning),
                          mock.patch.object(provisioning, "wait_for_ssh", ready),
                          mock.patch.object(provisioning, "wait_for_cache_provisioning",
                                            side_effect=RuntimeError('injected provisioning failure')),
                          mock.patch.object(provisioning, "retain_failed_provisioning_journal", side_effect=retain) as evidence,
                          mock.patch.object(provisioning.subprocess, "Popen", launch)):
                        with self.assertRaises(expected):
                            provisioning.build_provisioned_image(root / "image", root / "manifest", root / "base",
                                root / "key", "public", HOST_KEY, "cache-key", {}, 2222, lease)
                    self.assertEqual(evidence.call_count, int(reached))
                    self.assertEqual(len(children), 1)
                    self.assertEqual(len(watches), 1)
                    self.assertFalse(watches[0].qmp.parent.exists(), "the guest's control directory was left behind")
                    self.assertIsNotNone(children[0].returncode)
                    self.assertFalse(Path(f"/proc/{children[0].pid}").exists())
    @contextlib.contextmanager
    def ordinary_umask(self):
        previous = os.umask(0o022)
        try:
            yield
        finally:
            os.umask(previous)

    def test_the_provisioning_partial_is_private_before_qemu_img_writes_it(self):
        with tempfile.TemporaryDirectory() as temporary, tempfile.TemporaryFile() as backing:
            root = Path(temporary)
            lease = slot_locking.VmSlotLease(os.dup(backing.fileno()), 0)
            self.addCleanup(lease.close)
            created = []
            def run(argv, **options):
                if argv[:2] == ["qemu-img", "create"]:
                    created.append((Path(argv[-1]), stat.S_IMODE(os.lstat(argv[-1]).st_mode)))
                    raise RuntimeError("stop")
            with (mock.patch.object(provisioning, "ARTIFACTS", root / "artifacts"),
                  mock.patch.object(provisioning, "CACHE", root / "cache"),
                  mock.patch.object(provisioning, "selected_guest_recipe", return_value=UBUNTU_24_04),
                  mock.patch.object(provisioning, "provisioning_store_config", return_value=SimpleNamespace(log=root / "store.log")),
                  mock.patch.object(provisioning.builder_status, "BuilderStatus"),
                  mock.patch.object(provisioning, "provisioning_cloud_config", return_value="fixture"),
                  mock.patch.object(provisioning.package_store, "summarize_log", return_value=None),
                  mock.patch.object(provisioning, "run", side_effect=run),
                  self.ordinary_umask()):
                with self.assertRaisesRegex(RuntimeError, "cache creation failed: stop"):
                    provisioning.build_provisioned_image(root / "image", root / "manifest", root / "base",
                        root / "key", "public", HOST_KEY, "cache-key", {}, 2222, lease)
            self.assertEqual([mode for _, mode in created], [0o600])
            self.assertEqual(created[0][0].parent, root / "cache")
            self.assertFalse(os.path.lexists(created[0][0]), "the half-built image was left behind")

    def test_a_private_file_is_new_empty_and_never_another_files_link(self):
        with tempfile.TemporaryDirectory() as temporary, self.ordinary_umask():
            root = Path(temporary)
            image = root / "image"
            create_private_file(image)
            status = os.lstat(image)
            self.assertTrue(stat.S_ISREG(status.st_mode))
            self.assertEqual((stat.S_IMODE(status.st_mode), status.st_size), (0o600, 0))
            with self.assertRaises(FileExistsError):
                create_private_file(image)
            (root / "link").symlink_to(root / "elsewhere")
            with self.assertRaises(FileExistsError):
                create_private_file(root / "link")
            self.assertFalse(os.path.lexists(root / "elsewhere"))

    def test_parallel_scheduler_borrows_the_latch_and_stops_admission_on_cancellation(self):
        with tempfile.TemporaryDirectory() as temporary:
            marker = Path(temporary) / "must-not-run"
            tasks = (
                bounded_scheduler.ScheduledTask("cancel", (sys.executable, "-c",
                    "import os,signal; os.kill(os.getppid(),signal.SIGTERM); signal.pause()")),
                bounded_scheduler.ScheduledTask("later", (sys.executable, "-c",
                    f"import pathlib; pathlib.Path({str(marker)!r}).touch()")),
            )
            with self.assertRaises(scope.CommandCancelled) as finalized:
                with scope.cancellation_scope() as owner:
                    handler = signal.getsignal(signal.SIGTERM)
                    with self.assertRaises(scope.CommandCancelled) as caught:
                        bounded_scheduler.run_tasks(tasks, max_parallel=1, heading="cancellation contract",
                            working_directory=Path(temporary), output=io.BytesIO())
                    retained_handler = signal.getsignal(signal.SIGTERM)
            # Finalizing a cancelled owner can wrap a prior assertion failure.
            # Check observations after it has restored handlers and unwound.
            self.assertIsNone(finalized.exception.__cause__)
            self.assertEqual(finalized.exception.signal_number, signal.SIGTERM)
            self.assertEqual(caught.exception.signal_number, signal.SIGTERM)
            self.assertIs(retained_handler, handler)
            self.assertFalse(marker.exists())
            # The enclosing owner remains cancelled even after the nested
            # scheduler has delivered its terminal status and closed logs.
            self.assertEqual(owner.signal_number, signal.SIGTERM)
    def test_deadline_distinguishes_refused_start_late_start_and_late_completion(self):
        with tempfile.TemporaryDirectory() as temporary:
            marker = Path(temporary) / "not-started"
            execution = scope.supervise(
                [sys.executable, "-c", f"import pathlib; pathlib.Path({str(marker)!r}).touch()"],
                deadline=scope.ExecutionDeadline(0, clock=lambda: 0),
            )
            self.assertEqual(execution.deadline_phase, "before_spawn")
            self.assertIsNone(execution.returncode)
            self.assertFalse(marker.exists())

        for phase in ("startup", "completion"):
            with self.subTest(phase=phase):
                now = [0.0]
                popen, wait4 = scope.subprocess.Popen, scope.os.wait4
                def launch(*args, **kwargs):
                    child = popen(*args, **kwargs)
                    if phase == "startup":
                        now[0] = 20.0
                    return child
                def wait(pid, flags):
                    result = wait4(pid, flags)
                    if result[0] and phase == "completion":
                        now[0] = 20.0
                    return result
                before = scope.current_children()
                with mock.patch.object(scope.subprocess, "Popen", launch), mock.patch.object(scope.os, "wait4", wait):
                    execution = scope.supervise(
                        [sys.executable, "-c", "pass"],
                        deadline=scope.ExecutionDeadline(10, "lane_cap", lambda: now[0]),
                    )
                self.assertEqual(execution.termination, "deadline")
                self.assertEqual(execution.deadline_phase, phase)
                self.assertEqual(execution.exit_code, 124)
                self.assertEqual(execution.record()["deadline_source"], "lane_cap")
                if phase == "completion":
                    self.assertEqual(execution.returncode, 0)
                    self.assertEqual(execution.completion_observed_monotonic, 20)
                self.assertEqual(scope.current_children(), before)
        native = scope.supervise([sys.executable, "-c", "raise SystemExit(124)"])
        self.assertEqual(native.exit_code, 124)
        self.assertEqual(native.termination, "exited")
        self.assertIsNone(native.deadline_phase)

    def test_outer_cleanup_records_cancellation_with_one_handler_set_and_no_next_work(self):
        for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            with self.subTest(signal=number):
                original = signal.getsignal(number)
                following = []
                observed = []
                forwarded = []
                second = signal.SIGINT if number != signal.SIGINT else signal.SIGTERM
                def operation():
                    with scope.cancellation_scope() as owner:
                        installed = signal.getsignal(number)
                        result = scope.supervise([sys.executable, "-c", "pass"])
                        observed.append((result.exit_code, installed, signal.getsignal(number)))
                        with owner.defer(), owner.subscribe(forwarded.append):
                            os.kill(os.getpid(), number)
                            os.kill(os.getpid(), second)
                        owner.checkpoint()
                        following.append(True)
                self.assertEqual(scope.command_main(operation), 128 + number)
                self.assertEqual(len(observed), 1)
                exit_code, installed, retained_handler = observed[0]
                self.assertEqual(exit_code, 0)
                self.assertIs(retained_handler, installed)
                self.assertEqual(forwarded, [number, second])
                self.assertEqual(following, [])
                self.assertEqual(signal.getsignal(number), original)

    def test_late_fork_and_orderly_close_keep_the_slot_until_the_last_inherited_holder_exits(self):
        for abrupt in (False, True):
            with self.subTest(abrupt=abrupt), tempfile.TemporaryDirectory() as temporary:
                path = Path(temporary) / "slot.lock"
                control_read, control_write = os.pipe()
                source = '''
import os, signal, subprocess, sys
from pathlib import Path
sys.path[:0] = [sys.argv[1], sys.argv[2]]
from vm_acceptance import slot_locking
slot_locking.vm_slot_lock_path = lambda: Path(sys.argv[3])
control = int(sys.argv[4])
with slot_locking.admitted_vm_slot() as lease:
    print("ready", flush=True)
    os.read(control, 1)
    child = subprocess.Popen([sys.executable, '-c', 'import signal; signal.pause()'],
        pass_fds=lease.pass_fds, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print(child.pid, flush=True)
    if sys.argv[5] == 'abrupt':
        signal.pause()
'''
                with scope.subreaper(), scope.descendant_scope():
                    worker = subprocess.Popen([sys.executable, "-c", source, str(ROOT / "scripts"),
                                               str(ROOT / "tests/vm"), str(path), str(control_read),
                                               "abrupt" if abrupt else "close"],
                                              pass_fds=(control_read,), stdout=subprocess.PIPE, text=True)
                    os.close(control_read)
                    child = None
                    original_children = scope._children
                    try:
                        self.assertEqual(worker.stdout.readline(), "ready\n")
                        def fork_after_snapshot(pid):
                            nonlocal child
                            children = original_children(pid)
                            if pid == worker.pid and child is None:
                                self.assertEqual(children, set())
                                os.write(control_write, b"!")
                                child = int(worker.stdout.readline())
                            return children
                        if abrupt:
                            with mock.patch.object(scope, "_children", fork_after_snapshot):
                                scope._kill_tree(worker.pid)
                        else:
                            os.write(control_write, b"!")
                            child = int(worker.stdout.readline())
                        worker.wait(timeout=10)
                        with path.open("r+") as challenger:
                            self.assertFalse(acquire_ofd_write_lock_byte(
                                challenger.fileno(), 0, purpose=LockPurpose.VM_ACCEPTANCE_GUEST))
                            self.assertIsNotNone(read_slot_context(challenger.fileno(), 0))
                            descriptor = os.pidfd_open(child)
                            try:
                                os.kill(child, signal.SIGKILL)
                                poller = select.poll()
                                poller.register(descriptor, select.POLLIN)
                                self.assertTrue(poller.poll(10_000), "the inherited holder did not exit")
                                # This is an adopted orphan. checkpoint_unittest's
                                # SIGCHLD owner may already have reaped it; the
                                # pidfd still proves that this exact holder exited.
                                try:
                                    os.waitpid(child, 0)
                                except ChildProcessError:
                                    pass
                            finally:
                                os.close(descriptor)
                            self.assertTrue(acquire_ofd_write_lock_byte(
                                challenger.fileno(), 0, purpose=LockPurpose.VM_ACCEPTANCE_GUEST))
                    finally:
                        os.close(control_write)
                        if worker.poll() is None:
                            worker.kill()
                        worker.wait()
                        worker.stdout.close()
