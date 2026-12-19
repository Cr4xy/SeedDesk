"""The unlock prompt's journal fences and the PAM helper boundary case."""

from pathlib import Path
import copy
import json
import os
import queue
import shlex
import socket
import struct
import subprocess
import sys
import threading
import tempfile
import types
import unittest
from unittest import mock

from vm_acceptance import pam_unlock, pam_unlock_fixture_backend, pam_unlock_fixtures, unlock_prompt
from vm_acceptance.operation import Deadline
import pam_helper_fixture as driver
from vm_acceptance.pam_unlock_fixtures import INSTALLED_ATTEMPTS

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from process_scope import descendant_scope, subreaper
import atomic_file


class UnlockPromptTests(unittest.TestCase):
    def test_unlock_still_requires_a_fresh_masked_prompt(self):
        guest = object()
        baseline = '{"fields":{"event":"session_authentication_prompt","credential":"password","style":"masked"}}'
        for prompts in ([], [{"style": "masked"}], [{"style": "masked"}, {"style": "visible"}]):
            with (
                self.subTest(prompts=prompts),
                mock.patch.object(unlock_prompt, "journal_snapshot", return_value=baseline) as snapshot,
                mock.patch.object(unlock_prompt, "press_key"),
                mock.patch.object(unlock_prompt, "await_journal_event", return_value=prompts) as awaited,
                self.assertRaisesRegex(RuntimeError, "did not ask for the guest password"),
            ):
                unlock_prompt.begin_unlock(guest)
            snapshot.assert_called_once_with(guest)
            awaited.assert_called_once_with(
                guest, "session_authentication_prompt", 2, credential="password")


class _Token:
    def check(self):
        pass


class _Authority:
    def capture(self):
        return _Token()


class _Result:
    def __init__(self, stdout="", stderr="", returncode=0):
        self.stdout, self.stderr, self.returncode = stdout, stderr, returncode


class _FakeGuest:

    def __init__(self, work=None, responder=None):
        self.work = work
        self.commands = []
        self._responder = responder or (lambda command, check: _Result())
        self.observation_authority = _Authority()

    def ssh(self, command, check=True):
        self.commands.append(command)
        return self._responder(command, check)


class MigratedBodyTests(unittest.TestCase):
    def test_the_body_is_admitted_by_the_scenario_boundary(self):
        # The boundary walks the body's module imports; the raw-guest
        # fresh-prompt fence lives in unlock_prompt so that walk stays clean.
        from vm_acceptance.scenario_boundary import require_ordinary_scenario
        report = require_ordinary_scenario(pam_unlock.pam_helper_boundary_phase)
        self.assertEqual(sorted(source.module for source in report.sources), [
            "vm_acceptance.operation_executor", "vm_acceptance.pam_unlock"])

    """The body drives the fixture alone, and owns no Guest."""

    def test_body_joins_one_touchscreen_unlock_to_the_existing_installed_witness(self):
        calls = []

        class Fixtures:
            def establish_pam_boundary(self, *, deadline):
                calls.append(("establish", deadline))

            def unlock_with_touchscreen(self, *, deadline):
                calls.append(("touchscreen", deadline))

        class Experiments:
            def run(self, identity, parameters, *, deadline):
                calls.append(("experiment", identity, parameters, deadline))

        context = types.SimpleNamespace(
            fixtures=Fixtures(), experiments=Experiments(),
            deadline=lambda seconds: ("deadline", seconds),
        )
        pam_unlock.pam_helper_boundary_phase(context)

        self.assertEqual(calls, [("establish", ("deadline", 120)),
                                 ("touchscreen", ("deadline", 120))])

    def test_facade_exposes_only_the_boundary_and_no_private_helper(self):
        methods = {
            name for name, value in vars(pam_unlock_fixtures.PamUnlockFixtures).items()
            if not name.startswith("_") and callable(value)
        }
        self.assertEqual(methods, {"establish_pam_boundary", "unlock_with_touchscreen"})

    def test_touchscreen_fixture_requires_the_installed_witness_and_never_replays(self):
        bridge = mock.Mock()
        fixture = pam_unlock_fixture_backend.GuestPamUnlockFixtures(_FakeGuest(), bridge, object())
        deadline = Deadline.after(2)
        with self.assertRaises(RuntimeError):
            fixture.unlock_with_touchscreen(deadline=deadline)
        bridge.unlock_with_touchscreen.assert_not_called()
        fixture._witness_complete = True
        bridge.unlock_with_touchscreen.side_effect = ConnectionError("dispatch is unknown")
        with self.assertRaises(ConnectionError):
            fixture.unlock_with_touchscreen(deadline=deadline)
        with self.assertRaises(RuntimeError):
            fixture.unlock_with_touchscreen(deadline=deadline)
        bridge.unlock_with_touchscreen.assert_called_once()


class PamGraphicsFixtureTests(unittest.TestCase):
    def graphs(self):
        from vm_acceptance.registry import VM_SCENARIO_GRAPHS
        return VM_SCENARIO_GRAPHS

    @staticmethod
    def _graph(*cases):
        from vm_acceptance.scenario_graph import VmCase, VmScenarioGraph

        def phase(guest):
            pass

        return VmScenarioGraph("desktop", tuple(VmCase(case_id, phase, **kwargs) for case_id, kwargs in cases))

    def test_pam_closure_uses_one_output_and_keeps_its_existing_prerequisites(self):
        plan = self.graphs()["desktop"].plan("pam-unlock")
        self.assertEqual(plan.case_ids, ("guest-preflight", "session-ready", "pam-unlock"))
        self.assertEqual(plan.graphics_output_count, 1)
        self.assertEqual([case.graphics_outputs for case in plan.cases], [(1, 2), (1, 2), (1,)])

    def test_single_display_cases_prefer_one_output_while_multi_display_cases_keep_two(self):
        one_output_full_cases = {"guest-preflight", "keyboard-leds", "console-refusal"}
        two_output_desktop_cases = {"appearance"}
        for mode, graph in self.graphs().items():
            for case in graph.cases:
                expected = 2 if (
                    (mode == "full" and case.case_id not in one_output_full_cases)
                    or (mode == "desktop" and case.case_id in two_output_desktop_cases)
                ) else 1
                with self.subTest(mode=mode, case=case.case_id):
                    self.assertEqual(graph.plan(case.case_id).graphics_output_count, expected)

    def test_incompatible_mixed_selection_is_refused_before_guest_setup(self):
        from vm_acceptance import runner

        graphs = {"desktop": self._graph(("pam-unlock", {"graphics_outputs": (1,)}),
                                         ("two-output", {"graphics_outputs": (2,)}))}
        args = types.SimpleNamespace(mode="desktop", case=["pam-unlock", "two-output"])
        with (mock.patch.object(runner, "validate_vm_arguments"),
              mock.patch.object(runner, "preflight") as preflight,
              mock.patch.object(runner, "Guest") as guest,
              self.assertRaisesRegex(ValueError, "incompatible graphics output requirements")):
            runner._run_vm_layer(args, object(), graphs)
        preflight.assert_not_called()
        guest.assert_not_called()

    def test_invalid_topology_metadata_and_incompatible_prerequisites_are_refused(self):
        for invalid in ((), (0,), (3,), (True,), (2, 1), (1, 1), [1]):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(ValueError, "graphics output requirements"):
                self._graph(("invalid", {"graphics_outputs": invalid}))
        graph = self._graph(("two", {"graphics_outputs": (2,)}),
                            ("one", {"depends_on": ("two",), "graphics_outputs": (1,)}))
        with self.assertRaisesRegex(ValueError, "incompatible graphics output requirements"):
            graph.plan("one").graphics_output_count

    def test_declared_pam_topology_reaches_the_guest_prepared_qemu_devices(self):
        from vm_acceptance import guest as lifecycle
        from vm_acceptance.vm_config import graphics_arguments
        plan = self.graphs()["desktop"].plan("pam-unlock")
        with tempfile.TemporaryDirectory() as directory:
            with mock.patch.object(lifecycle, "slot_port", return_value=2222):
                guest = lifecycle.Guest(types.SimpleNamespace(mode="desktop"), Path(directory),
                    types.SimpleNamespace(index=0), Path("unused.qcow2"), Path("unused-key"), "fixture-cache",
                    graphics_output_count=plan.graphics_output_count)
            try:
                devices = guest._graphics_arguments
                self.assertIn("virtio-gpu-pci,id=display0", devices)
                self.assertNotIn("virtio-gpu-pci,id=display1", devices)
                self.assertIn("virtio-multitouch-pci,id=seeddesk-touchscreen,display=display0,head=0", devices)
                self.assertEqual(devices, tuple(graphics_arguments("desktop", output_count=1)))
            finally:
                guest.stop()
        for mode in ("desktop", "full", "mutator"):
            with self.subTest(mode=mode):
                self.assertIn("virtio-gpu-pci,id=display1", graphics_arguments(mode))
        self.assertEqual(graphics_arguments("vkms"), ["-vga", "none"])
        for invalid in (0, 3, True, None):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                graphics_arguments("desktop", output_count=invalid)


class _Probe:
    """The common owner is qualified separately; expose its original calls."""

    def __init__(self, backend, records):
        self.backend, self.records = backend, records
        self.calls = []
        self.failures = {}
        self.identity = {"allocation": backend._allocation, "invocation": "b" * 32,
                         "pid": 401, "start_ticks": 99}
        self.main_result = {"ExecMainCode": "1", "ExecMainStatus": "0"}
        self.pending = False

    def _call(self, name):
        self.calls.append(name)
        if name in self.failures:
            raise RuntimeError(self.failures[name])

    def start(self, *, deadline):
        if self.backend._owner is not self:
            raise RuntimeError("owner was not retained before startup")
        self._call("start")

    def read(self, *, deadline):
        self._call("read")
        if self.pending:
            raise RuntimeError("a publication escaped its acknowledgement")
        self.pending = True
        return self.records.pop(0)

    def acknowledge(self, *, deadline):
        self._call("acknowledge")
        if not self.pending:
            raise RuntimeError("acknowledgement has no original publication")
        self.pending = False

    def finish(self, *, deadline):
        if self.pending or self.records:
            raise RuntimeError("completion did not drain its original publications")
        self._call("finish")

    def retire(self, *, deadline):
        self._call("retire")


class PamBoundaryFixtureTests(unittest.TestCase):
    def setUp(self):
        work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.guest = _FakeGuest(work=work, responder=self.respond)
        self.backend = pam_unlock_fixture_backend.GuestPamUnlockFixtures(self.guest, object(), object())
        self.records = self.publications()
        self.probe = _Probe(self.backend, self.records)
        self.factory = self.enterContext(
            mock.patch.object(pam_unlock_fixture_backend, "_new_probe", return_value=self.probe))

    def respond(self, command, check):
        if "restore" in shlex.split(command):
            self.assertIn("retire", self.probe.calls)
            return _Result(stdout=json.dumps({"allocation": self.backend._allocation, "restored": True}))
        raise AssertionError("PAM adapter issued an unexpected guest mutation")

    def publications(self):
        policy = dict(device=1, inode=2, uid=0, gid=0, mode=0o644, digest="a" * 64)
        helper = dict(device=1, inode=3, uid=1000, gid=1000, mode=0o500, digest="b" * 64)
        allocation = self.backend._allocation
        records = [dict(allocation=allocation, phase="prepared", policy=policy, helper=helper, uid=1000)]
        attempts = []
        for index, (label, final, status) in enumerate(INSTALLED_ATTEMPTS):
            stages = ["helper_ready", "waiting_eof", "waiting_exit", "retired"]
            if final is None:
                stages.remove("waiting_eof")
            for stage in stages:
                receipt = dict(pid=500 + index, start_ticks=100,
                    prompts=[{"serial": 1, "style": "Masked"}]
                    if final is not None and stage != "helper_ready" else [],
                    final=copy.deepcopy(final) if stage != "helper_ready" else None,
                    eof=stage in {"waiting_exit", "retired"},
                    exit_code=status if stage == "retired" else None, retired=stage == "retired")
                records.append(dict(allocation=allocation, phase="attempt", label=label, stage=stage, helper=receipt))
            attempts.append(dict(receipt, label=label))
        records.append(dict(allocation=allocation, phase="complete", passed=True, policy_restored=True,
                            policy=policy, attempts=attempts, error=None))
        records.append(None)
        return json.loads(json.dumps(records))

    def establish(self):
        self.backend.establish_pam_boundary(deadline=Deadline.after(30))

    def test_owner_is_retained_before_start_and_every_checked_publication_is_acknowledged_once(self):
        self.establish()
        self.assertEqual(self.probe.calls, ["start"] + ["read", "acknowledge"] * 27 + ["finish"])
        args, kwargs = self.factory.call_args
        self.assertIs(args[0], self.guest)
        self.assertIsNone(args[1])
        self.assertEqual(args[2], self.backend._source)
        self.assertEqual(args[3][:2], ("run", self.backend._allocation))
        self.assertEqual(kwargs["allocation"], self.backend._allocation)
        self.assertIsInstance(kwargs["lifetime"], Deadline)
        self.assertEqual(self.guest.commands, [])
        self.assertTrue((self.guest.work / "pam-installed-witness.json").exists())
        with self.assertRaisesRegex(RuntimeError, "never replayed"):
            self.establish()
        self.factory.assert_called_once()

    def test_foreign_allocation_is_not_acknowledged(self):
        self.records[0]["allocation"] = "c" * 32
        with self.assertRaisesRegex(RuntimeError, "another allocation"):
            self.establish()
        self.assertEqual(self.probe.calls, ["start", "read"])

    def test_final_publication_cannot_hide_a_wrong_service_exit(self):
        self.probe.failures["finish"] = "wrong exact service exit"
        with self.assertRaisesRegex(RuntimeError, "wrong exact service exit"):
            self.establish()
        self.assertFalse((self.guest.work / "pam-installed-witness.json").exists())

    def test_lost_start_reply_cannot_replay_and_still_retires_before_restoration(self):
        self.probe.failures["start"] = "lost original release reply"
        with self.assertRaisesRegex(RuntimeError, "lost original release"):
            self.establish()
        with self.assertRaisesRegex(RuntimeError, "never replayed"):
            self.establish()
        self.backend.retire_dependents(deadline=Deadline.after(30))
        self.backend.restore_resources(deadline=Deadline.after(30))
        self.assertEqual(self.probe.calls, ["start", "retire"])
        self.factory.assert_called_once()
        command = shlex.split(self.guest.commands[0])
        self.assertEqual(command, ["sudo", "-n", "python3", "-c", self.backend._source,
                                   "restore", self.backend._allocation])
        self.assertTrue(self.backend._retired)

    def test_undrained_owner_blocks_policy_restoration(self):
        self.backend._owner = self.probe
        self.probe.failures["retire"] = "owned cgroup did not retire"
        with self.assertRaisesRegex(RuntimeError, "did not retire"):
            self.backend.retire_dependents(deadline=Deadline.after(30))
        with self.assertRaisesRegex(RuntimeError, "requires retired driver"):
            self.backend.restore_resources(deadline=Deadline.after(30))
        self.assertEqual(self.guest.commands, [])

    def test_retirement_closes_admission_even_before_start(self):
        self.backend.retire_dependents(deadline=Deadline.after(30))
        with self.assertRaisesRegex(RuntimeError, "never replayed"):
            self.establish()
        self.factory.assert_not_called()
        self.assertEqual(self.guest.commands, [])

    def test_skipped_stage_or_replaced_birth_is_not_acknowledged(self):
        for stage, birth in (("retired", 500), ("waiting_eof", 999)):
            self.records[:] = self.publications()
            self.backend._armed = False
            self.probe.calls.clear()
            self.probe.pending = False
            self.records[2].update(stage=stage)
            self.records[2]["helper"]["pid"] = birth
            with self.subTest(stage=stage, birth=birth), self.assertRaises(RuntimeError):
                self.establish()
            self.assertEqual(self.probe.calls, ["start", "read", "acknowledge", "read", "acknowledge", "read"])

    def test_completion_cannot_replace_the_saved_original_policy(self):
        self.records[-2]["policy"]["inode"] += 1
        with self.assertRaisesRegex(RuntimeError, "original policy"):
            self.establish()
        self.assertNotIn("finish", self.probe.calls)

    def test_completion_rejects_missing_eof_missing_reap_duplicates_and_wrong_primitives(self):
        complete = self.records[-2]
        pam_unlock_fixture_backend._completion(complete)
        for mutation in (
            lambda x: x["attempts"][0].update(eof=False),
            lambda x: x["attempts"][0].update(retired=False),
            lambda x: x["attempts"][0].update(exit_code=True),
            lambda x: x["attempts"][0]["prompts"][0].update(serial=True),
            lambda x: x["attempts"][0]["prompts"][0].update(serial=1.0),
            lambda x: x["attempts"][0]["final"].update(retry_after_micros=False),
            lambda x: x["attempts"][0]["final"].update(retry_after_micros=0.0),
            lambda x: x["attempts"][0].update(final={"outcome": "accepted"}),
            lambda x: x["attempts"].pop(),
            lambda x: x["attempts"].__setitem__(1, x["attempts"][0]),
            lambda x: x.update(policy_restored=False),
            lambda x: x.update(unexpected=True),
        ):
            invalid = copy.deepcopy(complete)
            mutation(invalid)
            with self.subTest(invalid=invalid), self.assertRaises(RuntimeError):
                pam_unlock_fixture_backend._completion(invalid)


class InstalledConversationTests(unittest.TestCase):
    def conversation(self, *, trailing=False):
        parent, peer = socket.socketpair()
        bound = driver.Bound(30)
        reached = queue.Queue()
        result = queue.Queue()
        receipt = dict(prompts=[], final=None)
        expected = {"outcome": "accepted"}

        def read():
            try:
                driver.conversation(parent, ["private-sentinel"], expected, receipt, bound, reached.put)
                result.put(None)
            except BaseException as error:
                result.put(error)

        worker = threading.Thread(target=read)
        worker.start()
        try:
            driver.send(peer, {"Prompt": {"serial": 1, "style": "Masked", "text": "Password:"}}, bound)
            header = driver.exact(peer, 4, bound)
            response = json.loads(driver.exact(peer, struct.unpack("!I", header)[0], bound))
            self.assertEqual(response["Response"]["serial"], 1)
            driver.send(peer, {"Finished": expected}, bound)
            self.assertEqual(reached.get(timeout=30), "waiting_eof")
            self.assertTrue(result.empty(), "a final frame passed before its held EOF")
            if trailing:
                driver.send(peer, {"Finished": expected}, bound)
            peer.shutdown(socket.SHUT_WR)
            answer = result.get(timeout=30)
            self.assertNotIn("private-sentinel", repr(receipt))
            return answer
        finally:
            peer.close()
            parent.close()
            worker.join(timeout=30)
            self.assertFalse(worker.is_alive(), "conversation worker was not retired")

    def test_a_final_frame_waits_for_its_original_eof(self):
        self.assertIsNone(self.conversation())

    def test_duplicate_final_after_the_first_result_is_rejected(self):
        result = self.conversation(trailing=True)
        self.assertIsInstance(result, RuntimeError)
        self.assertIn("after its final frame", str(result))

    def _run_rejected_conversation(self, write_peer, answers, expected):
        parent, peer = socket.socketpair()
        with parent, peer:
            bound = driver.Bound(30)
            write_peer(peer, bound)
            peer.shutdown(socket.SHUT_WR)
            with self.assertRaises(RuntimeError):
                driver.conversation(parent, answers, expected, dict(prompts=[], final=None), bound, lambda _: None)

    def test_wrong_primitive_types_in_prompt_and_final_are_rejected(self):
        expected = {"outcome": "rejected", "retry_after_micros": 0}
        for serial, delay in ((True, 0), (1.0, 0), (1, False), (1, 0.0)):
            with self.subTest(serial=serial, delay=delay):
                def write(peer, bound, serial=serial, delay=delay):
                    driver.send(peer, {"Prompt": {"serial": serial, "style": "Masked", "text": "Password:"}}, bound)
                    driver.send(peer, {"Finished": {"outcome": "rejected", "retry_after_micros": delay}}, bound)

                self._run_rejected_conversation(write, ["private-sentinel"], expected)

    def test_truncated_or_stale_input_cannot_be_a_refusal_without_a_result(self):
        final = json.dumps({"Finished": None}).encode()
        for payload in (b"\x00\x00", struct.pack("!I", 3) + b"{",
                        struct.pack("!I", driver.WIRE_LIMIT + 1), struct.pack("!I", len(final)) + final):
            with self.subTest(payload=payload):
                self._run_rejected_conversation(lambda peer, _bound, data=payload: peer.sendall(data), [], None)


class PolicyRestorationTests(unittest.TestCase):
    def setUp(self):
        base = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.root = base / ("seeddesk-pam-" + "a" * 32)
        self.root.mkdir()
        self.service = base / "seeddesk-unlock"
        atomic_file.write_bytes(self.service, b"auth include common-auth\naccount include common-account\n")
        self.service.chmod(0o644)
        self.enterContext(mock.patch.object(driver, "SERVICE", self.service))
        self.original = driver.fingerprint(self.service)
        driver.save_record(self.root, "policy.json", dict(allocation="a" * 32, policy=self.original))
        os.link(self.service, driver.backup_path(self.root))

    def test_missing_policy_is_restored_with_the_same_inode_bytes_and_mode(self):
        self.service.chmod(0o666)
        self.service.unlink()
        self.assertTrue(driver.restore(self.root, remove_backup=True))
        self.assertEqual(driver.fingerprint(self.service), self.original)
        self.assertFalse(driver.backup_path(self.root).exists())

    def test_replacement_policy_is_never_overwritten_by_cleanup(self):
        self.service.unlink()
        atomic_file.write_bytes(self.service, b"new independent policy\n")
        replacement = driver.fingerprint(self.service)
        with self.assertRaisesRegex(RuntimeError, "another policy replaced"):
            driver.restore(self.root, remove_backup=True)
        self.assertEqual(driver.fingerprint(self.service), replacement)
        self.assertTrue(driver.backup_path(self.root).exists())

    def test_modified_original_bytes_are_not_accepted_as_restoration(self):
        self.service.write_bytes(b"modified original policy\n")  # atomic-write: exempt the case is an in-place edit of the same inode
        with self.assertRaisesRegex(RuntimeError, "no longer owns"):
            driver.restore(self.root)


_CHILD_CONTROL = r'''
import ctypes, json, sys
sys.path.insert(0, sys.argv[1])
import pam_helper_fixture as driver
assert ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0
try:
    result = driver.attempt([sys.executable, '-c', sys.argv[2], *sys.argv[3:]], ['test-answer'],
                            {'outcome': 'accepted'}, 0, driver.Bound(30), 30)
    print(json.dumps({'result': result}))
except RuntimeError as error:
    print(json.dumps({'refused': str(error)}))
'''
_HELPER_CONTROL = r'''
import json, os, signal, socket, struct, sys
from pathlib import Path
stream = socket.socket(fileno=0)
def send(value):
    data = json.dumps(value).encode()
    stream.sendall(struct.pack('!I', len(data)) + data)
send({'Prompt': {'serial': 1, 'style': 'Masked', 'text': 'Password:'}})
header = stream.recv(4)
size = struct.unpack('!I', header)[0]
while size:
    size -= len(stream.recv(size))
if len(sys.argv) > 1:
    ready, written = os.pipe()
    child = os.fork()
    if child == 0:
        os.close(ready)
        os.setsid()
        stream.close()
        fields = Path('/proc/self/stat').read_text().rsplit(')', 1)[1].split()
        staged = Path(sys.argv[1] + '.partial')
        staged.write_text(json.dumps({'pid': os.getpid(), 'start_ticks': int(fields[19])}))
        staged.replace(sys.argv[1])
        os.write(written, b'R')
        os.close(written)
        signal.pause()
        os._exit(0)
    os.close(written)
    assert os.read(ready, 1) == b'R'
    os.close(ready)
send({'Finished': {'outcome': 'accepted'}})
stream.close()
sys.exit(0 if len(sys.argv) > 1 else 23)
'''


class InstalledDriverCustodyTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(subreaper())
        self.enterContext(descendant_scope())

    def invoke(self, *arguments):
        result = subprocess.run(
            [sys.executable, "-c", _CHILD_CONTROL, str(Path(driver.__file__).parent), _HELPER_CONTROL, *arguments],
            capture_output=True, text=True, timeout=30, check=True,
        )
        return json.loads(result.stdout)

    def test_success_frame_and_eof_cannot_hide_the_helpers_exact_nonzero_exit(self):
        result = self.invoke()
        self.assertIn("exact helper exit disagreed", result["refused"])

    def test_driver_reaps_a_detached_helper_child_before_publishing_retirement(self):
        child_record = self.root / "descendant.json"
        result = self.invoke(str(child_record))["result"]
        self.assertTrue(result["retired"])
        self.assertTrue(result["eof"])
        self.assertEqual(result["exit_code"], 0)
        identity = json.loads(child_record.read_text())
        try:
            remaining = driver.birth(identity["pid"])
        except FileNotFoundError:
            remaining = None
        self.assertNotEqual(remaining, identity["start_ticks"], "detached helper child survived driver retirement")


class AccountDriverBoundaryTests(unittest.TestCase):
    def test_account_executable_is_fingerprinted_only_by_a_stdio_child(self):
        with mock.patch.object(driver.subprocess, 'run', return_value=types.SimpleNamespace(
                stdout='{"uid":1000}')) as run:
            self.assertEqual(driver.account_fingerprint('/account/broker', 1000, driver.Bound(30)),
                             {'uid': 1000})
        argv = run.call_args.args[0]
        options = run.call_args.kwargs
        self.assertEqual(argv[:4], [sys.executable, '-I', '-B', '-c'])
        self.assertEqual(argv[-2:], ['1000', '/account/broker'])
        self.assertTrue(argv[4].startswith(driver._ACCOUNT_STAGE))
        self.assertEqual(options['cwd'], '/')
        self.assertEqual(options['env'], {'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8'})
        self.assertTrue(options['close_fds'])
        self.assertNotIn('pass_fds', options)

    def test_held_account_exec_follows_full_group_uid_gid_and_capability_drop(self):
        events = []
        ids = {'uid': (0, 0, 0), 'gid': (0, 0, 0)}
        account = types.SimpleNamespace(pw_uid=1000, pw_gid=1001, pw_name='fixture')
        def drop(kind, *value):
            events.append(kind)
            ids[kind] = value
        def execute(path, argv):
            self.assertEqual(ids, {'uid': (1000,) * 3, 'gid': (1001,) * 3})
            self.assertEqual(path, '/account/broker')
            self.assertEqual(argv, ['/account/broker', 'helper'])
            events.append('exec')
        fake_os = types.SimpleNamespace(
            geteuid=lambda: 0, initgroups=lambda *_: events.append('groups'),
            setresgid=lambda *v: drop('gid', *v), setresuid=lambda *v: drop('uid', *v),
            getresuid=lambda: ids['uid'], getresgid=lambda: ids['gid'], getpid=lambda: 42,
            O_WRONLY=1, open=lambda *_: 1, dup2=lambda *_: None, close=lambda *_: None,
            execv=execute)
        control = mock.Mock()
        control.recv.return_value = b'R'
        fake_path = mock.Mock()
        fake_path.return_value.read_text.return_value = '42 (fixture) ' + ' '.join(['S'] + ['0'] * 18 + ['321'])
        libc = types.SimpleNamespace(prctl=lambda *_: events.append('prctl') or 0,
                                     capset=lambda *_: events.append('capset') or 0)
        with (mock.patch.dict(sys.modules, {'os': fake_os}),
              mock.patch.object(driver.ctypes, 'CDLL', return_value=libc),
              mock.patch.object(driver.pwd, 'getpwuid', return_value=account),
              mock.patch.object(socket, 'socket', return_value=control) as stream,
              mock.patch('pathlib.Path', fake_path),
              mock.patch.object(sys, 'argv', ['stage', '1000', '/account/broker', 'helper'])):
            exec(compile(driver._HELD_EXEC, '<held account>', 'exec'), {})
        self.assertEqual(events, ['groups', 'prctl', 'gid', 'uid', 'capset', 'prctl', 'exec'])
        stream.assert_called_once_with(fileno=1)
