"""Repeating one declared VM case from a snapshot of its prerequisites."""

from __future__ import annotations

import json
from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import unittest
from unittest import mock

from vm_acceptance.observation_epoch import ObservationEpoch
from vm_acceptance.operation import ObservationAuthority

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/vm"))

from scenario_test_support import (  # noqa: E402
    ManualClock,
    read_json,
    ssh_result,
    temp_dir,
)
from scripted_guest import ScriptedClock  # noqa: E402
from vm_acceptance import guest as guest_module
from vm_acceptance import repetition as repetition_module  # noqa: E402
from vm_acceptance.guest import Guest  # noqa: E402
from vm_acceptance.margins import (  # noqa: E402
    MarginKind,
    MarginLedger,
    bounded_wait,
    recording_margins,
    rolled_up,
)
from vm_acceptance.registry import VM_SCENARIO_GRAPHS  # noqa: E402
from vm_acceptance.repetition import (  # noqa: E402
    FAILED,
    INVALID,
    MACHINE_PROFILES,
    NOT_RUN,
    PASSED,
    GuestFingerprint,
    GuestSnapshot,
    MachineProfile,
    RepetitionJitter,
    RestoreFailure,
    apply_machine_profile,
    cpu_list,
    derived_seed,
    execute_repetitions,
    injecting_jitter,
    jitter_seconds,
    machine_profile,
    repetition_request,
)
from vm_acceptance.scenario_graph import (  # noqa: E402
    VM_FIXTURE_VALIDITY,
    VmCase,
    VmFixture,
    VmFixtureValidity,
    VmRepetition,
    VmScenarioGraph,
)
import atomic_file


class FakeQmpSession:
    def __init__(self) -> None:
        self.timeout = 10.0
        self.extended: list[float] = []

    class _Extended:
        def __init__(self, session, seconds):
            self.session, self.seconds = session, seconds

        def __enter__(self):
            self.session.extended.append(self.seconds)
            return None

        def __exit__(self, *_error):
            return False

    def extended_timeout(self, seconds):
        return self._Extended(self, seconds)


class FakeProcess:
    """A real host process, so CPU capacity is applied to real threads."""

    def __init__(self) -> None:
        self._child = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(120)"]
        )
        self.pid = self._child.pid
        self.exited: int | None = None

    def poll(self):
        return self.exited

    def close(self) -> None:
        if self._child.poll() is None:
            self._child.kill()
        self._child.wait()


class FakeGuest:
    """The exact Guest surface the repetition driver reaches, and no more."""

    def __init__(self, *, monitor=None) -> None:
        self.process = FakeProcess()
        self.qmp_session = FakeQmpSession()
        self.events: list[str] = []
        self.attached = True
        self.held_keys: set[str] = set()
        self.pointer_button_mask: int | None = None
        self.relative_pointer_expected = (0, 0)
        self.observed_desktop = 0
        self.captured: list[Path] = []
        self._monitor = monitor or (lambda command: "")
        self.uptime = 100.0
        self.boot = "boot-a"
        self.main_pid = "700"
        self.state = "active"
        self.activated = "1234"
        self.start_ticks = "99"
        self.marker = None
        self.saved_marker = None
        self.runstate = "running"
        self._qemu_incarnation = 1
        self._snapshot_pause = None
        self.qmp_calls: list[str] = []
        self.observation_authority = ObservationAuthority()
        self.observations = ObservationEpoch(self.observation_authority)
        self.observations.publish()

    def detach_host_transports(self) -> None:
        self.events.append("detach")
        self.attached = False
        self.observation_authority.invalidate()
        self.observations.retire()

    def attach_host_transports(self, *, publish=True) -> None:
        self.events.append("attach")
        self.attached = True
        # The real guest starts a fresh input follower on every attach, and
        # its relative-movement count starts again from zero with it.
        self.relative_pointer_expected = (0, 0)
        self.observations = ObservationEpoch(self.observation_authority)
        if publish:
            self.publish_observations()

    def publish_observations(self):
        self.observations.publish()

    def snapshot_state(self, nonce, manifest, challenge, *, write=False):
        if write:
            self.marker = {"snapshot": nonce, "manifest": manifest, "challenge": challenge}
        return {"identity": [self.boot, self.state, self.main_pid, self.start_ticks, self.activated],
                "uptime_before_ns": round(self.uptime * 1e9), "uptime_after_ns": round(self.uptime * 1e9),
                "realtime_ns": 1_000_000_000, "marker": self.marker}

    def _snapshot_stopped_state(self, permitted):
        return Guest._snapshot_stopped_state(self, permitted)

    def pause_for_snapshot(self, *, allow_prelaunch=False):
        return Guest.pause_for_snapshot(self, allow_prelaunch=allow_prelaunch)

    def require_snapshot_paused(self, token):
        return Guest.require_snapshot_paused(self, token)

    def resume_snapshot(self, token):
        return Guest.resume_snapshot(self, token)

    def abandon_snapshot_restart(self):
        self._snapshot_pause = None
        self.detach_host_transports()
        self.process.close()
        self.process.exited = 1

    def qmp(self, execute, arguments=None):
        self.qmp_calls.append(execute)
        if execute == "cont":
            self.runstate = "running"
            return {"return": {}}
        if execute == "stop":
            # QEMU 8.2 only changes its host runstate when it was running.
            # A fresh -S machine stays prelaunch through both stop and loadvm.
            if self.runstate == "running":
                self.runstate = "paused"
            return {"return": {}}
        if execute == "query-status":
            return {"return": {"running": self.runstate == "running", "status": self.runstate}}
        if not self.attached:
            self.events.append("monitor")
        else:
            self.events.append("monitor-while-attached")
        command = (arguments or {}).get("command-line", "")
        result = self._monitor(command)
        if not result:
            if command.startswith("savevm"):
                self.saved_marker = self.marker.copy()
            elif command.startswith("loadvm"):
                self.marker = self.saved_marker.copy()
        return {"return": result}

    def ssh(self, command, *, check=True, retry_read_only_transport=False):
        if not self.attached:
            raise AssertionError("a detached guest must not be asked anything")
        # `systemctl show` answers `KEY=value` in alphabetical order rather than requested order;
        # emitting that exact order prevents this fake from passing a probe that reads values
        # positionally.
        return ssh_result(
            f"{self.boot}\n{self.uptime}\n"
            f"ActiveEnterTimestampMonotonic={self.activated}\n"
            f"ActiveState={self.state}\n"
            f"MainPID={self.main_pid}\n",
            args=[command],
        )

    def observe_desktop(self):
        self.observed_desktop += 1
        return {"schema": 1}

    def capture_failure(self, directory=None):
        self.captured.append(directory)

    def close(self) -> None:
        self.process.close()


class GuestOwningTest(unittest.TestCase):
    """Every fake guest owns a real process, and every test reaps it."""

    def guest(self, **keywords) -> FakeGuest:
        guest = FakeGuest(**keywords)
        self.addCleanup(guest.close)
        return guest


def fingerprint(**overrides) -> GuestFingerprint:
    values = {
        "boot": "boot-a",
        "uptime_seconds": 100.0,
        "seeddesk_state": "active",
        "seeddesk_main_pid": "700",
        "seeddesk_activated": "1234",
    }
    values.update(overrides)
    return GuestFingerprint(**values)


@contextmanager
def synthetic_deadline_graph():
    from enum import Enum
    from vm_acceptance import scenario_graph
    from vm_acceptance.fixture_values import FixtureCodec, FixtureSpec
    class SyntheticFixture(str, Enum):
        DEADLINE = "synthetic_host_deadline"
    spec = FixtureSpec(FixtureCodec.HOST_DEADLINE)
    assert spec.host_time_bound
    with mock.patch.object(scenario_graph, "VmFixture", SyntheticFixture), mock.patch.dict(
        scenario_graph.VM_FIXTURE_VALIDITY,
        {SyntheticFixture.DEADLINE: VmFixtureValidity.HOST_TIME_BOUND}, clear=True,
    ), mock.patch.dict(
        scenario_graph.VM_FIXTURE_SPECS,
        {SyntheticFixture.DEADLINE: spec}, clear=True,
    ):
        yield VmScenarioGraph("full", (
            VmCase("setup", lambda guest: 100.0, provides=(SyntheticFixture.DEADLINE,)),
            VmCase("target", lambda guest, deadline: None, depends_on=("setup",),
                   requires=(SyntheticFixture.DEADLINE,)),
        ))


class RepetitionPlanTests(unittest.TestCase):
    """The graph decides what may be repeated, and says why when it may not."""

    def test_the_closure_runs_once_and_the_target_is_what_repeats(self) -> None:
        plan = VM_SCENARIO_GRAPHS["desktop"].repetition_plan("shell-input")
        self.assertEqual(
            plan.prerequisite_ids,
            ("guest-preflight", "session-ready"),
        )
        self.assertEqual(plan.case_id, "shell-input")
        self.assertNotIn("shell-input", plan.prerequisite_ids)
        # The snapshot is taken between the two, which is what puts every
        # repetition before the target case's own side effects.
        self.assertEqual(
            plan.complete.case_ids, (*plan.prerequisite_ids, plan.case_id)
        )

    def test_a_terminal_case_keeps_poweroff_but_its_live_prerequisites_refuse_snapshots(self) -> None:
        graph = VM_SCENARIO_GRAPHS["full"]
        self.assertIs(graph.case("shutdown").repetition, VmRepetition.ENDS_THE_MACHINE)
        self.assertEqual(graph.plan("shutdown").case_ids[-1], "shutdown")
        # Shutdown needs only a running desktop, so it repeats from a snapshot
        # after session-ready and proves poweroff on each run; the restart and
        # resume before it still holds the live terminal and refuses one.
        self.assertEqual(graph.repetition_plan("shutdown").complete.case_ids,
                         ("guest-preflight", "session-ready", "shutdown"))
        # The fault lifecycle beside it leaves the machine running, so it
        # repeats from the same snapshot as an ordinary case.
        self.assertIs(graph.case("fault-lifecycle").repetition, VmRepetition.REPEATABLE)
        self.assertEqual(graph.repetition_plan("fault-lifecycle").complete.case_ids,
                         ("guest-preflight", "session-ready", "fault-lifecycle"))
        with self.assertRaisesRegex(ValueError, "full/restart-resume.*snapshot ownership transaction"):
            graph.repetition_plan("restart-resume")

    def test_a_case_needing_an_expired_host_deadline_is_refused_by_name(self) -> None:
        with synthetic_deadline_graph() as graph:
            with self.assertRaises(ValueError) as refused:
                graph.repetition_plan("target")
        self.assertIn("synthetic_host_deadline", str(refused.exception))
        self.assertIn("already", str(refused.exception))

    def test_every_declared_fixture_states_whether_it_survives_a_snapshot(
        self,
    ) -> None:
        self.assertEqual(set(VM_FIXTURE_VALIDITY), set(VmFixture))
        self.assertTrue(
            all(
                isinstance(validity, VmFixtureValidity)
                for validity in VM_FIXTURE_VALIDITY.values()
            )
        )

    def test_conversation_fixture_contract_matches_the_phase_without_unused_deadline(self) -> None:
        import inspect
        target = VM_SCENARIO_GRAPHS["full"].case("mutator-conversations")
        parameters = tuple(inspect.signature(target.function).parameters)
        # The migrated scenario body leads with its ScenarioContext; every other
        # parameter is one declared required fixture, in order.
        self.assertEqual(parameters, ("context", "crash_incident_id", "mutator_guardian_pid",
            "mutator_initial", "mutator_log"))
        self.assertEqual(len(parameters), 1 + len(target.requires))
        self.assertTrue(all(VM_FIXTURE_VALIDITY[value] is VmFixtureValidity.SNAPSHOT_STABLE
                            for value in target.requires))

    def test_cleanup_requires_the_original_terminal_resource_and_matches_its_arguments(self):
        import inspect
        graph = VM_SCENARIO_GRAPHS["desktop"]
        target = graph.case("cleanup")
        self.assertEqual(target.requires, (VmFixture.DESKTOP_TERMINAL_CONTINUITY,))
        self.assertEqual(tuple(inspect.signature(target.function).parameters),
                         ("context", "terminal_continuity"))
        self.assertIs(VM_FIXTURE_VALIDITY[target.requires[0]], VmFixtureValidity.RESOURCE_OWNED)
        with self.assertRaisesRegex(ValueError, "desktop/cleanup.*desktop_terminal_continuity"):
            graph.repetition_plan("cleanup")

    def test_declared_live_fixtures_refuse_even_when_only_a_prerequisite_carries_them(self):
        from vm_acceptance.scenario_resources import ScenarioResources
        for fixture, reason in (
                (VmFixture.DESKTOP_TERMINAL_CONTINUITY, "snapshot ownership transaction"),
                (VmFixture.FULL_MUTATOR_CONVERSATION_EVIDENCE, "live observation evidence")):
            with self.subTest(fixture=fixture):
                calls = []
                graph = VmScenarioGraph("probe", (
                    VmCase("ordinary-source", lambda context: calls.append("source"),
                           resources=ScenarioResources.FOCUSED_DESKTOP, provides=(fixture,)),
                    VmCase("ordinary-target", lambda context: calls.append("target"),
                           depends_on=("ordinary-source",), resources=ScenarioResources.FOCUSED_DESKTOP),
                ))
                self.assertEqual(graph.plan("ordinary-target").case_ids,
                                 ("ordinary-source", "ordinary-target"))
                with self.assertRaisesRegex(ValueError, "probe/ordinary-target.*" + reason) as refused:
                    graph.repetition_plan("ordinary-target")
                self.assertIn(fixture.value, str(refused.exception))
                self.assertEqual(calls, [])
        stable = VmScenarioGraph("probe", (
            VmCase("ordinary-source", lambda guest: "uid", provides=(VmFixture.DESKTOP_UID,)),
            VmCase("ordinary-target", lambda guest: None, depends_on=("ordinary-source",)),
        ))
        self.assertEqual(stable.repetition_plan("ordinary-target").prerequisite_ids,
                         ("ordinary-source",))

    def test_only_declared_resource_or_live_evidence_closures_lose_snapshot_eligibility(self):
        from vm_acceptance.scenario_graph import VM_FIXTURE_SPECS
        refused = set()
        for mode, graph in VM_SCENARIO_GRAPHS.items():
            for case in graph.cases:
                plan = graph.plan(case.case_id)
                live = [fixture for step in plan.cases for fixture in (*step.requires, *step.provides)
                        if (VM_FIXTURE_SPECS[fixture].resource_kind is not None
                            or VM_FIXTURE_SPECS[fixture].live_evidence)]
                if live:
                    with self.assertRaisesRegex(ValueError, mode + "/" + case.case_id) as error:
                        graph.repetition_plan(case.case_id)
                    self.assertTrue(any(fixture.value in str(error.exception) for fixture in live))
                    refused.add((mode, case.case_id))
                else:
                    self.assertEqual(graph.repetition_plan(case.case_id).complete.case_ids, plan.case_ids)
        self.assertEqual(refused, {
            ("desktop", "terminal-ready"), ("desktop", "reload"), ("desktop", "cleanup"),
            ("full", "media-hardware"), ("full", "reload-vt"),
            ("full", "mutator-shell"), ("full", "mutator-conversations"), ("full", "restart-resume"),
            ("full", "terminal"),
        })

    def test_live_conversation_value_is_typed_but_never_serialized_or_restored(self):
        from dataclasses import replace
        from vm_acceptance.application_operations import ProcessIdentity
        from vm_acceptance.configuration import CLAUDE_CHAT_MODEL, CODEX_CHAT_MODEL
        from vm_acceptance.fixture_values import FixtureCodec, FrozenFixtures, validate
        from vm_acceptance.mutator_conversations_fixture_backend import ConversationEvidence, RetainedConversation
        from vm_acceptance.mutator_process import ChatProcessTree
        from vm_acceptance.scenario_graph import VM_FIXTURE_SPECS
        authority = ObservationAuthority()
        guardian = ProcessIdentity(10, 100)
        chats = tuple(RetainedConversation(
            identity, backend, model,
            ChatProcessTree("session", guardian, ProcessIdentity(host, host * 10),
                            ProcessIdentity(provider, provider * 10)),
            2, "provider-session", opening, '{}\n', inputs, '{}\n',
        ) for identity, backend, model, host, provider, opening, inputs in (
            ("1" * 32, "codex", CODEX_CHAT_MODEL, 20, 30, "Hi\n", "Hi\nCrashDiagnostics " + "c" * 32 + "\n"),
            ("2" * 32, "claude", CLAUDE_CHAT_MODEL, 40, 50, "Fresh\n", "Fresh\n"),
        ))
        evidence = ConversationEvidence(authority.capture(), "session", "a" * 32, chats)
        codec = FixtureCodec.CONVERSATION_EVIDENCE
        fixture = VmFixture.FULL_MUTATOR_CONVERSATION_EVIDENCE
        self.assertIsNone(validate(codec, evidence))
        for malformed in (object(), {}, replace(evidence, chats=list(chats)),
                          replace(evidence, chats=(replace(chats[0], provider_session_schema=True), chats[1]))):
            with self.assertRaisesRegex(TypeError, "complete immutable conversation evidence"):
                validate(codec, malformed)
        with self.assertRaisesRegex(TypeError, "live observation evidence"):
            FrozenFixtures.capture({fixture: evidence}, VM_FIXTURE_SPECS)
        target = temp_dir(self) / "restored"
        forged = FrozenFixtures(((fixture, codec, evidence),))
        with self.assertRaisesRegex(TypeError, "live observation evidence"):
            forged.realize(target)
        self.assertFalse(target.exists())
        self.assertIs(evidence.observation.authority, authority)

    def test_a_repeatable_case_is_the_default_and_the_declaration_is_typed(
        self,
    ) -> None:
        self.assertIs(
            VmCase("plain", lambda _guest: None).repetition, VmRepetition.REPEATABLE
        )
        with self.assertRaises(ValueError):
            VmScenarioGraph(
                "probe",
                (VmCase("plain", lambda _guest: None, repetition="repeatable"),),
            )

    def test_every_declared_case_answers_whether_it_can_be_repeated(self) -> None:
        for mode, graph in VM_SCENARIO_GRAPHS.items():
            for case in graph.cases:
                with self.subTest(mode=mode, case=case.case_id):
                    try:
                        plan = graph.repetition_plan(case.case_id)
                    except ValueError as refusal:
                        self.assertIn(case.case_id, str(refusal))
                        continue
                    self.assertEqual(plan.case_id, case.case_id)


class MachineProfileTests(unittest.TestCase):
    def test_the_declared_profiles_choose_a_machine_rather_than_inherit_one(
        self,
    ) -> None:
        self.assertEqual(MACHINE_PROFILES["inherited"].host_cpus, 0)
        self.assertEqual(MACHINE_PROFILES["inherited"].jitter_milliseconds, 0)
        self.assertEqual(MACHINE_PROFILES["narrow"].host_cpus, 1)
        self.assertGreater(MACHINE_PROFILES["paced"].jitter_milliseconds, 0)
        self.assertEqual(MACHINE_PROFILES["narrow-paced"].host_cpus, 1)
        self.assertGreater(
            MACHINE_PROFILES["narrow-paced"].jitter_milliseconds, 0
        )

    def test_an_unknown_profile_names_the_declared_ones(self) -> None:
        with self.assertRaises(ValueError) as refused:
            machine_profile("whatever-is-going")
        for name in MACHINE_PROFILES:
            self.assertIn(name, str(refused.exception))

    def test_a_request_states_its_own_seed_when_none_was_given(self) -> None:
        request = repetition_request(repetitions=25)
        self.assertEqual(request.repetitions, 25)
        self.assertEqual(request.first_index, 1)
        self.assertEqual(request.profile.name, "inherited")
        self.assertRegex(request.seed, r"\A[0-9a-f]{32}\Z")

    def test_a_request_refuses_counts_and_seeds_it_cannot_record(self) -> None:
        for keywords in (
            {"repetitions": 0},
            {"repetitions": 65},
            {"repetitions": True},
            {"repetitions": 2, "first_index": 0},
            {"repetitions": 2, "seed": "NOTHEX"},
            {"repetitions": 2, "seed": ""},
            {"repetitions": 2, "profile": "unknown"},
        ):
            with self.subTest(**keywords):
                with self.assertRaises(ValueError):
                    repetition_request(**keywords)

    def test_replaying_one_repetition_needs_its_number_and_the_root_seed(
        self,
    ) -> None:
        """Folding the repetition index into the seed rather than advancing an RNG stream makes
        --repeat 1 --repetition-first 7 produce the same machine and jitter as repetition 7 of the
        original run.
        """
        self.assertEqual(derived_seed("abc", 7), derived_seed("abc", 7))
        self.assertNotEqual(derived_seed("abc", 7), derived_seed("abc", 8))
        self.assertNotEqual(derived_seed("abc", 7), derived_seed("abd", 7))

    def test_a_profile_never_widens_the_cpus_the_host_policy_allows(self) -> None:
        permitted = frozenset({2, 5, 9, 11})
        for name, profile in MACHINE_PROFILES.items():
            with self.subTest(profile=name):
                chosen = _choose(profile, permitted, "seed")
                self.assertTrue(chosen <= permitted)
                if profile.host_cpus:
                    self.assertEqual(len(chosen), profile.host_cpus)
                else:
                    self.assertEqual(chosen, permitted)

    def test_a_narrow_profile_picks_the_same_cpu_for_the_same_seed(self) -> None:
        permitted = frozenset(range(24))
        narrow = MACHINE_PROFILES["narrow"]
        self.assertEqual(
            _choose(narrow, permitted, "seed-a"), _choose(narrow, permitted, "seed-a")
        )
        distinct = {
            tuple(_choose(narrow, permitted, f"seed-{index}")) for index in range(12)
        }
        self.assertGreater(len(distinct), 1, "every seed chose the same machine")

    def test_the_quota_reaches_every_thread_of_the_real_guest_process(self) -> None:
        """A vCPU thread outside the declared set is capacity nobody declared."""

        child = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(30)"],
        )
        self.addCleanup(child.wait)
        self.addCleanup(child.kill)
        permitted = frozenset(os.sched_getaffinity(child.pid))
        chosen = apply_machine_profile(
            MachineProfile("one", host_cpus=1), child.pid, permitted, "seed"
        )
        self.assertEqual(len(chosen), 1)
        for thread in os.listdir(f"/proc/{child.pid}/task"):
            self.assertEqual(
                frozenset(os.sched_getaffinity(int(thread))),
                chosen,
                "a thread kept capacity the declared profile did not allow",
            )

    def test_a_recorded_machine_reads_as_the_kernel_writes_a_cpuset(self) -> None:
        """A reader compares it against `cpuset.cpus.effective` directly."""
        self.assertEqual(cpu_list(frozenset()), "")
        self.assertEqual(cpu_list(frozenset({7})), "7")
        self.assertEqual(
            cpu_list(frozenset(range(2, 8)) | frozenset(range(10, 16))),
            "2-7,10-15",
        )
        self.assertEqual(cpu_list((9, 3, 4)), "3-4,9")

    def test_a_process_allowed_no_cpu_is_reported_rather_than_narrowed(
        self,
    ) -> None:
        with self.assertRaises(RestoreFailure):
            apply_machine_profile(
                MachineProfile("one", host_cpus=1), os.getpid(), frozenset(), "seed"
            )


def _choose(profile, permitted, seed):
    """The CPU set a profile picks, without touching any real process."""
    import random

    if profile.host_cpus <= 0 or profile.host_cpus >= len(permitted):
        return permitted
    chooser = random.Random(f"{seed}/cpus")
    return frozenset(chooser.sample(sorted(permitted), profile.host_cpus))


class InstrumentedWaitTests(unittest.TestCase):
    """The margin record reaches the waits the scenarios actually use."""

    def bare_guest(self):
        """A Guest built by its own constructor and never started; each test gives it only
        the follower or observer its wait family reaches."""
        from idle_guest import idle_guest

        return idle_guest(self.addCleanup)

    def test_a_journal_wait_reports_what_was_left_of_its_budget(self) -> None:
        clock = ScriptedClock()

        class Follower:
            def wait(self, predicate, seconds, **_keywords):
                clock.charge("journal wait", 1.0)
                return "journal", True

        guest = self.bare_guest()
        guest.journal_follower = Follower()
        ledger = MarginLedger()
        with clock.drives(guest_module), recording_margins(ledger):
            self.assertEqual(guest.wait_for_journal(lambda _value: True, 5.0), ("journal", True))
        boundary = ledger.document()["tightest"][0]
        self.assertEqual(boundary["kind"], MarginKind.JOURNAL)
        self.assertEqual(boundary["budget_seconds"], 5.0)
        self.assertEqual(boundary["matched"], 1)
        self.assertEqual(boundary["least_remaining_seconds"], 4.0)
        self.assertEqual(boundary["least_remaining_fraction"], 0.8)

    def test_a_journal_wait_that_ran_out_reports_no_margin(self) -> None:
        class Follower:
            def wait(self, predicate, seconds, **_keywords):
                return "journal", False

        guest = self.bare_guest()
        guest.journal_follower = Follower()
        ledger = MarginLedger()
        with recording_margins(ledger):
            guest.wait_for_journal(lambda _value: False, 5.0)
        self.assertEqual(ledger.document()["deadlines"], 1)

    def test_a_guest_path_wait_reports_its_margin(self) -> None:
        from vm_acceptance.journal import wait_for_guest_path

        class PathGuest:
            def ssh(self, command, *, check=True):
                return ssh_result(args=[command])

        ledger = MarginLedger()
        # The wait makes its written budget generous; the record names the
        # budget it ran against, which a pinned factor states exactly.
        with ScriptedClock().drives(dilation=2.0), recording_margins(ledger):
            self.assertTrue(
                wait_for_guest_path(
                    PathGuest(), "/tmp/probe", present=True, seconds=8.0
                )
            )
        boundary = ledger.document()["tightest"][0]
        self.assertEqual(boundary["kind"], MarginKind.GUEST_PATH)
        self.assertEqual(boundary["budget_seconds"], 16.0)
        self.assertEqual(boundary["matched"], 1)

    def test_an_observation_condition_reports_its_margin(self) -> None:
        from vm_acceptance.causal_wait import await_condition

        ledger = MarginLedger()
        with recording_margins(ledger):
            await_condition(
                lambda: "ready", lambda value: value == "ready",
                boundary="probe", seconds=6.0,
            )
        boundary = ledger.document()["tightest"][0]
        self.assertEqual(boundary["kind"], MarginKind.CONDITION)
        self.assertEqual(boundary["budget_seconds"], 6.0)

    def test_seeded_jitter_moves_where_an_observation_poll_lands(self) -> None:
        from vm_acceptance.causal_wait import ConditionExpired, await_condition

        def slept(jitter):
            clock = ManualClock()
            with injecting_jitter(jitter):
                with self.assertRaises(ConditionExpired):
                    await_condition(
                        lambda: None, lambda _value: False, boundary="probe",
                        seconds=1.0, interval=0.1,
                        clock=clock.monotonic,
                        sleep=clock.sleep,
                    )
            return clock.sleeps

        plain = slept(RepetitionJitter("seed", 0))
        paced = slept(RepetitionJitter("seed", 10))
        # The last wait is clipped to whatever is left of the budget, so only
        # the ones before it are the full interval.
        self.assertTrue(all(wait <= 0.1 for wait in plain))
        self.assertTrue(any(wait > 0.1 for wait in paced))
        self.assertEqual(paced, slept(RepetitionJitter("seed", 10)))

    def test_observation_never_adds_jitter_to_requested_sleeps(self) -> None:
        """Observation cannot change a delay the scheduling owner has chosen."""
        from vm_acceptance.light_observer import _ObservedScenarioTime

        clock = ManualClock()
        observed = _ObservedScenarioTime(clock, "desktop")
        observed.sleep(0.05)
        self.assertEqual(clock.sleeps, [0.05])
        jitter = RepetitionJitter("seed", 10)
        with injecting_jitter(jitter):
            for _ in range(20):
                observed.sleep(0.05)
        paced = clock.sleeps[1:]
        self.assertEqual(paced, [0.05] * 20)
        self.assertEqual(jitter.draws, 0)
        observed.sleep(0.05)
        self.assertEqual(clock.sleeps[-1], 0.05)

    def test_seeded_jitter_pauses_before_an_input_action_reaches_qemu(
        self,
    ) -> None:
        from vm_acceptance import guest as guest_module

        guest = self.bare_guest()
        guest.qmp_session = _RecordingQmp()
        guest.transport_metrics = None
        paused: list[int] = []
        original = guest_module.jitter_pause
        guest_module.jitter_pause = lambda: paused.append(1)
        self.addCleanup(setattr, guest_module, "jitter_pause", original)
        guest.qmp("input-send-event", {"events": []})
        self.assertEqual(len(paused), 1)
        guest.qmp("query-status")
        self.assertEqual(len(paused), 1, "only input actions are paced")


class _RecordingQmp:
    def execute(self, execute, arguments=None):
        return {"return": {}}


class SelectorValidationTests(unittest.TestCase):
    """A repetition is refused before anything is built."""

    def validate(self, **overrides):
        import argparse

        from vm_acceptance import runner

        values = {
            "modes": ["desktop"],
            "case": "shell-input",
            "repeat": None,
            "repetition_first": None,
            "repetition_profile": None,
            "repetition_seed": None,
        }
        values.update(overrides)
        runner.validate_case_selection(
            argparse.Namespace(**values), VM_SCENARIO_GRAPHS
        )

    def test_repeating_needs_a_case_to_repeat(self) -> None:
        with self.assertRaisesRegex(ValueError, "add --case"):
            self.validate(repeat=25, case=None)

    def test_a_profile_or_seed_without_a_count_is_refused(self) -> None:
        for keywords in (
            {"repetition_profile": "narrow"},
            {"repetition_seed": "abcdef"},
            {"repetition_first": 3},
        ):
            with self.subTest(**keywords):
                with self.assertRaisesRegex(ValueError, "needs --repeat"):
                    self.validate(**keywords)

    def test_a_count_outside_its_bounds_is_refused(self) -> None:
        for count in (0, 65, True):
            with self.subTest(count=count):
                with self.assertRaises(ValueError):
                    self.validate(repeat=count)

    def test_a_case_that_cannot_be_repeated_is_refused_before_a_guest_boots(
        self,
    ) -> None:
        with synthetic_deadline_graph() as graph, mock.patch.dict(VM_SCENARIO_GRAPHS, {"full": graph}):
            with self.assertRaisesRegex(ValueError, "host wall time"):
                self.validate(modes=["full"], case="target", repeat=2)

    def test_an_unknown_profile_is_refused_before_a_guest_boots(self) -> None:
        with self.assertRaisesRegex(ValueError, "unknown VM machine profile"):
            self.validate(repeat=2, repetition_profile="unheard-of")

    def test_an_ordinary_selection_is_still_accepted(self) -> None:
        self.validate()
        self.validate(case="reload")
        self.validate(repeat=25, repetition_profile="narrow", repetition_seed="ab")

    def test_resource_chain_repetition_is_refused_before_a_guest_boots(self):
        with self.assertRaisesRegex(ValueError, "desktop/reload.*snapshot ownership transaction"):
            self.validate(case="reload", repeat=2)

    def test_the_seed_is_settled_before_any_layer_forks(self) -> None:
        """A layer that generated its own seed would report one nobody chose."""
        import argparse

        from vm_acceptance import runner

        args = argparse.Namespace(
            modes=["desktop"], case="shell-input",
            repeat=3, repetition_first=None, repetition_profile=None,
            repetition_seed=None,
        )
        runner.validate_case_selection(args, VM_SCENARIO_GRAPHS)
        self.assertRegex(args.repetition_seed, r"\A[0-9a-f]{32}\Z")
        settled = args.repetition_seed
        self.assertEqual(
            runner.requested_repetitions(args).seed, settled
        )
        self.assertEqual(
            runner.requested_repetitions(args).seed, settled
        )


class DocumentationTests(unittest.TestCase):
    """docs/agents/reference/TESTING.md is the one mirror of these declarations no import reaches."""

    def document(self) -> str:
        return (ROOT / "docs/agents/reference/TESTING.md").read_text(encoding="utf-8")

    def test_the_documented_profiles_are_the_declared_ones(self) -> None:
        document = self.document()
        _, _, tail = document.partition("`VM_PROFILE` selects one:")
        self.assertTrue(tail, "docs/agents/reference/TESTING.md no longer lists the machine profiles")
        listing, _, _ = tail.strip("\n").partition("\n\n")
        documented = {
            entry.split("`")[1]
            for entry in listing.removeprefix("- ").split("\n- ")
            if "`" in entry
        }
        self.assertEqual(documented, set(MACHINE_PROFILES))

    def test_the_documented_refusals_name_the_cases_the_graph_refuses(self) -> None:
        document = self.document()
        refused = sorted(
            f"{mode}/{case.case_id}"
            for mode, graph in VM_SCENARIO_GRAPHS.items()
            for case in graph.cases
            if not _repeatable(graph, case.case_id)
        )
        _, marker, tail = document.partition("Snapshot repetition is currently unavailable for:")
        self.assertTrue(marker)
        listing = tail.strip("\n").split("\n\n", 1)[0]
        documented = [line.split("`")[1] for line in listing.splitlines()]
        self.assertEqual(documented, refused)
        self.assertIn("no current\n  standing case carries a host deadline", document)
        self.assertIn("`FixtureCodec.HOST_DEADLINE`", document)

    def test_the_document_states_that_repetition_replaces_no_gate(self) -> None:
        self.assertIn(
            "never replaces the final clean-commit `make check`", self.document()
        )


def _repeatable(graph, case_id: str) -> bool:
    try:
        graph.repetition_plan(case_id)
    except ValueError:
        return False
    return True


class JitterTests(unittest.TestCase):
    def test_a_profile_without_jitter_never_pauses(self) -> None:
        jitter = RepetitionJitter("seed", 0)
        self.assertEqual([jitter.seconds() for _ in range(5)], [0.0] * 5)
        self.assertEqual(jitter.draws, 0)

    def test_the_same_seed_draws_the_same_sequence(self) -> None:
        first = RepetitionJitter("seed", 10)
        second = RepetitionJitter("seed", 10)
        other = RepetitionJitter("different", 10)
        drawn = [first.seconds() for _ in range(8)]
        self.assertEqual(drawn, [second.seconds() for _ in range(8)])
        self.assertNotEqual(drawn, [other.seconds() for _ in range(8)])
        self.assertTrue(all(0.0 <= value <= 0.010 for value in drawn))
        self.assertEqual(first.draws, 8)

    def test_nothing_is_injected_outside_a_repetition(self) -> None:
        self.assertEqual(jitter_seconds(), 0.0)
        with injecting_jitter(RepetitionJitter("seed", 10)):
            self.assertGreater(sum(jitter_seconds() for _ in range(20)), 0.0)
        self.assertEqual(jitter_seconds(), 0.0)

    def test_two_repetitions_cannot_inject_at_once(self) -> None:
        with injecting_jitter(RepetitionJitter("a", 1)):
            with self.assertRaises(RuntimeError):
                with injecting_jitter(RepetitionJitter("b", 1)):
                    pass


class SnapshotTests(GuestOwningTest):
    def captured(self, **keywords) -> tuple[FakeGuest, GuestSnapshot]:
        guest = self.guest(**keywords)
        snapshot = GuestSnapshot(guest)
        snapshot.capture()
        return guest, snapshot

    def test_the_guest_is_detached_around_every_monitor_command(self) -> None:
        """Host-side connections do not survive a snapshot restore; detaching before and reattaching
        after monitor commands guarantees no case receives observers bound to pre-restore state.
        """
        guest, snapshot = self.captured()
        guest.events.clear()
        snapshot.restore()
        self.assertEqual(
            guest.events[:3], ["detach", "monitor", "attach"]
        )
        self.assertTrue(guest.attached)
        self.assertNotIn("monitor-while-attached", guest.events)

    def test_a_refused_monitor_command_is_never_read_as_success(self) -> None:
        """QEMU answers a failed `loadvm` with a successful QMP reply and puts the refusal in
        `human-monitor-command`'s `return` string, so checking only for a QMP `error` member
        silently passes failed restores.
        """
        refusal = "Error: Snapshot 'seeddesk-repetition' does not exist in one or more devices\r\n"
        _guest, snapshot = self.captured(
            monitor=lambda command: refusal if command.startswith("loadvm") else ""
        )
        with self.assertRaises(RestoreFailure) as failed:
            snapshot.restore()
        self.assertIn("does not exist", str(failed.exception))

    def test_a_snapshot_names_its_own_long_budget(self) -> None:
        guest, _snapshot = self.captured()
        self.assertTrue(guest.qmp_session.extended)
        self.assertGreaterEqual(
            min(guest.qmp_session.extended), repetition_module.SNAPSHOT_SECONDS
        )

    def test_host_side_input_bookkeeping_goes_back_to_the_snapshot(self) -> None:
        guest = self.guest()
        guest.held_keys = {"ctrl"}
        guest.pointer_button_mask = 1
        snapshot = GuestSnapshot(guest)
        snapshot.capture()
        guest.held_keys = {"alt", "shift"}
        guest.pointer_button_mask = 4
        snapshot.restore()
        self.assertEqual(guest.held_keys, {"ctrl"})
        self.assertEqual(guest.pointer_button_mask, 1)

    def test_relative_movement_is_counted_again_from_the_fresh_follower(self) -> None:
        """Restore attaches a fresh input follower that counts USB mouse movement from zero;
        restoring the snapshot's expected total instead broke all 6 repetitions of the desktop
        reload case on their first walk.
        """
        guest = self.guest()
        guest.relative_pointer_expected = (40, -12)
        snapshot = GuestSnapshot(guest)
        snapshot.capture()
        guest.relative_pointer_expected = (999, 999)
        snapshot.restore()
        self.assertEqual(guest.relative_pointer_expected, (0, 0))

    def test_a_fresh_input_follower_restarts_the_expected_movement(self) -> None:
        from idle_guest import idle_guest
        from vm_acceptance import guest as guest_module
        real = idle_guest(self.addCleanup)
        real.ssh_transport = object()
        real.transport_metrics = object()
        real.observation_directory = None
        real.relative_pointer_expected = (40, -12)
        with mock.patch.object(guest_module, "InputStateFollower"), \
                mock.patch.object(guest_module, "JournalFollower"):
            real._start_observers()
        self.assertEqual(real.relative_pointer_expected, (0, 0))

    def test_a_guest_that_kept_running_is_not_a_restored_guest(self) -> None:
        guest, snapshot = self.captured()
        guest.uptime = 100_000.0
        with self.assertRaises(RestoreFailure) as failed:
            snapshot.restore()
        self.assertIn("kept running rather than going back", str(failed.exception))

    def test_a_rebooted_or_replaced_session_is_not_a_restored_guest(self) -> None:
        for attribute, value, expected in (
            ("boot", "boot-b", "rebooted"),
            ("main_pid", "999", "process 999"),
            ("activated", "5555", "activated again"),
            ("state", "failed", "'failed'"),
        ):
            with self.subTest(attribute=attribute):
                guest, snapshot = self.captured()
                setattr(guest, attribute, value)
                with self.assertRaises(RestoreFailure) as failed:
                    snapshot.restore()
                self.assertIn(expected, str(failed.exception))

    def test_a_dead_qemu_is_reported_rather_than_restored_into(self) -> None:
        guest, snapshot = self.captured()
        guest.process.exited = 1
        with self.assertRaises(RestoreFailure) as failed:
            snapshot.restore()
        self.assertIn("nothing to snapshot or restore into", str(failed.exception))

    def test_a_running_session_must_answer_again_after_the_clock_jumps(
        self,
    ) -> None:
        guest, snapshot = self.captured()
        snapshot.restore()
        self.assertEqual(guest.observed_desktop, 1)

    def test_the_settle_window_catches_a_session_that_restarts_itself(
        self,
    ) -> None:
        guest, snapshot = self.captured()

        readings = {"count": 0}
        original_read = guest.snapshot_state

        def restarting(*args, **kwargs):
            readings["count"] += 1
            if readings["count"] > 1:
                guest.main_pid = "9001"
            return original_read(*args, **kwargs)

        guest.snapshot_state = restarting
        with self.assertRaises(RestoreFailure) as failed:
            snapshot.restore()
        self.assertIn("did not stay settled", str(failed.exception))

    def test_discarding_a_snapshot_never_becomes_the_reported_failure(
        self,
    ) -> None:
        def monitor(command):
            return "Error: nope\r\n" if command.startswith("delvm") else ""

        _guest, snapshot = self.captured(monitor=monitor)
        snapshot.discard()  # must not raise


class FingerprintTests(GuestOwningTest):
    def test_a_restore_may_advance_uptime_only_by_its_own_settle(self) -> None:
        snapshot = fingerprint(uptime_seconds=500.0)
        self.assertIsNone(
            fingerprint(uptime_seconds=503.0).restored_from(snapshot, slack=10.0)
        )
        self.assertIn(
            "kept running",
            fingerprint(uptime_seconds=600.0).restored_from(snapshot, slack=10.0),
        )

    def test_a_guest_before_its_snapshot_is_reported_too(self) -> None:
        self.assertIn(
            "before",
            fingerprint(uptime_seconds=10.0).restored_from(
                fingerprint(uptime_seconds=500.0), slack=10.0
            ),
        )

    def test_the_session_state_is_read_by_name_and_not_by_position(self) -> None:
        """`systemctl show` answers in alphabetical order; reading the 3 values positionally
        recorded SeedDesk's activation instant as its state, so the post-clock-jump running-session
        check never ran.
        """
        guest = self.guest()
        guest.state, guest.main_pid, guest.activated = "active", "701", "88123"
        read = GuestFingerprint.read(guest)
        self.assertEqual(read.seeddesk_state, "active")
        self.assertEqual(read.seeddesk_main_pid, "701")
        self.assertEqual(read.seeddesk_activated, "88123")

    def test_a_probe_missing_a_declared_property_is_reported(self) -> None:
        class Silent(FakeGuest):
            def ssh(self, command, *, check=True, retry_read_only_transport=False):
                return ssh_result(
                    "boot\n12.0\nActiveState=active\nMainPID=1\nx=y\n",
                    args=[command],
                )

        guest = Silent()
        self.addCleanup(guest.close)
        with self.assertRaises(RestoreFailure) as failed:
            GuestFingerprint.read(guest)
        self.assertIn("ActiveEnterTimestampMonotonic", str(failed.exception))

    def test_only_the_boot_digest_is_kept(self) -> None:
        guest = self.guest()
        guest.boot = "6a6e0a08-1234-4b0e-9a3e-0f6a1f3a5c7d"
        read = GuestFingerprint.read(guest)
        self.assertNotIn(guest.boot, json.dumps(read.dictionary()))
        self.assertRegex(read.boot, r"\A[0-9a-f]{16}\Z")


class MarginTests(unittest.TestCase):
    def test_a_wait_that_only_just_matched_is_the_tightest_reading(self) -> None:
        ledger = MarginLedger()
        clock = ManualClock()
        with recording_margins(ledger):
            with bounded_wait(MarginKind.JOURNAL, 5.0, clock=clock.monotonic) as comfortable:
                comfortable.matched = True
            with bounded_wait(MarginKind.CONDITION, 5.0, clock=clock.monotonic) as tight:
                clock.advance(0.05)
                tight.matched = True
        document = ledger.document()
        self.assertEqual(document["boundaries"], 2)
        self.assertEqual(document["samples"], 2)
        self.assertEqual(document["deadlines"], 0)
        self.assertEqual(document["tightest"][0]["kind"], MarginKind.CONDITION)
        self.assertLess(
            document["tightest"][0]["least_remaining_seconds"],
            document["tightest"][1]["least_remaining_seconds"],
        )
        self.assertEqual(document["tightest"][0]["budget_seconds"], 5.0)

    def test_synthetic_margin_order_survives_a_jumping_host_clock(self):
        host_now = [0.0]

        def monotonic():
            host_now[0] += 1.0
            return host_now[0]

        proxy = mock.Mock(monotonic=monotonic)
        with mock.patch.dict(globals(), time=proxy):
            self.test_a_wait_that_only_just_matched_is_the_tightest_reading()

    def test_a_wait_that_never_matched_is_named_apart_from_the_tight_ones(
        self,
    ) -> None:
        """A five-second step inside a twelve-attempt retry loop expires every
        time by design; ranking it as the tightest reading in the run would
        bury the check that only just made its deadline."""
        ledger = MarginLedger()
        with recording_margins(ledger):
            with bounded_wait(MarginKind.INPUT_STATE, 2.0) as observation:
                observation.matched = False
            with bounded_wait(MarginKind.JOURNAL, 4.0) as observation:
                observation.matched = True
        document = ledger.document()
        self.assertEqual(document["deadlines"], 1)
        self.assertEqual(document["matched"], 1)
        self.assertEqual(len(document["tightest"]), 1)
        self.assertEqual(document["tightest"][0]["kind"], MarginKind.JOURNAL)
        self.assertEqual(len(document["never_matched"]), 1)
        never = document["never_matched"][0]
        self.assertEqual(never["kind"], MarginKind.INPUT_STATE)
        self.assertEqual(never["deadlines"], 1)
        self.assertIsNone(never["least_remaining_seconds"])
        self.assertIsNone(never["least_remaining_fraction"])

    def test_a_boundary_that_sometimes_expires_keeps_its_matched_margin(
        self,
    ) -> None:
        ledger = MarginLedger()
        clock = ManualClock()
        with recording_margins(ledger):
            for matched, elapsed in ((True, 0.5), (False, 3.0), (True, 1.5)):
                with bounded_wait(MarginKind.JOURNAL, 3.0, clock=clock.monotonic) as observation:
                    clock.advance(elapsed)
                    observation.matched = matched
        boundary = ledger.document()["tightest"][0]
        self.assertEqual((boundary["samples"], boundary["matched"]), (3, 2))
        self.assertEqual(boundary["deadlines"], 1)
        self.assertEqual(boundary["least_remaining_seconds"], 1.5)
        self.assertEqual(boundary["least_remaining_fraction"], 0.5)

    def test_a_wait_that_raised_is_recorded_as_a_deadline(self) -> None:
        ledger = MarginLedger()
        with recording_margins(ledger):
            with self.assertRaises(RuntimeError):
                with bounded_wait(MarginKind.CONDITION, 3.0):
                    raise RuntimeError("no frame")
        document = ledger.document()
        self.assertEqual(document["deadlines"], 1)
        self.assertEqual(document["tightest"], [])
        self.assertEqual(len(document["never_matched"]), 1)

    def test_the_least_margin_of_many_samples_is_what_is_kept(self) -> None:
        ledger = MarginLedger()
        boundary = None
        with recording_margins(ledger):
            clock = ManualClock()
            for elapsed in (0.0, 0.02, 0.0):
                with bounded_wait(MarginKind.JOURNAL, 1.0, clock=clock.monotonic) as observation:
                    clock.advance(elapsed)
                    observation.matched = True
            boundary = ledger.document()["tightest"][0]
        self.assertEqual(boundary["samples"], 3)
        self.assertEqual(boundary["matched"], 3)
        self.assertLess(boundary["least_remaining_seconds"], 1.0)
        self.assertGreaterEqual(boundary["slowest_seconds"], 0.02)

    def test_nothing_is_recorded_outside_a_repetition(self) -> None:
        ledger = MarginLedger()
        with bounded_wait(MarginKind.JOURNAL, 5.0) as observation:
            observation.matched = True
        self.assertEqual(ledger.document()["samples"], 0)

    def test_a_boundary_is_the_case_helper_and_call_site(self) -> None:
        from vm_acceptance.causal_trace import case_boundary, helper_boundary

        ledger = MarginLedger()
        with recording_margins(ledger):
            with case_boundary("desktop", "reload"):
                with helper_boundary("verify_something", "phase.call_1"):
                    with bounded_wait(MarginKind.JOURNAL, 1.0) as observation:
                        observation.matched = True
        boundary = ledger.document()["tightest"][0]
        self.assertEqual(boundary["case_id"], "desktop.reload")
        self.assertEqual(boundary["helper_id"], "verify_something")
        self.assertEqual(boundary["call_site_id"], "phase.call_1")

    def test_the_run_level_view_keeps_the_worst_of_every_repetition(self) -> None:
        ledgers = []
        for remaining in (0.9, 0.1, 0.5):
            ledger = MarginLedger()
            ledger.record(
                MarginKind.JOURNAL,
                _identity(),
                budget=1.0,
                elapsed=1.0 - remaining,
                matched=True,
            )
            ledgers.append(ledger)
        combined = rolled_up(ledgers)
        self.assertEqual(combined["boundaries"], 1)
        self.assertEqual(combined["samples"], 3)
        self.assertEqual(combined["never_matched"], [])
        self.assertAlmostEqual(
            combined["tightest"][0]["least_remaining_seconds"], 0.1, places=3
        )

    def test_the_retained_boundaries_are_bounded(self) -> None:
        ledger = MarginLedger(limit=2)
        from vm_acceptance.causal_trace import ActionIdentity

        for index in range(5):
            ledger.record(
                MarginKind.CONDITION,
                ActionIdentity("case", "helper", f"call_{index}"),
                budget=1.0,
                elapsed=0.1,
                matched=True,
            )
        document = ledger.document()
        self.assertEqual(document["boundaries"], 2)
        self.assertEqual(document["omitted_boundaries"], 3)


def _identity():
    from vm_acceptance.causal_trace import ActionIdentity

    return ActionIdentity("case", "helper", "call_1")


class RepeatedGraph:
    """A two-case graph whose target case is driven by the test."""

    def __init__(self, behaviour) -> None:
        self.mode = "desktop"
        self.ran: list[str] = []
        self.behaviour = behaviour

        def prerequisite(guest):
            self.ran.append("prerequisite")
            return "the-frame"

        def target(guest, frame):
            self.ran.append(f"target:{frame}")
            self.behaviour(len(self.ran))

        self.graph = VmScenarioGraph(
            "desktop",
            (
                VmCase(
                    "prerequisite",
                    prerequisite,
                    provides=(VmFixture.DESKTOP_JOURNAL,),
                ),
                VmCase(
                    "target",
                    target,
                    depends_on=("prerequisite",),
                    requires=(VmFixture.DESKTOP_JOURNAL,),
                ),
            ),
        )

    def plan(self):
        return self.graph.repetition_plan("target")


class RepetitionDriverTests(GuestOwningTest):
    def driven(self, behaviour, *, repetitions=3, guest=None, work=None, **keywords):
        harness = RepeatedGraph(behaviour)
        guest = guest or self.guest()
        work = work or temp_dir(self)
        records = work / "records"
        report = execute_repetitions(
            guest,
            harness.graph,
            harness.plan(),
            repetition_request(repetitions=repetitions, **keywords),
            work=work,
            record_directory=records,
        )
        return harness, guest, report, records

    def test_the_closure_runs_once_and_only_the_target_repeats(self) -> None:
        harness, guest, report, _records = self.driven(lambda _index: None)
        self.assertEqual(harness.ran.count("prerequisite"), 1)
        self.assertEqual(harness.ran.count("target:the-frame"), 3)
        self.assertEqual([record.outcome for record in report.outcomes], [PASSED] * 3)
        self.assertTrue(report.complete)
        # One savevm, one loadvm per repetition, one delvm.
        self.assertEqual(guest.events.count("monitor"), 5)

    def test_every_repetition_reports_its_own_outcome(self) -> None:
        def behaviour(_step):
            if len(behaviour.seen) == 1:
                behaviour.seen.append(None)
                raise AssertionError("the reload never came back")
            behaviour.seen.append(None)

        behaviour.seen = []
        _harness, guest, report, _records = self.driven(behaviour)
        self.assertEqual(
            [record.outcome for record in report.outcomes],
            [PASSED, FAILED, PASSED],
        )
        self.assertFalse(report.complete)
        self.assertIn("never came back", report.outcomes[1].detail)
        self.assertIsNone(report.outcomes[0].detail)
        self.assertIn("2 passed, 1 failed, 0 invalid, 0 not run", report.summary_line())

    def test_a_failing_repetition_keeps_evidence_of_its_own(self) -> None:
        def behaviour(_step):
            raise AssertionError("no window")

        _harness, guest, _report, _records = self.driven(behaviour, repetitions=2)
        self.assertEqual(len(guest.captured), 2)
        self.assertEqual(
            [path.name for path in guest.captured], ["001", "002"]
        )
        self.assertNotEqual(guest.captured[0], guest.captured[1])
        self.assertTrue(all(path.is_dir() for path in guest.captured))

    def test_a_failing_repetition_keeps_the_files_its_case_wrote(self) -> None:
        """Keep files written by a failing repetition because the next repetition overwrites them;
        desktop/fullscreen-focus and desktop/mouse-control both lost their failing observer logs by
        run end.
        """
        work = temp_dir(self)
        earlier = work / "earlier-observer.log"
        atomic_file.write_text(earlier, "from before this repetition\n")
        os.utime(earlier, (1, 1))

        def behaviour(_step):
            atomic_file.write_text(work / "observer.log", "stopped answering\n")
            atomic_file.write_bytes(work / "guest.qcow2", b"not evidence")
            raise AssertionError("the observer stopped answering")

        self.driven(behaviour, repetitions=1, work=work)
        case = work / "repetitions" / "001" / "case"
        self.assertEqual((case / "observer.log").read_text(), "stopped answering\n")
        self.assertFalse((case / "earlier-observer.log").exists())
        self.assertFalse((case / "guest.qcow2").exists())

    def test_a_file_stamped_by_the_coarse_clock_right_after_the_case_began_is_kept(self) -> None:
        """Kernel file mtimes use a coarse clock up to a tick behind the fine clock, so reading case
        start from the fine clock made newly written observer logs look older and disappear in
        combined harness runs.
        """
        work = temp_dir(self)
        since = repetition_module.case_began_ns()
        stamp = time.clock_gettime_ns(repetition_module.CLOCK_REALTIME_COARSE)
        written = work / "observer.log"
        atomic_file.write_text(written, "stopped answering\n")
        os.utime(written, ns=(stamp, stamp))
        repetition_module.retain_case_files(work, work / "kept", since)
        self.assertEqual((work / "kept" / "observer.log").read_text(), "stopped answering\n")

    def test_a_restore_that_cannot_be_proven_is_invalid_and_stops_the_run(
        self,
    ) -> None:
        """A silently degraded guest producing green repetitions is the worst
        outcome this capability could have, so it stops instead."""

        guest = self.guest()

        def behaviour(_step):
            guest.main_pid = "8080"

        _harness, _guest, report, _records = self.driven(behaviour, guest=guest)
        self.assertEqual(
            [record.outcome for record in report.outcomes],
            [PASSED, INVALID, NOT_RUN],
        )
        self.assertFalse(report.complete)
        self.assertIn("process 8080", report.outcomes[1].detail)
        self.assertIn("earlier repetition", report.outcomes[2].detail)

    def test_the_record_names_the_machine_and_seed_of_each_repetition(
        self,
    ) -> None:
        _harness, _guest, report, records = self.driven(
            lambda _index: None,
            repetitions=2,
            profile="narrow",
            seed="abcdef",
        )
        document = read_json(records / "repetitions.json")
        self.assertEqual(document["standing"], "diagnostic_only")
        self.assertEqual(document["case"], "target")
        self.assertEqual(document["prerequisites"], ["prerequisite"])
        self.assertEqual(document["request"]["seed"], "abcdef")
        self.assertEqual(document["request"]["profile"]["name"], "narrow")
        self.assertEqual(document["request"]["profile"]["host_cpus"], 1)
        for record in document["repetitions"]:
            self.assertRegex(record["host_cpus"], r"\A[0-9]+\Z")
        self.assertEqual(document["summary"], {
            "passed": 2, "failed": 0, "invalid": 0, "not_run": 0,
        })
        seeds = [record["seed"] for record in document["repetitions"]]
        self.assertEqual(seeds, [derived_seed("abcdef", 1), derived_seed("abcdef", 2)])
        self.assertEqual(
            [record["index"] for record in document["repetitions"]], [1, 2]
        )
        self.assertIn("margins", document)
        self.assertIn("snapshot", document)

    def test_replaying_one_repetition_reproduces_its_exact_seed(self) -> None:
        _harness, _guest, report, _records = self.driven(
            lambda _index: None, repetitions=1, first_index=7, seed="abcdef"
        )
        self.assertEqual(report.outcomes[0].index, 7)
        self.assertEqual(report.outcomes[0].seed, derived_seed("abcdef", 7))

    def test_a_repetition_records_the_margins_of_the_waits_inside_it(
        self,
    ) -> None:
        def behaviour(_step):
            with bounded_wait(MarginKind.JOURNAL, 4.0) as observation:
                observation.matched = True

        _harness, _guest, report, records = self.driven(behaviour, repetitions=2)
        document = read_json(records / "repetitions.json")
        for record in document["repetitions"]:
            self.assertEqual(record["margins"]["samples"], 1)
            self.assertEqual(
                record["margins"]["tightest"][0]["kind"], MarginKind.JOURNAL
            )
        self.assertEqual(document["margins"]["samples"], 2)

    def test_the_record_survives_a_cancelled_run(self) -> None:
        class LayerTermination(BaseException):
            pass

        for error_type in (KeyboardInterrupt, SystemExit, LayerTermination):
            for interrupted_trial in (1, 2):
                with self.subTest(error=error_type.__name__, trial=interrupted_trial):
                    error = error_type("stop this attempt")
                    calls = []
                    def behaviour(_step):
                        calls.append(None)
                        with bounded_wait(MarginKind.JOURNAL, 4.0, clock=lambda: 0.0) as observation:
                            if len(calls) == interrupted_trial:
                                raise error
                            observation.matched = True

                    guest = self.guest()
                    work = temp_dir(self)
                    records = work / "records"
                    with self.assertRaises(error_type) as raised:
                        self.driven(behaviour, guest=guest, work=work)
                    self.assertIs(raised.exception, error)
                    self.assertEqual(len(calls), interrupted_trial)
                    document = read_json(records / "repetitions.json")
                    outcomes = document["repetitions"]
                    self.assertEqual([row["outcome"] for row in outcomes], [PASSED] * (interrupted_trial - 1) + [FAILED])
                    self.assertEqual([row["index"] for row in outcomes], list(range(1, interrupted_trial + 1)))
                    active = outcomes[-1]
                    self.assertIn(error_type.__name__ + ": stop this attempt", active["detail"])
                    self.assertEqual(active["margins"]["samples"], 1)
                    self.assertEqual(active["margins"]["deadlines"], 1)
                    retained = repetition_module.repetition_record_directory(work)
                    self.addCleanup(shutil.rmtree, retained, ignore_errors=True)
                    self.assertTrue((retained / active["schedule"]["file"]).is_file())
                    self.assertEqual(document["margins"]["samples"], interrupted_trial)
                    self.assertEqual(document["summary"]["failed"], 1)
                    self.assertEqual(document["summary"]["passed"], interrupted_trial - 1)
                    self.assertEqual(guest.events.count("monitor"), interrupted_trial + 2)
                    self.assertTrue(guest.attached)

    def test_the_snapshot_is_removed_however_the_run_ends(self) -> None:
        def behaviour(_step):
            raise KeyboardInterrupt

        guest = self.guest()
        with self.assertRaises(KeyboardInterrupt):
            self.driven(behaviour, guest=guest)
        self.assertEqual(guest.attached, True)


class DeclaredRunMachineTests(unittest.TestCase):

    def test_a_whole_run_is_kept_on_its_declared_machine_and_says_so(self) -> None:
        import contextlib
        import io
        from vm_acceptance.scheduling import active_jitter

        class Process:
            pid = os.getpid()

            def poll(self):
                return None

        guest = mock.Mock(process=Process())
        narrowed = []

        def apply(profile, pid, permitted, seed):
            narrowed.append((profile.name, pid, seed))
            return frozenset(sorted(permitted)[:1])

        for name, paced in (("narrow", False), ("paced", True)):
            declared = repetition_module.declared_run_machine(
                {repetition_module.RUN_PROFILE_ENV: name, repetition_module.RUN_SEED_ENV: "ab12"})
            printed = io.StringIO()
            with mock.patch.object(repetition_module, "apply_machine_profile", apply), \
                    contextlib.redirect_stdout(printed):
                with repetition_module.on_declared_machine(guest, declared):
                    self.assertEqual(active_jitter() is not None, paced, name)
            self.assertIsNone(active_jitter(), "the delays end with the run's cases")
            self.assertEqual(narrowed[-1], (name, os.getpid(), "ab12"))
            self.assertIn(repetition_module.RUN_PROFILE_APPLIED.format(profile=name, seed="ab12"),
                          printed.getvalue())
        with repetition_module.on_declared_machine(guest, None):
            self.assertIsNone(active_jitter())
        self.assertEqual(len(narrowed), 2, "an undeclared run is left on the machine it was handed")

    def test_a_declared_run_machine_is_read_whole_or_refused(self) -> None:
        declared_run_machine = repetition_module.declared_run_machine
        profile_env, seed_env = repetition_module.RUN_PROFILE_ENV, repetition_module.RUN_SEED_ENV
        self.assertIsNone(declared_run_machine({}))
        profile, seed = declared_run_machine({profile_env: "narrow", seed_env: "ab"})
        self.assertEqual((profile.name, profile.host_cpus, seed), ("narrow", 1, "ab"))
        for broken in ({profile_env: "narrow"}, {seed_env: "ab"},
                       {profile_env: "bogus", seed_env: "ab"},
                       {profile_env: "narrow", seed_env: "XY"}):
            with self.subTest(broken=broken), self.assertRaises(ValueError):
                declared_run_machine(broken)
