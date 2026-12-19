"""Host-side unit tests for focused replaceable-package VM modes (everything short of booting a
guest): dispatch, VM config, required artifacts, reporting, and package-route boundary coverage.
"""

from __future__ import annotations

from collections.abc import Callable
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import re
import signal
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import uuid
import zlib

import vm_test
from vm_acceptance import configuration
from vm_acceptance import failure_artifacts
from vm_acceptance import focused_mutator
from vm_acceptance import guest as guest_lifecycle
from vm_acceptance import light_observer
from vm_acceptance import mutator_chat
from vm_acceptance import registry
from vm_acceptance import runner
from vm_acceptance import visual
from vm_acceptance.scenario_graph import VmCase, VmScenarioGraph
import atomic_file
import host_storage
from scenario_test_support import (
    ManualClock,
    read_json as load_json,
    temp_dir,
    write_ppm,
)


# One complete generation: the catalog every launch reads its build identity
# from, and the Mutator this mode exists to accept.
APPLICATION_IDS = ("app-catalog", "app-file-explorer", "app-autostart-control", "mutator")
ARTIFACT_OPTIONS = (
    "--compositor",
    "--controller",
    "--desktop",
    "--renderer",
    "--xwayland",
    "--wayland-probe",
    "--shutdown-probe",
    "--fault-compositor",
    "--fault-controller",
    "--fault-desktop",
    "--fault-renderer",
)


def setUpModule():
    from guest_recipe_fixture import use_noble_recipe
    use_noble_recipe()


class AgentModelIdentityTests(unittest.TestCase):
    def test_access_program_models_keep_distinct_picker_targets(self) -> None:
        self.assertEqual(len(configuration.AGENT_MODELS), len(configuration._OFFERED))
        for model in configuration._OFFERED:
            key = configuration._context_key(model)
            with self.subTest(model=model["key"]):
                self.assertEqual(
                    configuration.AGENT_MODELS[key],
                    (model["backend"], configuration._model_variant(model["key"])),
                )
                if program := model.get("codex_access_program"):
                    self.assertTrue(key.endswith(f"-{program}"))
                    ordinary = {**model, "codex_access_program": None}
                    self.assertNotEqual(key, configuration._context_key(ordinary))

    def test_access_program_follows_reasoning_effort_in_model_identity(self) -> None:
        self.assertEqual(
            configuration._context_key({
                "backend": "codex",
                "provider_id": "shared-model",
                "codex_reasoning_effort": "xhigh",
                "codex_access_program": "daybreakBlue",
            }),
            "codex:shared-model-xhigh-daybreakBlue",
        )


def _settle_caret_with_frames(
    case: unittest.TestCase,
    frames: list[tuple[int, int, int, int] | None],
    action: Callable[[mock.Mock], tuple[Path, tuple[int, int, int, int]]],
) -> tuple[Path, tuple[int, int, int, int], mock.MagicMock]:
    guest = mock.Mock(work=temp_dir(case))
    with (
        mock.patch.object(visual, "caret_bounds", side_effect=frames) as bounds,
        mock.patch.object(visual.time, "sleep"),
    ):
        frame, caret = action(guest)
    return frame, caret, bounds


class InteractionSettlementTests(unittest.TestCase):
    def test_expected_move_rejects_two_stable_pre_input_frames(self) -> None:
        old = (10, 20, 12, 36)
        moved = (44, 20, 46, 36)
        _, caret, bounds = _settle_caret_with_frames(
            self,
            [old, old, moved, moved],
            lambda guest: visual.settle_caret(
                guest,
                "typed",
                interval=0,
                accepts=lambda candidate: candidate[0] > old[0],
            ),
        )

        self.assertEqual(caret, moved)
        self.assertEqual(bounds.call_count, 4)


class ChatSpendWaitTests(unittest.TestCase):
    """Recorded-cost wait must outlast a silent isolated chat host: on a complete-route guest the
    host stopped answering 3.3 s after the priced turn and resumed at 12.1 s, so single-poll waits
    missed the cost sidecar.
    """

    @staticmethod
    def _clock(appears_after: float) -> tuple[mock.Mock, mock.Mock]:
        clock = ManualClock()

        def ssh(_command: str, check: bool = True) -> mock.Mock:
            if clock.now < appears_after:
                return mock.Mock(returncode=1, stdout="")
            return mock.Mock(
                returncode=0,
                stdout=json.dumps(
                    {"schema": 2, "spend": {"claude_usd": 0.01, "codex_usd": {}}}
                ),
            )

        return mock.Mock(monotonic=clock.monotonic, sleep=clock.sleep), mock.Mock(ssh=ssh)

    def test_a_sidecar_written_after_a_silent_host_is_still_read(self) -> None:
        clock, guest = self._clock(appears_after=12.1)
        with mock.patch.object(mutator_chat, "time", clock):
            mutator_chat.require_chat_cost(
                guest,
                "0" * 32,
                claude_usd=0.01,
                codex_usd={},
                what="the fixture chat's turn",
            )

    def test_a_sidecar_that_never_arrives_still_fails(self) -> None:
        clock, guest = self._clock(appears_after=float("inf"))
        with mock.patch.object(mutator_chat, "time", clock):
            with self.assertRaisesRegex(RuntimeError, "recorded no cost at all"):
                mutator_chat.require_chat_cost(
                    guest,
                    "0" * 32,
                    claude_usd=0.01,
                    codex_usd={},
                    what="the fixture chat's turn",
                )

    def test_a_wrong_figure_is_still_refused(self) -> None:
        clock, guest = self._clock(appears_after=0.0)
        with mock.patch.object(mutator_chat, "time", clock):
            with self.assertRaisesRegex(RuntimeError, "instead of claude_usd=0.02"):
                mutator_chat.require_chat_cost(
                    guest,
                    "0" * 32,
                    claude_usd=0.02,
                    codex_usd={},
                    what="the fixture chat's turn",
                )


class CaretSettlementTests(unittest.TestCase):
    def test_expected_left_move_rejects_two_stable_pre_input_frames(self) -> None:
        old = (44, 20, 46, 36)
        moved = (10, 20, 12, 36)
        _, caret, bounds = _settle_caret_with_frames(
            self,
            [old, old, moved, moved],
            lambda guest: visual.settle_caret(
                guest,
                "moved-left",
                interval=0,
                accepts=lambda candidate: candidate[0] < old[0],
            ),
        )

        self.assertEqual(caret, moved)
        self.assertEqual(bounds.call_count, 4)

    def test_expected_column_rejects_two_stable_pre_input_frames(self) -> None:
        """A loaded guest may scan out the old caret twice before processing input."""
        old = (44, 20, 46, 36)
        target = (10, 20, 12, 36)
        frame, caret, bounds = _settle_caret_with_frames(
            self,
            [old, old, None, target],
            lambda guest: visual.settle_message_field(
                guest, "deleted", (20, 36), target[0]
            ),
        )

        self.assertEqual(caret, target)
        self.assertEqual(frame.name, "deleted-3.ppm")
        self.assertEqual(bounds.call_count, 4)


def complete_arguments(directory: Path) -> list[str]:
    arguments: list[str] = []
    for option in ARTIFACT_OPTIONS:
        path = directory / option.lstrip("-")
        atomic_file.write_bytes(path, b"artifact")
        arguments += [option, str(path)]
    for option in ("--application", "--fault-application"):
        for identifier in APPLICATION_IDS:
            path = directory / f"{option.lstrip('-')}-{identifier}"
            atomic_file.write_bytes(path, b"artifact")
            arguments += [option, f"{identifier}={path}"]
    return arguments


def without_application(arguments: list[str], identifier: str) -> list[str]:
    kept: list[str] = []
    index = 0
    while index < len(arguments):
        option = arguments[index]
        if option in ("--application", "--fault-application") and arguments[
            index + 1
        ].startswith(f"{identifier}="):
            index += 2
            continue
        kept.append(option)
        index += 1
    return kept


class ModeRun:

    def __init__(
        self,
        directory: Path,
        mode: str | tuple[str, ...],
        *,
        arguments: list[str] | None = None,
        scenario_error: BaseException | None = None,
        failure_capture_error: Exception | None = None,
        session_error: Exception | None = None,
        attempt_error: Exception | None = None,
        expect_interruption: bool = False,
        vm_case: str | None = None,
        scenario_action: Callable[[object], None] | None = None,
        storage_free_bytes: int = 128 * 1024,
    ) -> None:
        modes = (mode,) if isinstance(mode, str) else mode
        self.artifacts = directory / "artifacts"
        self.observations = directory / "observations"
        self.ran: list[str] = []
        self.guest = mock.Mock()
        if failure_capture_error is not None:
            self.guest.capture_failure.side_effect = failure_capture_error
        self.lease = mock.Mock(
            unsafe=True,
            provisioned=Path("/image.qcow2"),
            key=Path("/key"),
            cache_key="cache-key",
        )
        self.session = mock.Mock()
        self.session.lease.return_value = self.lease
        if session_error is not None:
            self.session.lease.side_effect = session_error

        def establish_session(_modes: tuple[str, ...]) -> object:
            if attempt_error is not None:
                raise attempt_error
            return self.session

        self.session_constructor = mock.Mock(side_effect=establish_session)
        self.guest_constructor = mock.Mock(return_value=self.guest)

        def scenario(name: str):
            def run(guest: object) -> None:
                self.ran.append(name)
                if scenario_action is not None:
                    scenario_action(guest)
                if scenario_error is not None:
                    raise scenario_error

            return run

        scenarios = {
            name: VmScenarioGraph(
                name,
                (VmCase("scenario", scenario(name)),),
            )
            for name in vm_test.VM_MODE_CASES
        }

        # The Test Worker Pool's admission is proven in its own tests; here it
        # only has to be what the guest starts inside, like its port slot.
        self.admissions: list[bool] = []

        @contextlib.contextmanager
        def admitted(*, every_class_waits_for_this: bool = False):
            self.admissions.append(every_class_waits_for_this)
            yield

        @contextlib.contextmanager
        def slot():
            yield 0

        argv = ["vm_test.py"]
        for selected in modes:
            argv += ["--mode", selected]
        if vm_case is not None:
            argv += ["--case", vm_case]
        argv += complete_arguments(directory) if arguments is None else arguments
        out, error = io.StringIO(), io.StringIO()
        # The guest and its ISO are doubles. Exercise the real storage check
        # using their small declared needs and a synthetic small filesystem.
        self.storage_probe = mock.Mock(return_value=mock.Mock(
            f_bavail=storage_free_bytes, f_frsize=1))
        with (
            mock.patch.object(host_storage, "VM_LAYER_BYTES", 64 * 1024),
            mock.patch.object(host_storage, "bookkeeping_needs", return_value=[
                host_storage.Need("fixture scratch", directory, 4096)]),
            mock.patch.object(host_storage.os, "statvfs", self.storage_probe),
            mock.patch.object(vm_test, "VM_MODE_CASES", scenarios),
            mock.patch.object(runner, "ARTIFACTS", self.artifacts),
            mock.patch.object(guest_lifecycle, "OBSERVATION_ROOT", self.observations),
            mock.patch.object(light_observer, "_environment_provenance", return_value={"fixture": True}),
            mock.patch.object(light_observer, "_source_fingerprint", return_value="fixture"),
            mock.patch.object(failure_artifacts, "ARTIFACTS", self.artifacts),
            mock.patch.object(runner, "preflight"),
            mock.patch.object(
                runner, "ProvisionedImageSession", self.session_constructor
            ),
            mock.patch.object(
                runner,
                "run_vm_modes",
                side_effect=(
                    lambda args, modes, session, registry: next(
                        (status for mode in modes
                         if (status := runner.execute_vm_layer(args, mode, session, registry))),
                        0,
                    )
                ),
            ),
            mock.patch.object(runner, "admitted_vm_slot", slot),
            mock.patch.object(runner, "admitted_guest", admitted),
            mock.patch.object(runner, "Guest", self.guest_constructor),
            mock.patch.object(sys, "argv", argv),
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(error),
        ):
            try:
                self.status = vm_test.main()
                self.interrupted = False
            except vm_test.LayerTermination as interruption:
                if not expect_interruption:
                    raise
                self.status = 128 + interruption.signum
                self.interrupted = True
            except KeyboardInterrupt:
                if not expect_interruption:
                    raise
                self.status = 130
                self.interrupted = True
        self.out = out.getvalue()
        self.error = error.getvalue()

    def retained(self) -> list[Path]:
        return sorted(self.artifacts.iterdir())


class ModeDispatchTests(unittest.TestCase):

    def run_mode(self, modes: str | tuple[str, ...], **kwargs) -> ModeRun:
        return ModeRun(temp_dir(self), modes, **kwargs)

    def test_fake_guest_uses_its_small_declared_storage_and_still_refuses_exhaustion(self) -> None:
        for free, expected in ((128 * 1024, 0), (4096, host_storage.HOST_UNAVAILABLE_STATUS)):
            with self.subTest(free=free), tempfile.TemporaryDirectory() as temporary:
                run = ModeRun(Path(temporary), "mutator", storage_free_bytes=free)
                self.assertEqual(run.status, expected, run.error)
                self.assertTrue(run.storage_probe.called)
                self.assertEqual(run.ran, ["mutator"] if expected == 0 else [])
                if expected:
                    run.guest_constructor.assert_not_called()
                    self.assertIn(host_storage.HOST_UNUSABLE_PREFIX, run.error)

    def test_runner_retains_cleanup_notes_and_causes_after_artifact_publication(self) -> None:
        private_local = "/private/frame-local-only"
        root = temp_dir(self)

        def scenario(_guest):
            active = next((root / "artifacts").glob(".*.active"))
            atomic_file.write_text(active / "native.txt", "actual owned native diagnostic\n")
            error = RuntimeError("native lease retirement was incomplete")
            error.add_note(f"owned cleanup evidence: {active}/native.txt")
            raise error from OSError(16, "native cleanup descriptor remained busy")

        run = ModeRun(root, "mutator", scenario_action=scenario)
        retained = run.retained()
        self.assertEqual(run.status, 1)
        self.assertEqual(run.ran, ["mutator"])
        self.assertEqual(len(retained), 1)
        summary = (retained[0] / "failure-summary.txt").read_text()
        detail = (retained[0] / "failure-details.txt").read_text()
        trace = (retained[0] / "causal-trace.jsonl").read_text()
        self.assertEqual((retained[0] / "native.txt").read_text(),
                         "actual owned native diagnostic\n")
        self.assertIn(f"owned cleanup evidence: {retained[0]}/native.txt", run.error)
        self.assertNotIn(".active/native.txt", run.error)
        for text in (summary, detail, run.error):
            self.assertIn("native lease retirement was incomplete", text)
            self.assertIn("Caused by: OSError: [Errno 16]", text)
            self.assertNotIn(private_local, text)
        self.assertNotIn("descriptor remained busy", trace)
        run.guest.stop.assert_called_once_with()

    def test_pre_guest_validation_failure_retains_notes_and_cause(self) -> None:
        failure = RuntimeError("cache setup failed")
        failure.add_note("owned cache cleanup also failed")
        failure.__cause__ = OSError(5, "cache read failed")
        run = self.run_mode("vkms", attempt_error=failure)
        retained = run.retained()
        self.assertEqual(len(retained), 1)
        detail = (retained[0] / "validation-error.txt").read_text()
        self.assertEqual(run.status, 1)
        for text in (detail, run.error):
            self.assertIn("cache setup failed", text)
            self.assertIn("Note: owned cache cleanup also failed", text)
            self.assertIn("Caused by: OSError: [Errno 5]", text)
        run.guest_constructor.assert_not_called()

    def test_diagnostic_observation_survives_successful_rich_artifact_cleanup(self) -> None:
        run = self.run_mode("mutator")
        self.assertEqual(run.status, 0)
        self.assertEqual(run.admissions, [False],
                         "the guest started inside one Test Worker Pool admission, in its own class")
        self.assertEqual(run.retained(), [])
        summaries = list(run.observations.glob("*/observation-summary.json"))
        self.assertEqual(len(summaries), 1)
        self.assertEqual(load_json(summaries[0])["schema"], 1)

    def test_finished_producers_seal_their_actual_outcome_and_preserve_provenance(self) -> None:
        from vm_acceptance import margins
        from diagnostic_lifetime import COMPLETION, RAW, read_json

        def measured(_guest):
            with margins.bounded_wait(margins.MarginKind.CONDITION, 10) as wait:
                wait.matched = True

        for outcome in ("passed", "failed", "cancelled"):
            with self.subTest(outcome=outcome), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                error = {"passed": None, "failed": RuntimeError("scenario failed"),
                         "cancelled": KeyboardInterrupt()}[outcome]
                with mock.patch.object(margins, "MARGIN_ROOT", directory / "margins"):
                    run = ModeRun(directory, "desktop", scenario_action=measured,
                                  scenario_error=error, expect_interruption=outcome == "cancelled")
                seals = list(run.observations.glob("*/" + COMPLETION))
                self.assertEqual(len(seals), 1)
                seal = read_json(seals[0])
                self.assertEqual(seal["contract"], "terminal_raw_trace_v2")
                self.assertEqual(seal["outcome"], outcome)
                self.assertFalse(seal["recovered"])
                self.assertEqual(set(seal["evidence"]),
                                 {RAW, "observation-summary.json", "observation-provenance.json"})
                provenance = read_json(seals[0].parent / "observation-provenance.json")
                self.assertEqual(provenance["source_fingerprint"], "fixture")
                self.assertEqual(len(run.retained()), 0 if outcome == "passed" else 1)
                run.guest.stop.assert_called_once_with()
                run.lease.close.assert_called_once()

    def test_the_focused_mutator_mode_runs_the_mutator_scenario(self) -> None:
        run = self.run_mode("mutator")

        self.assertEqual((run.status, run.ran), (0, ["mutator"]))
        self.assertIn("focused mutator VM layer passed", run.out)
        self.assertEqual(run.error, "")
        run.guest.start.assert_called_once_with()
        run.guest.stop.assert_called_once_with()
        run.guest.capture_failure.assert_not_called()
        self.assertEqual(
            run.guest.method_calls,
            [
                mock.call.start(),
                mock.call.stop(),
                mock.call.write_transport_metrics(),
            ],
        )

    def test_the_focused_desktop_mode_runs_the_desktop_scenario(self) -> None:
        run = self.run_mode("desktop")

        self.assertEqual((run.status, run.ran), (0, ["desktop"]))
        self.assertIn("focused desktop VM layer passed", run.out)
        self.assertEqual(run.error, "")

    def test_one_diagnostic_case_runs_with_focused_standing(self) -> None:
        run = self.run_mode("desktop", vm_case="scenario")

        self.assertEqual((run.status, run.ran), (0, ["desktop"]))
        self.assertIn(
            "focused desktop VM diagnostic case scenario passed", run.out
        )

    def test_a_multi_mode_attempt_cannot_select_a_case(self) -> None:
        with self.assertRaises(SystemExit) as multiple:
            self.run_mode(("desktop", "full"), vm_case="scenario")
        self.assertEqual(multiple.exception.code, 2)

    def test_an_unknown_case_is_rejected_before_a_guest_is_created(self) -> None:
        with self.assertRaises(SystemExit) as refused:
            self.run_mode("desktop", vm_case="unknown")

        self.assertEqual(refused.exception.code, 2)

    def test_every_hand_driven_mode_keeps_focused_standing(self) -> None:
        for mode in ("vkms", "full"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                run = ModeRun(Path(directory), mode)

                self.assertEqual((run.status, run.ran), (0, [mode]))
                self.assertIn(f"focused {mode} VM layer passed", run.out)

    def test_one_attempt_hands_one_live_session_to_every_mode_it_names(self) -> None:
        modes = tuple(vm_test.VM_MODE_CASES)
        run = self.run_mode(modes)

        self.assertEqual(run.status, 0)
        self.assertEqual(run.ran, list(modes))
        run.session_constructor.assert_called_once_with(modes)
        self.assertEqual(
            [call.args[0] for call in run.session.lease.call_args_list],
            list(modes),
        )
        self.assertEqual(
            len({call.args[1] for call in run.guest_constructor.call_args_list}),
            len(modes),
            "every mode gets a distinct work directory and therefore a fresh overlay",
        )
        run.session.close.assert_called_once_with()

    def test_a_lost_validation_session_starts_no_guest(self) -> None:
        run = self.run_mode(
            "mutator",
            session_error=RuntimeError("validation session was lost"),
        )
        retained = run.retained()
        self.assertEqual(len(retained), 1)
        self.assertTrue((retained[0] / "causal-trace.jsonl").is_file())

        self.assertEqual(run.status, 1)
        self.assertIn("validation session was lost", run.error)
        run.guest_constructor.assert_not_called()
        run.session.close.assert_called_once_with()

    def test_a_failed_full_validation_retains_attempt_evidence(self) -> None:
        run = self.run_mode("vkms", attempt_error=RuntimeError("cache checksum differs"))
        retained = run.retained()
        self.assertEqual(len(retained), 1)
        self.assertEqual(
            (retained[0] / "validation-error.txt").read_text(encoding="utf-8"),
            "cache checksum differs\n",
        )

        self.assertEqual(run.status, 1)
        self.assertIn("artifacts retained at", run.error)
        run.guest_constructor.assert_not_called()

    def test_interruption_stops_the_guest_and_releases_the_layer_lease(self) -> None:
        run = self.run_mode(
            "mutator",
            scenario_error=KeyboardInterrupt(),
            expect_interruption=True,
        )
        retained = run.retained()
        self.assertEqual(len(retained), 1)
        summary = (retained[0] / "failure-summary.txt").read_text(encoding="utf-8")

        self.assertTrue(run.interrupted)
        self.assertIn("cancellation/cancelled", summary)
        self.assertIn("causal trace:", run.error)
        run.guest.capture_failure.assert_not_called()
        run.guest.stop.assert_called_once_with()
        run.lease.close.assert_called_once_with()
        run.session.close.assert_called_once_with()

    def test_holder_termination_stops_the_guest_without_delaying_for_evidence(self) -> None:
        run = self.run_mode(
            "desktop",
            scenario_error=vm_test.LayerTermination(signal.SIGTERM),
            expect_interruption=True,
        )

        self.assertEqual(run.status, 128 + signal.SIGTERM)
        run.guest.capture_failure.assert_not_called()
        run.guest.stop.assert_called_once_with()
        run.lease.close.assert_called_once_with()
        run.session.close.assert_called_once_with()

    def test_the_attempt_reaps_each_layer_worker_before_it_can_finish(self) -> None:
        real_fork = os.fork
        children: list[int] = []

        def fork() -> int:
            pid = real_fork()
            if pid > 0:
                children.append(pid)
            return pid

        with (
            mock.patch.object(os, "fork", side_effect=fork),
            mock.patch.object(runner, "execute_vm_layer", return_value=0),
        ):
            status = runner.mode_scheduler.run_modes(
                ("vkms",),
                lambda mode: vm_test.spawn_vm_layer(mock.Mock(), mode, mock.Mock()),
                workers=1,
            )

        self.assertEqual(status, 0)
        self.assertEqual(len(children), 1)
        with self.assertRaises(ChildProcessError):
            os.waitpid(children[0], os.WNOHANG)

    def test_a_mode_nobody_declared_never_reaches_a_guest(self) -> None:
        with self.assertRaises(SystemExit) as refused:
            self.run_mode("draft")

        self.assertEqual(refused.exception.code, 2)

    def test_every_declared_mode_has_one_scenario_graph(self) -> None:
        self.assertEqual(
            set(vm_test.VM_MODE_CASES), {"vkms", "full", "desktop", "mutator"}
        )
        self.assertTrue(
            all(
                graph.mode == mode
                for mode, graph in vm_test.VM_MODE_CASES.items()
            )
        )
        self.assertEqual(
            set(vm_test.REQUIRED_VM_APPLICATIONS),
            set(vm_test.VM_MODE_CASES),
            "a mode that never says which applications its guest needs cannot"
            " be started at all, so the two tables are declared together",
        )

    def test_shortcut_observation_preserves_aliases_and_ordinary_source_admission(self) -> None:
        from vm_acceptance import application_shortcuts, portals
        from vm_acceptance import shortcut_experiments
        from vm_acceptance.scenario_boundary import require_ordinary_scenario

        self.assertEqual(registry._derive_scenario_helper_registry(),
                         vm_test.SCENARIO_HELPER_REGISTRY)
        approval = application_shortcuts.approve_shortcut
        events = shortcut_experiments._events
        await_client = shortcut_experiments.await_portal_client
        before = require_ordinary_scenario(approval)
        with light_observer.observe_scenario_phases("desktop"):
            self.assertIs(application_shortcuts.approve_shortcut.__wrapped__, approval)
            self.assertIs(shortcut_experiments._events.__wrapped__, events)
            self.assertIs(shortcut_experiments.await_portal_client, portals.await_portal_client)
            self.assertIs(shortcut_experiments.await_portal_client.__wrapped__, await_client)
            self.assertEqual(require_ordinary_scenario(application_shortcuts.approve_shortcut),
                             before)
        self.assertIs(application_shortcuts.approve_shortcut, approval)
        self.assertIs(shortcut_experiments._events, events)
        self.assertIs(shortcut_experiments.await_portal_client, await_client)

    def test_a_failing_layer_captures_its_evidence_before_it_stops_the_guest(self) -> None:
        run = self.run_mode("mutator", scenario_error=RuntimeError("no window"))

        self.assertEqual(run.status, 1)
        self.assertIn("focused mutator VM layer failed: no window", run.error)
        self.assertEqual(
            run.guest.method_calls,
            [
                mock.call.start(),
                mock.call.capture_failure(),
                mock.call.stop(),
            ],
        )
        run.guest.stop.assert_called_once_with()
        run.lease.close.assert_called_once_with()
        run.session.close.assert_called_once_with()

    def test_a_mode_timeout_stops_the_guest_and_releases_the_session(self) -> None:
        run = self.run_mode(
            "desktop",
            scenario_error=subprocess.TimeoutExpired(["guest-check"], 30),
        )

        self.assertEqual(run.status, 1)
        self.assertIn("timed out", run.error)
        run.guest.stop.assert_called_once_with()
        run.lease.close.assert_called_once_with()
        run.session.close.assert_called_once_with()

    def test_failed_evidence_collection_cannot_leave_the_guest_running(self) -> None:
        run = self.run_mode(
            "desktop",
            scenario_error=RuntimeError("scenario failed"),
            failure_capture_error=RuntimeError("evidence failed"),
        )

        self.assertEqual(run.status, 1)
        self.assertIn("scenario failed", run.error)
        run.guest.capture_failure.assert_called_once_with()
        run.guest.stop.assert_called_once_with()
        run.lease.close.assert_called_once_with()

    def test_a_passing_focused_run_keeps_no_artifacts(self) -> None:
        run = self.run_mode("mutator")

        self.assertEqual(run.retained(), [])

    def test_an_observed_scenario_nests_fixed_call_sites_without_arguments(self) -> None:
        calls: list[str] = []
        sensitive = "/private/person/window-title-and-target"

        def inner(_guest: object, value: str) -> None:
            vm_test.SYSTEM_CLOCK.sleep(0)
            calls.append(value)

        def outer(guest: object) -> None:
            calls.append("outer")
            focused_mutator.verify_observed_inner(guest, sensitive + "-first")
            focused_mutator.verify_observed_inner(guest, sensitive + "-second")
            raise RuntimeError("observation probe failed")

        inner.__module__ = focused_mutator.__name__
        outer.__module__ = focused_mutator.__name__

        with (
            mock.patch.object(
                focused_mutator, "verify_observed_inner", inner, create=True
            ),
            mock.patch.object(
                focused_mutator, "verify_observed_outer", outer, create=True
            ),
            mock.patch.dict(
                registry.SCENARIO_HELPER_REGISTRY,
                {
                    "verify_observed_inner": inner,
                    "verify_observed_outer": outer,
                },
                clear=True,
            ),
            mock.patch.object(
                registry, "PROFILED_MODULES", (focused_mutator,)
            ),
            tempfile.TemporaryDirectory() as directory,
        ):
            run = ModeRun(
                Path(directory),
                "mutator",
                scenario_action=lambda guest: focused_mutator.verify_observed_outer(
                    guest
                ),
            )
            self.assertIs(focused_mutator.verify_observed_inner, inner)
            self.assertIs(focused_mutator.verify_observed_outer, outer)
            retained = run.retained()
            self.assertEqual(len(retained), 1)
            action_trace = (retained[0] / "causal-trace.jsonl").read_text(
                encoding="utf-8"
            )
            failure_summary = (retained[0] / "failure-summary.txt").read_text(
                encoding="utf-8"
            )
            (recorded,) = run.observations.glob("*/vm-observations.jsonl")
            observed = recorded.read_text(encoding="utf-8")

        self.assertEqual(run.status, 1)
        self.assertEqual(
            calls,
            ["outer", sensitive + "-first", sensitive + "-second"],
        )
        spans = [json.loads(line) for line in observed.splitlines()]
        phase_spans = [
            span for span in spans if span.get("span_kind") == "scenario_phase"
        ]
        outer_span = next(
            span
            for span in phase_spans
            if span["purpose_id"] == "verify_observed_outer"
        )
        inner_spans = [
            span
            for span in phase_spans
            if span["purpose_id"] == "verify_observed_inner"
        ]
        self.assertEqual(
            [(span["label"], span["status"]) for span in inner_spans],
            [
                ("mutator: phase verify_observed_inner", "passed"),
                ("mutator: phase verify_observed_inner", "passed"),
            ],
        )
        self.assertEqual(outer_span["status"], "failed")
        self.assertTrue(all(span["parent"] == outer_span["id"] for span in inner_spans))
        self.assertTrue(
            all(span["depth"] == outer_span["depth"] + 1 for span in inner_spans)
        )
        self.assertEqual(len({span["call_site_id"] for span in inner_spans}), 2)
        self.assertTrue(
            all(
                re.fullmatch(
                    r"[A-Za-z_][A-Za-z0-9_.-]*\.verify_observed_inner\.call_[1-9][0-9]*",
                    span["call_site_id"],
                )
                for span in inner_spans
            )
        )
        self.assertTrue(all(span["content_free"] for span in phase_spans))
        sleep_spans = [
            span
            for span in spans
            if span.get("control_category") == "sleep_deadline"
        ]
        self.assertEqual(
            [
                (span["control_purpose"], span["control_outcome"])
                for span in sleep_spans
            ],
            [("inner", "elapsed"), ("inner", "elapsed")],
        )
        self.assertNotIn(sensitive, observed)
        self.assertNotIn(sensitive, action_trace)
        self.assertNotIn(sensitive, failure_summary)
        traced_inner_sites = {
            json.loads(line)["call_site_id"]
            for line in action_trace.splitlines()[1:]
            if json.loads(line).get("helper_id") == "verify_observed_inner"
        }
        self.assertEqual(
            traced_inner_sites,
            {span["call_site_id"] for span in inner_spans},
            "the light observer and the ordinary action ledger share fixed call-site identities",
        )

    def test_a_failing_focused_run_retains_its_artifacts_under_its_own_name(
        self,
    ) -> None:
        run = self.run_mode("mutator", scenario_error=RuntimeError("no window"))
        retained = run.retained()

        self.assertEqual(run.status, 1)
        # Durable phase progress is the only ordinary output; it names the
        # error's type, never its message.
        self.assertEqual(
            [line for line in run.out.splitlines() if not line.startswith("VM progress ")],
            [],
        )
        self.assertNotIn("no window", run.out)
        self.assertIn("focused mutator VM layer failed: no window", run.error)
        self.assertIn("causal trace:", run.error)
        self.assertIn("artifacts retained at", run.error)
        self.assertEqual(len(retained), 1)
        self.assertTrue(retained[0].name.startswith("mutator-"))
        self.assertTrue((retained[0] / "causal-trace.jsonl").is_file())
        self.assertTrue((retained[0] / "failure-summary.txt").is_file())
        self.assertIn(str(retained[0]), run.error)
        run.guest.capture_failure.assert_called_once_with()

    def test_failures_survive_newer_failures_and_success(
        self,
    ) -> None:
        root = temp_dir(self)
        first = ModeRun(root, "mutator", scenario_error=RuntimeError("first failure"))
        first_path = first.retained()[0]

        second = ModeRun(root, "mutator", scenario_error=RuntimeError("second failure"))
        retained = second.retained()
        self.assertEqual(len(retained), 2)
        self.assertTrue(first_path.exists())
        self.assertIn("second failure", second.error)

        passed = ModeRun(root, "mutator")
        self.assertEqual(passed.status, 0)
        self.assertEqual(set(passed.retained()), set(retained))

    def test_failure_frame_compaction_is_lossless_and_ignores_active_names(
        self,
    ) -> None:
        artifacts = temp_dir(self) / "artifacts"
        artifacts.mkdir()
        active = artifacts / ".mutator-live.active"
        active.mkdir()
        retained = artifacts / f"mutator-{uuid.uuid4()}"
        retained.mkdir()
        width, height = 64, 32
        fill = (24, 31, 37)
        pixels = bytes(fill) * width * height
        source = write_ppm(retained / "failure-display0.ppm", width, height, fill=fill)

        replacements, errors = vm_test.compact_vm_failure_frames(retained)

        self.assertEqual(errors, [])
        self.assertEqual(
            replacements,
            {Path("failure-display0.ppm"): Path("failure-display0.png")},
        )
        self.assertFalse(source.exists())
        png = (retained / "failure-display0.png").read_bytes()
        self.assertEqual(png[:8], b"\x89PNG\r\n\x1a\n")
        offset = 8
        chunks: dict[bytes, bytes] = {}
        while offset < len(png):
            length = struct.unpack(">I", png[offset : offset + 4])[0]
            kind = png[offset + 4 : offset + 8]
            chunks[kind] = png[offset + 8 : offset + 8 + length]
            offset += 12 + length
        decoded = zlib.decompress(chunks[b"IDAT"])
        self.assertEqual(
            decoded,
            b"".join(
                b"\0" + pixels[row * width * 3 : (row + 1) * width * 3]
                for row in range(height)
            ),
        )

        with mock.patch.object(failure_artifacts, "ARTIFACTS", artifacts):
            self.assertEqual(
                vm_test.prune_vm_failure_artifacts("mutator", keep=None), 0
            )
        self.assertTrue(active.exists(), "an unpublished active run is never swept")

    def test_active_artifact_janitor_requires_the_exact_released_run_lease(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as directory:
            artifacts = Path(directory) / "artifacts"
            artifacts.mkdir()
            legacy = artifacts / f".mutator-{uuid.uuid4()}.active"
            legacy.mkdir()
            atomic_file.write_bytes(legacy / "large-old-overlay", b"legacy")

            with mock.patch.object(failure_artifacts, "ARTIFACTS", artifacts):
                run = vm_test.new_vm_artifact_directory("mutator")
                atomic_file.write_bytes(run.active / "guest.qcow2", b"active")
                atomic_file.write_bytes(run.active / "causal-progress.jsonl", b"last known action\n")

                first = vm_test.prune_orphaned_vm_active_artifacts()
                self.assertEqual(
                    (first.removed, first.active, first.legacy_without_lease),
                    (0, 1, 1),
                )
                self.assertEqual(first.errors, ())
                self.assertTrue(run.active.exists())
                self.assertTrue(legacy.exists())

                # A forked helper shares the open file description. Closing
                # the harness descriptor must not explicitly unlock that
                # helper's copy while it can still use the run directory.
                inherited_descriptor = os.dup(run.descriptor)
                run.close()
                second = vm_test.prune_orphaned_vm_active_artifacts()
                self.assertEqual(
                    (second.removed, second.active, second.legacy_without_lease),
                    (0, 1, 1),
                )
                self.assertTrue(run.active.exists())

                # This is the kernel transition the last descendant of a
                # crashed process performs. No PID or timestamp participates.
                os.close(inherited_descriptor)
                third = vm_test.prune_orphaned_vm_active_artifacts()

            self.assertEqual(
                (third.removed, third.active, third.legacy_without_lease),
                (1, 0, 1),
            )
            self.assertEqual(third.errors, ())
            self.assertFalse(run.active.exists())
            self.assertFalse(run.path.exists())
            self.assertEqual((run.retained / "causal-progress.jsonl").read_bytes(), b"last known action\n")
            self.assertIn("unfinished evidence", (run.retained / "failure-summary.txt").read_text())
            self.assertFalse((run.retained / "guest.qcow2").exists())
            self.assertTrue(
                legacy.exists(),
                "a pre-lease directory is preserved because it may belong to an older live run",
            )

    def test_active_artifact_janitor_refuses_a_redirected_store(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            outside = root / "outside"
            outside.mkdir()
            active = outside / f".mutator-{uuid.uuid4()}.active"
            active.mkdir()
            artifacts = root / "artifacts"
            artifacts.symlink_to(outside, target_is_directory=True)

            with mock.patch.object(failure_artifacts, "ARTIFACTS", artifacts):
                with self.assertRaisesRegex(RuntimeError, "not a real directory"):
                    vm_test.prune_orphaned_vm_active_artifacts()
            self.assertTrue(active.exists())

    def test_a_partial_artifact_medium_retires_independently_of_its_iso(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            source = work / "artifact-source"
            source.mkdir()
            binary = b"candidate bytes"
            atomic_file.write_bytes(source / "seeddesk", binary)
            partial = work / ".artifacts.iso.partial"
            atomic_file.write_bytes(partial, b"completed image of the medium")

            self.assertTrue(vm_test.retire_bulky_vm_run_inputs(work))
            self.assertFalse(source.exists())
            note = (work / "retired-run-inputs.txt").read_text()
            self.assertIn(f"{hashlib.sha256(binary).hexdigest()}  {len(binary)}  seeddesk", note)
            source.mkdir()
            atomic_file.write_bytes(source / "seeddesk", binary)
            partial.replace(work / "artifacts.iso")
            self.assertTrue(vm_test.retire_bulky_vm_run_inputs(work))
            self.assertFalse(source.exists())
            self.assertFalse((work / "artifacts.iso").exists())
            note = (work / "retired-run-inputs.txt").read_text()
            self.assertIn(
                f"artifacts.iso ({len(b'completed image of the medium')} bytes)", note
            )
            self.assertIn(
                f"{hashlib.sha256(binary).hexdigest()}  {len(binary)}  seeddesk", note
            )

    def test_a_stopped_run_keeps_its_evidence_without_the_unopenable_overlay(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            overlay = b"unusable overlay"
            atomic_file.write_bytes(work / "guest.qcow2", overlay)
            atomic_file.write_bytes(work / "serial.log", b"evidence\n")

            self.assertTrue(vm_test.retire_bulky_vm_run_inputs(work))
            self.assertFalse((work / "guest.qcow2").exists())
            self.assertEqual((work / "serial.log").read_bytes(), b"evidence\n")
            note = (work / "retired-run-inputs.txt").read_text()
            self.assertIn(f"guest.qcow2 ({len(overlay)} bytes)", note)
            # The dead end this replaces: a reader hunting for a guest
            # filesystem needs the reason and the reproduction, not the file.
            self.assertIn("seeddesk-vm-cache-session", note)
            self.assertIn("make test-vm VM_MODE=", note)

            (work / "retired-run-inputs.txt").unlink()
            self.assertFalse(vm_test.retire_bulky_vm_run_inputs(work))
            self.assertFalse((work / "retired-run-inputs.txt").exists())

    def test_publication_retires_the_rebuilt_inputs_of_the_run_it_publishes(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as directory:
            artifacts = Path(directory) / "artifacts"
            artifacts.mkdir()
            with mock.patch.object(failure_artifacts, "ARTIFACTS", artifacts):
                run = vm_test.new_vm_artifact_directory("mutator")
                source = run.active / "artifact-source"
                source.mkdir()
                atomic_file.write_bytes(source / "seeddesk", b"candidate bytes")
                atomic_file.write_bytes(run.active / "artifacts.iso", b"completed image")
                atomic_file.write_bytes(run.active / "guest.qcow2", b"unusable overlay")
                atomic_file.write_bytes(run.active / "serial.log", b"evidence\n")

                published, _ = vm_test.publish_vm_failure_artifacts(
                    "mutator", run.active, run.retained
                )
                run.close()

            self.assertEqual(published, run.retained)
            self.assertFalse((published / "guest.qcow2").exists())
            self.assertFalse((published / "artifacts.iso").exists())
            self.assertFalse((published / "artifact-source").exists())
            self.assertEqual((published / "serial.log").read_bytes(), b"evidence\n")
            self.assertFalse((published / "artifact-janitor-errors.txt").exists())
            self.assertIn(
                "  15  seeddesk", (published / "retired-run-inputs.txt").read_text()
            )


class ModeVmConfigurationTests(unittest.TestCase):

    def test_the_focused_mutator_mode_boots_the_graphics_guest(self) -> None:
        self.assertEqual(
            vm_test.graphics_arguments("mutator"), vm_test.graphics_arguments("full")
        )
        self.assertIn(
            "virtio-gpu-pci,id=display0", vm_test.graphics_arguments("mutator")
        )
        self.assertNotEqual(
            vm_test.graphics_arguments("mutator"), vm_test.graphics_arguments("vkms")
        )
        self.assertEqual(
            vm_test.graphics_arguments("desktop"),
            vm_test.graphics_arguments("full"),
        )
        self.assertEqual(
            vm_test.GRAPHICS_VM_MODES, ("full", "desktop", "mutator")
        )

    def test_the_focused_mutator_mode_needs_no_virtual_display_driver(self) -> None:
        for medium in ("share", "share-copied"):
            with self.subTest(medium=medium):
                setup = vm_test.runtime_setup_command(
                    "mutator", "cache-key", ("app-catalog", "app-file-explorer", "mutator"), medium=medium
                )

                self.assertNotIn("modprobe vkms", setup)
                # A shared medium binds each file where it stands; a copied one installs it.
                if medium == "share":
                    start = setup.index("for name in ") + len("for name in ")
                    bound = setup[start:setup.index("; do", start)].split()
                    installed = bound.__contains__
                else:
                    installed = lambda name: f"/opt/seeddesk/{name};" in setup
                for name in ("seeddesk-app-file-explorer", "seeddesk-mutator", "seeddesk-mutator-fault"):
                    self.assertTrue(installed(name), name)
                self.assertIn("fake-codex", setup)
                self.assertIn(vm_test.CACHE_MARKER, setup)


class RequiredArtifactTests(unittest.TestCase):
    """A focused run demands exactly the artifact set every other mode does."""

    def refuse(self, directory: Path, arguments: list[str]) -> str:
        with self.assertRaises(RuntimeError) as refused:
            ModeRun(directory, "mutator", arguments=arguments)
        return str(refused.exception)

    def refuse_without(self, application_id: str) -> str:
        root = temp_dir(self)
        arguments = without_application(complete_arguments(root), application_id)
        return self.refuse(root, arguments)

    def test_a_missing_build_output_stops_the_run_before_it_boots(self) -> None:
        root = temp_dir(self)
        arguments = complete_arguments(root)
        arguments[arguments.index("--fault-desktop") + 1] = str(root / "never-built")
        self.assertIn("required test artifact", self.refuse(root, arguments))

    def test_a_generation_without_its_app_catalog_is_refused(self) -> None:
        self.assertIn(
            "no app-catalog application artifact",
            self.refuse_without("app-catalog"),
        )

    def test_a_bundle_without_the_mutator_itself_is_refused_before_it_boots(
        self,
    ) -> None:
        """Pre-boot check for the target app: without it, the scenario runs until Super+A opens no
        window and misreports a missing bundle entry as a Mutator startup failure.
        """
        self.assertIn(
            "no mutator application artifact",
            self.refuse_without("mutator"),
        )

    def test_a_bundle_without_file_explorer_is_refused_before_it_boots(self) -> None:
        """The worktree-path check must launch the repository-native app."""
        self.assertIn(
            "no app-file-explorer application artifact",
            self.refuse_without("app-file-explorer"),
        )

    def test_each_mode_requires_only_the_apps_it_exercises(self) -> None:
        """A layer that is not about the Mutator must not start demanding it."""

        self.assertEqual(
            vm_test.REQUIRED_VM_APPLICATIONS,
            {
                "vkms": ("app-catalog",),
                "full": ("app-catalog",),
                "desktop": ("app-catalog",),
                "mutator": ("app-catalog", "app-file-explorer", "mutator"),
            },
        )
        for mode in ("vkms", "full", "desktop"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                arguments = without_application(
                    complete_arguments(Path(directory)), "mutator"
                )
                run = ModeRun(Path(directory), mode, arguments=arguments)

                self.assertEqual((run.status, run.ran), (0, [mode]))

    def test_normal_and_fault_application_sets_must_match(self) -> None:
        root = temp_dir(self)
        arguments = without_application(complete_arguments(root), "mutator")
        arguments += ["--application", f"mutator={root / 'application-mutator'}"]
        self.assertIn(
            "normal and fault VM application artifact sets differ",
            self.refuse(root, arguments),
        )

    def test_one_application_may_only_be_supplied_once(self) -> None:
        root = temp_dir(self)
        arguments = complete_arguments(root)
        arguments += ["--application", f"mutator={root / 'application-mutator'}"]
        self.assertIn("duplicate generation application ID", self.refuse(root, arguments))


class MutatorTurnParsingTests(unittest.TestCase):

    def test_a_turn_another_case_finished_earlier_is_not_this_sends_turn(self) -> None:
        from vm_acceptance.mutator_ui import first_codex_turn_records_since as since

        earlier_case = (
            "mutator_stream_delta bytes=15 chat=2 backend=codex\n"
            "mutator_stream_delta bytes=15 chat=2 backend=codex\n"
            "mutator_turn_completed turn=1 chat=2 backend=codex\n"
        )
        self.assertEqual(since(earlier_case, earlier_case, 2), (0, 0))
        held = earlier_case + "mutator_stream_delta bytes=15 chat=2 backend=codex\n"
        self.assertEqual(since(earlier_case, held, 2), (1, 0))
        finished = held + (
            "mutator_stream_delta bytes=15 chat=2 backend=codex\n"
            "mutator_turn_completed turn=1 chat=2 backend=codex\n"
        )
        self.assertEqual(since(earlier_case, finished, 2), (2, 1))
        other_chat = held + (
            "mutator_stream_delta bytes=15 chat=21 backend=codex\n"
            "mutator_turn_completed turn=1 chat=21 backend=codex\n"
            "mutator_turn_completed turn=11 chat=2 backend=codex\n"
        )
        self.assertEqual(since(earlier_case, other_chat, 2), (1, 0))

    def test_the_provider_is_looked_up_only_once_its_app_server_answered(self) -> None:
        from vm_acceptance.mutator_ui import (
            first_codex_provider_answered_since as answered,
        )

        earlier_case = (
            "mutator_chat_ready chat=2 backend=codex\n"
            "mutator_turn_completed turn=1 chat=2 backend=codex\n"
        )
        spawned = earlier_case + (
            "mutator_chat_prepared_sent chat=abc messages=1 chats=1\n"
            "mutator_agent_process_started chat=abc elapsed_ms=218\n"
        )
        self.assertFalse(answered(earlier_case, spawned, 2))
        self.assertFalse(
            answered(earlier_case, spawned + "mutator_chat_ready chat=12 backend=codex\n", 2)
        )
        self.assertFalse(
            answered(earlier_case, spawned + "mutator_chat_ready chat=2 backend=claude\n", 2)
        )
        self.assertTrue(
            answered(earlier_case, spawned + "mutator_chat_ready chat=2 backend=codex\n", 2)
        )
