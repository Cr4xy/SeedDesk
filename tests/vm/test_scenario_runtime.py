"""Case binding keeps UI and physical experiments under one real ledger."""
from contextlib import contextmanager, nullcontext, redirect_stdout
from dataclasses import dataclass
from functools import partial
from pathlib import Path
import io
import json
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import host_pressure  # noqa: E402

# Fake-clock/logic tests assert nominal budgets; host dilation is exercised by test_host_pressure,
# so pin the factor to 1 here.
_HOST_DILATION_PIN = None


def setUpModule():
    global _HOST_DILATION_PIN
    _HOST_DILATION_PIN = mock.patch.object(host_pressure, "GENEROUS_STALL_FACTOR", 1.0)
    _HOST_DILATION_PIN.start()


def tearDownModule():
    if _HOST_DILATION_PIN is not None:
        _HOST_DILATION_PIN.stop()
from test_scenario_driver import DriverWorld
from vm_acceptance import scenario_boundary
from vm_acceptance.causal_trace import ActionLedger, activate_ledger
from vm_acceptance.operation import OperationExpired, StaleObservation, own_resource, operation_scope
from vm_acceptance.operation_executor import CaseLedger, IncompleteOperation, InvalidDispatch, OperationExecutor
from vm_acceptance.scenario_graph import VmCase
from vm_acceptance.scenario_boundary import ScenarioBoundaryError, require_ordinary_scenario
from vm_acceptance.scenario_resources import ScenarioResources
from vm_acceptance.scenario_transport import case_transport_scope
from vm_acceptance.scenario_runtime import PhysicalExperiments, scenario_context, _retire_scenario_resources, _FixtureBinding
from vm_acceptance.shortcut_experiments import ExperimentBinding
from vm_acceptance.interactive import semantic_ui_inventory
from vm_acceptance.semantic_operations import Navigator, Selector
from vm_acceptance.ui_outcomes import ControlPresent, ReceiverObservation, ReceiverRef, ReceiverState
from vm_acceptance.wait_evidence import wait_evidence
import atomic_file

# A failed shortcuts case captures its evidence before retirement; with no
# owned clients that is one bounded inventory read.
FAILURE_INVENTORY_READ = "timeout 10 /opt/seeddesk/seeddeskctl ui-inventory"


@dataclass(frozen=True)
class ProbeParameters:
    value: int = 1


class RuntimeGuest(DriverWorld):
    def ssh(self, command, **kwargs):
        if command == "id -u seedtest":
            self.commands.append(command)
            return SimpleNamespace(stdout="1000\n", stderr="", returncode=0)
        return super().ssh(command, **kwargs)


@contextmanager
def ordinary_source(source, *, helpers=()):
    """Load a real case with the exact public API sources its guard inspects."""
    with tempfile.TemporaryDirectory() as directory:
        package = Path(directory) / "vm_acceptance"
        package.mkdir()
        atomic_file.write_text(package / "__init__.py", "", encoding="utf-8")
        # Stage real public-export bytes rather than stubs because the guard inspects defining
        # source; trusted API implementations are not traversed as helpers.
        actual_package = Path(scenario_boundary.__file__).parent
        for name in scenario_boundary._PUBLIC_EXPORTS:
            atomic_file.write_bytes(package / (name + ".py"),
                (actual_package / (name + ".py")).read_bytes())
        path = package / "runtime_case.py"
        atomic_file.write_text(path, source, encoding="utf-8")
        for name, text in helpers:
            atomic_file.write_text(package / (name + ".py"), text, encoding="utf-8")
        namespace = {"__name__": "vm_acceptance.runtime_case"}
        exec(compile(source, str(path), "exec"), namespace)
        # Substitute only the source location. The actual callable, import
        # closure and capability policy are still admitted by the real guard.
        admission = partial(require_ordinary_scenario, package_directory=package)
        with mock.patch("vm_acceptance.scenario_boundary.require_ordinary_scenario", admission):
            yield namespace["body"]


class ExperimentCompositionContracts(unittest.TestCase):
    def test_fixture_progress_preserves_arguments_deadline_and_sticky_failure(self):
        class Facade:
            def step(self, argument, *, deadline): ...
            def inspect(self): ...
        for failed in (False, True):
            world = RuntimeGuest()
            deadline = world.deadline()
            ledger = world.executor.ledger
            output = io.StringIO()
            cause = RuntimeError("private guest failure")
            calls = []
            class Backend:
                def step(inner, argument, *, deadline):
                    self.assertIn('"label":"Backend.step"', output.getvalue())
                    calls.append((argument, deadline))
                    if failed:
                        raise cause
                    return result
                def inspect(inner):
                    return result
            result = object()
            facade = _FixtureBinding(world, Backend(), Facade, ledger)
            with redirect_stdout(output), activate_ledger(ActionLedger()), case_transport_scope(world, ledger):
                # A read facade need not carry a deadline argument.
                self.assertIs(facade.inspect(), result)
                if failed:
                    with self.assertRaises(RuntimeError) as caught:
                        facade.step("private argument", deadline=deadline)
                    self.assertIs(caught.exception, cause)
                    with self.assertRaises(IncompleteOperation) as sticky:
                        ledger.assert_accepted()
                    self.assertIs(sticky.exception.__cause__, cause)
                else:
                    self.assertIs(facade.step("private argument", deadline=deadline), result)
                    ledger.assert_accepted()
            self.assertEqual(calls, [("private argument", deadline)])
            rows = [json.loads(line.removeprefix("VM progress ")) for line in output.getvalue().splitlines()]
            steps = [row for row in rows if row["label"] == "Backend.step"]
            self.assertEqual([row["event"] for row in steps], ["begin", "error" if failed else "end"])
            self.assertTrue(all(row["deadline_monotonic_s"] == deadline.expires for row in steps))
            self.assertNotIn("private argument", output.getvalue())
            self.assertNotIn("private guest failure", output.getvalue())

    def composition(self, world, handler):
        private = OperationExecutor(world.adapter, observation=world.token,
                                    ledger=world.executor.ledger)
        binding = ExperimentBinding(ProbeParameters,
            lambda parameters, *, deadline: handler(private, deadline))
        experiments = PhysicalExperiments({"declared": binding}, world.executor.ledger,
                                         world, adapter=world.adapter, executor=private)
        return private, experiments

    def test_runner_lends_the_fixture_executor_but_not_its_public_facades(self):
        for interleave in (None, "ui", "observation"):
            with self.subTest(interleave=interleave):
                world = RuntimeGuest()
                results = []
                context = None

                def bind(guest, backend):
                    def handler(parameters, *, deadline):
                        # This is the real runner-constructed bridge and its
                        # private observation executor, not a replacement ledger.
                        results.append(backend._bridge.shell())
                        if interleave == "ui":
                            context.ui.perform(world.action, world.outcome, deadline=deadline)
                        elif interleave == "observation":
                            context.observations.wait(ControlPresent(world.target), deadline=deadline)
                    return {"declared": ExperimentBinding(ProbeParameters, handler)}

                def run():
                    nonlocal context
                    with scenario_context(world, ScenarioResources.PROTOCOLS) as context:
                        context.experiments.run("declared", ProbeParameters(), deadline=world.deadline())

                with world.endpoints(), mock.patch(
                        "vm_acceptance.full_protocols_experiments.bind_protocols_experiments", bind):
                    if interleave is None:
                        run()
                    else:
                        with self.assertRaises(IncompleteOperation):
                            run()
                self.assertEqual(len(results), 1)
                self.assertEqual(world.inputs, [])

    def test_private_children_complete_under_the_still_pending_experiment(self):
        from vm_acceptance.scenario_driver import ScenarioObservations
        from vm_acceptance.scenario_transport import AccessPurpose, check_transport, transport_access
        world = RuntimeGuest()
        ledger = world.executor.ledger
        events = []

        def handler(private, deadline):
            observations = ScenarioObservations(world.adapter, private)
            observations.wait(ControlPresent(world.target), deadline=deadline)
            # Exercise an existing closed composite as a child too, rather
            # than letting a helper start an unrelated top-level operation.
            with private._composite(deadline) as child:
                result = private._execute(world.action, world.outcome, deadline=deadline,
                                          ensure=False, requires=None, _reservation=child)
                child.evidence = result.evidence
            self.assertEqual(ledger.records[0].state, "pending")
            # The latest historical record is now a completed child. A new
            # private read must bind the still-pending parent, not idle input.
            with transport_access(world, AccessPurpose.OBSERVATION, owner=ledger):
                self.assertIs(check_transport(world), AccessPurpose.OBSERVATION)
            own_resource("experiment", lambda: events.append(ledger.records[0].state))
            return result

        _, experiments = self.composition(world, handler)
        with world.endpoints(), case_transport_scope(world, ledger):
            result = experiments.run("declared", ProbeParameters(), deadline=world.deadline())
            ledger.assert_accepted()
        self.assertTrue(result.dispatched)
        self.assertEqual(events, ["pending"])
        self.assertEqual([row.parent for row in ledger.records], [None, 1, 1, 3])
        self.assertEqual([row.state for row in ledger.records], ["completed"] * 4)
        self.assertEqual(len(world.inputs), 1)

    def test_public_ui_and_observation_cannot_interleave_with_private_children(self):
        for action in (True, False):
            with self.subTest(action=action):
                world = RuntimeGuest()
                ledger = world.executor.ledger
                caught = []
                released = []

                def handler(private, deadline):
                    own_resource("experiment", lambda: released.append(True))
                    try:
                        if action:
                            world.ui.perform(world.action, world.outcome, deadline=deadline)
                        else:
                            world.observations.wait(ControlPresent(world.target), deadline=deadline)
                    except IncompleteOperation as error:
                        caught.append(error)
                    with self.assertRaises(IncompleteOperation):
                        private.perform(world.action, world.outcome, deadline=deadline)

                _, experiments = self.composition(world, handler)
                with world.endpoints(), case_transport_scope(world, ledger):
                    with self.assertRaises(IncompleteOperation) as failed:
                        experiments.run("declared", ProbeParameters(), deadline=world.deadline())
                    self.assertIs(failed.exception.__cause__, caught[0].__cause__)
                    with self.assertRaises(IncompleteOperation):
                        ledger.assert_accepted()
                self.assertEqual(world.inputs, [])
                self.assertEqual(released, [True])

    def test_caught_child_failure_stays_original_and_never_replays_input(self):
        world = RuntimeGuest()
        world.mode = "lost-ack"
        ledger = world.executor.ledger
        failures, released = [], []

        def cleanup():
            released.append(True)
            raise RuntimeError("the later cleanup also failed")

        def handler(private, deadline):
            own_resource("experiment", cleanup)
            try:
                private.perform(world.action, world.outcome, deadline=deadline)
            except ConnectionError as error:
                failures.append(error)
            with self.assertRaises(IncompleteOperation) as retry:
                private.perform(world.action, world.outcome, deadline=deadline)
            self.assertIs(retry.exception.__cause__, failures[0])

        _, experiments = self.composition(world, handler)
        with world.endpoints(), case_transport_scope(world, ledger):
            with self.assertRaises(IncompleteOperation) as failed:
                experiments.run("declared", ProbeParameters(), deadline=world.deadline())
            self.assertIs(failed.exception.__cause__, failures[0])
            self.assertTrue(any("later cleanup also failed" in note
                                for note in failed.exception.__notes__))
        self.assertEqual(len(world.inputs), 1)
        self.assertEqual(released, [True])
        self.assertEqual([row.state for row in ledger.records], ["failed", "failed"])

    def test_experiment_cannot_complete_while_a_child_is_pending(self):
        world = RuntimeGuest()
        ledger = world.executor.ledger
        _, experiments = self.composition(world, lambda private, deadline: private._begin())
        with case_transport_scope(world, ledger):
            with self.assertRaises(InvalidDispatch):
                experiments.run("declared", ProbeParameters(), deadline=world.deadline())
        self.assertEqual([row.state for row in ledger.records], ["failed", "failed"])
        self.assertEqual(world.inputs, [])

    def test_copied_fixture_context_cannot_outlive_its_exact_experiment(self):
        from contextvars import copy_context
        world = RuntimeGuest()
        retained = []
        private, experiments = self.composition(world,
            lambda executor, deadline: retained.append(copy_context()))
        experiments.run("declared", ProbeParameters(), deadline=world.deadline())
        world.executor.ledger.assert_accepted()
        with self.assertRaisesRegex(IncompleteOperation, "foreign or retired"):
            retained[0].run(private.perform, world.action, world.outcome, deadline=world.deadline())
        self.assertEqual(world.inputs, [])
        self.assertEqual(world.commands, [])

    def test_child_cannot_extend_its_parent_deadline(self):
        world = RuntimeGuest()
        ledger = world.executor.ledger
        released = []

        def handler(private, deadline):
            own_resource("experiment", lambda: released.append(world.now))
            world.now = deadline.expires
            private.perform(world.action, world.outcome, deadline=world.deadline(100))

        _, experiments = self.composition(world, handler)
        with case_transport_scope(world, ledger), self.assertRaises(OperationExpired):
            experiments.run("declared", ProbeParameters(), deadline=world.deadline())
        self.assertEqual(world.inputs, [])
        self.assertEqual(released, [1.0])

    def test_caught_child_admission_refusal_stays_failed_before_any_input(self):
        for stale in (True, False):
            with self.subTest(stale=stale):
                world = RuntimeGuest()
                ledger = world.executor.ledger
                refused = []

                def handler(private, deadline):
                    if stale:
                        world.observation_authority.invalidate()
                    else:
                        world.now = deadline.expires
                    try:
                        private.perform(world.action, world.outcome, deadline=world.deadline(100))
                    except (StaleObservation, OperationExpired) as error:
                        refused.append(error)

                _, experiments = self.composition(world, handler)
                with case_transport_scope(world, ledger):
                    with self.assertRaises(IncompleteOperation) as failed:
                        experiments.run("declared", ProbeParameters(), deadline=world.deadline())
                    self.assertIs(failed.exception.__cause__, refused[0])
                    with self.assertRaises(IncompleteOperation) as final:
                        ledger.assert_accepted()
                    self.assertIs(final.exception.__cause__, refused[0])
                self.assertEqual([row.state for row in ledger.records], ["failed"])
                self.assertEqual(world.inputs, [])
                self.assertEqual(world.commands, [])


class ScenarioRetirementContracts(unittest.TestCase):
    def test_a_stalled_dependent_cannot_take_terminal_continuity_or_native_cleanup_time(self):
        for stalled in ("fixture", "terminal", "continuity"):
            with self.subTest(stalled=stalled):
                world = RuntimeGuest()
                ledger = world.executor.ledger
                events, errors = [], []
                pool = SimpleNamespace(aborted=False, entries={})

                def retire(label, bound):
                    events.append((label, bound.remaining, bound.expires))
                    bound.check("independent " + label + " cleanup")
                    if label == stalled and not errors:
                        world.sleep(bound.remaining)
                        try:
                            bound.check("controlled stalled " + label)
                        except OperationExpired as error:
                            errors.append(error)
                            raise

                def prepare(binding, *, failed):
                    pool.aborted |= failed

                pool.prepare_cleanup = prepare
                pool.retire_dependents = lambda binding, bound: retire("continuity", bound)
                pool.claim_native_retirement = lambda binding: None
                backend = SimpleNamespace(retire_dependents=lambda *, deadline: retire("fixture", deadline),
                    restore_resources=lambda *, deadline: retire("restoration", deadline))
                bridge = SimpleNamespace(retire_dependents=lambda *, deadline: retire("terminal", deadline))
                native = SimpleNamespace(retire=lambda *, deadline: retire("native", deadline))
                deadline = world.deadline(30)
                with case_transport_scope(world, ledger), self.assertRaises(OperationExpired) as caught:
                    _retire_scenario_resources(world, backend, bridge, native, ledger, deadline,
                                               continuity=SimpleNamespace(pool=pool), failed=True)
                self.assertIs(caught.exception, errors[0])
                self.assertEqual([label for label, _, _ in events],
                                 ["fixture", "terminal", "continuity", "continuity", "native", "restoration"])
                self.assertTrue(all(remaining > 0 for _, remaining, _ in events))
                self.assertTrue(all(expires <= 10 for _, _, expires in events[:4]))
                self.assertLessEqual(world.now, deadline.expires)
                self.assertEqual(world.inputs, [])

    def test_a_sliver_dependent_budget_expires_instead_of_handing_milliseconds_to_ssh(self):
        world = RuntimeGuest()
        ledger = world.executor.ledger
        attempted = []
        backend = SimpleNamespace(
            retire_dependents=lambda *, deadline: attempted.append(("fixture", deadline.remaining)),
            restore_resources=lambda *, deadline: None,
        )
        bridge = SimpleNamespace(
            retire_dependents=lambda *, deadline: attempted.append(("terminal", deadline.remaining)),
        )
        native = SimpleNamespace(retire=lambda *, deadline: None)
        deadline = world.deadline(0.1)
        with case_transport_scope(world, ledger), self.assertRaises(OperationExpired):
            _retire_scenario_resources(world, backend, bridge, native, ledger, deadline, failed=True)
        self.assertEqual(attempted, [])


class ScenarioRuntimeContracts(unittest.TestCase):
    def test_physical_failure_stays_failed_after_the_scenario_catches_it(self):
        world = RuntimeGuest()
        events = []
        failure = RuntimeError("physical receiver did not confirm")
        def fail(parameters, *, deadline):
            events.append("entered")
            own_resource("physical-key", lambda: events.append("released"))
            raise failure
        bindings = {"declared": ExperimentBinding(ProbeParameters, fail)}
        # Only the fixture binding is substituted. Actual context composition,
        # experiment scope, ledger, ordinary executor and Guest driver remain.
        with mock.patch("vm_acceptance.shortcut_experiments.bind_shortcut_experiments", return_value=bindings):
            with world.endpoints(), self.assertRaises(IncompleteOperation):
                with scenario_context(world, ScenarioResources.SHORTCUTS) as context:
                    try:
                        context.experiments.run("declared", ProbeParameters(), deadline=world.deadline())
                    except RuntimeError as error:
                        events.append("caught-physical" if error is failure else "wrong-error")
                    try:
                        context.ui.perform(world.action, world.outcome, deadline=world.deadline())
                    except IncompleteOperation:
                        events.append("ui-refused")
                    try:
                        context.observations.wait(ControlPresent(world.target), deadline=world.deadline())
                    except IncompleteOperation:
                        events.append("observation-refused")
        self.assertEqual(events, ["entered", "released", "caught-physical", "ui-refused", "observation-refused"])
        self.assertEqual(world.inputs, [])

    def test_undeclared_experiment_or_wrong_parameters_refuse_before_handler(self):
        for identity, parameters in (("not-declared", ProbeParameters()), ("declared", object())):
            with self.subTest(identity=identity):
                world = RuntimeGuest()
                calls = []
                binding = ExperimentBinding(ProbeParameters, lambda parameter, *, deadline: calls.append(parameter))
                ledger = CaseLedger()
                experiments = PhysicalExperiments({"declared": binding}, ledger)
                with self.assertRaises(TypeError):
                    experiments.run(identity, parameters, deadline=world.deadline())
                self.assertEqual(calls, [])
                with self.assertRaises(IncompleteOperation):
                    ledger.assert_accepted()

    def test_experiment_cleanup_finishes_before_acceptance_without_retiring_parent_resources(self):
        world = RuntimeGuest()
        events = []
        ledger = CaseLedger()
        def handle(parameters, *, deadline):
            own_resource("experiment", lambda: events.append("experiment-released"))
            events.append("handler")
            return parameters.value
        experiments = PhysicalExperiments({"declared": ExperimentBinding(ProbeParameters, handle)}, ledger)
        with operation_scope(world.deadline()):
            own_resource("parent", lambda: events.append("parent-released"))
            result = experiments.run("declared", ProbeParameters(5), deadline=world.deadline())
            inside = tuple(events)
            ledger.assert_accepted()
        self.assertEqual(result, 5)
        self.assertEqual(inside, ("handler", "experiment-released"))
        self.assertEqual(events, ["handler", "experiment-released", "parent-released"])
        self.assertEqual([record.state for record in ledger.records], ["completed"])

    def test_physical_release_stays_pending_until_the_separate_semantic_publication(self):
        for publishes in (True, False):
            with self.subTest(publishes=publishes):
                world = RuntimeGuest()
                ledger = world.executor.ledger
                events = []
                reference = ReceiverRef("fixture", "binding", "allocated", "fixture-v1", world.token)
                def read(deadline):
                    events.append(("observe", world.now, ledger.records[-1].state))
                    self.assertIn("released", events)
                    disabled = publishes and world.now >= .25
                    return ReceiverObservation(reference, 0, {"shortcuts": [] if disabled else ["Ctrl+F9"]})
                world.receivers.register(reference, read)
                def handle(parameters, *, deadline):
                    events.append("handler")
                    own_resource("held-key", lambda: events.append("released"))
                    return "physical-release-observed"
                binding = ExperimentBinding(ProbeParameters, handle,
                    lambda parameters: ReceiverState(reference, (("shortcuts", []),), fresh=False))
                experiments = PhysicalExperiments({"declared": binding}, ledger, world,
                                                  adapter=world.adapter)
                with case_transport_scope(world, ledger), world.endpoints():
                    if publishes:
                        result = experiments.run("declared", ProbeParameters(), deadline=world.deadline())
                        self.assertEqual(result, "physical-release-observed")
                        self.assertGreaterEqual(world.now, .25)
                        ledger.assert_accepted()
                    else:
                        with self.assertRaises(OperationExpired):
                            experiments.run("declared", ProbeParameters(), deadline=world.deadline())
                        with self.assertRaises(IncompleteOperation):
                            ledger.assert_accepted()
                observations = [event for event in events if isinstance(event, tuple)]
                self.assertGreater(len(observations), 1)
                self.assertTrue(all(event[2] == "pending" for event in observations))
                self.assertEqual(events.count("handler"), 1)
                self.assertEqual(events.count("released"), 1)
                self.assertEqual(world.inputs, [])
                self.assertEqual([record.state for record in ledger.records],
                                 ["completed" if publishes else "failed"])

    @contextmanager
    def shortcuts_case(self, world, source, *, name="ordinary", helpers=(), with_endpoints=False):
        with ordinary_source(source, helpers=helpers) as body, (world.endpoints() if with_endpoints else nullcontext()):
            yield VmCase(name, body, resources=ScenarioResources.SHORTCUTS)

    def test_declared_case_receives_restricted_facades_and_accepts_completed_ui(self):
        world = RuntimeGuest()
        source = (
            "def body(context, argument, action, outcome, deadline):\n"
            "    context.ui.perform(action, outcome, deadline=deadline)\n"
            "    return 'case-result', argument, context\n")
        with self.shortcuts_case(world, source, with_endpoints=True) as case:
            result, argument, context = case.invoke(
                world, "argument", world.action, world.outcome, world.deadline())
        self.assertEqual(result, "case-result")
        self.assertEqual(argument, "argument")
        self.assertFalse(hasattr(context, "ssh"))
        self.assertFalse(hasattr(context, "hmp"))
        self.assertFalse(hasattr(context.fixtures, "ssh"))
        self.assertFalse(hasattr(context.observations, "ssh"))
        self.assertEqual(len(world.inputs), 1)

    def test_returning_from_case_after_caught_physical_failure_cannot_publish_success(self):
        world = RuntimeGuest()
        events = []
        def fail(parameters, *, deadline):
            raise RuntimeError("physical failure")
        source = (
            "def body(context, parameters, deadline, events):\n"
            "    try:\n"
            "        context.experiments.run('declared', parameters, deadline=deadline)\n"
            "    except RuntimeError:\n"
            "        events.append('caught')\n"
            "    events.append('returned')\n"
            "    return 'must-not-be-published'\n")
        bindings = {"declared": ExperimentBinding(ProbeParameters, fail)}
        with mock.patch("vm_acceptance.shortcut_experiments.bind_shortcut_experiments", return_value=bindings), \
                self.shortcuts_case(world, source) as case:
            with self.assertRaises(IncompleteOperation):
                case.invoke(world, ProbeParameters(), world.deadline(), events)
        self.assertEqual(events, ["caught", "returned"])
        self.assertEqual(world.inputs, [])

    def test_caught_fixture_argument_validation_cannot_escape_case_accounting(self):
        world = RuntimeGuest()
        source = (
            "def body(context, events):\n"
            "    try:\n"
            "        context.fixtures.capture(None)\n"
            "    except TypeError:\n"
            "        events.append('caught-validation')\n"
            "    events.append('returned')\n")
        events = []
        with self.shortcuts_case(world, source) as case, self.assertRaises(IncompleteOperation):
            case.invoke(world, events)
        self.assertEqual(events, ["caught-validation", "returned"])
        self.assertEqual(world.inputs, [])
        # The refused call reached no endpoint; the failed shortcuts case then
        # captured its evidence, which reads the inventory once.
        self.assertEqual(world.commands, ["id -u seedtest", FAILURE_INVENTORY_READ])

    def test_unsafe_transitive_import_refuses_before_case_setup_or_body_input(self):
        world = RuntimeGuest()
        events = []
        source = (
            "def body(context, events):\n"
            "    events.append('body-entered')\n"
            "    from .friendly import prepare\n")
        helpers = (("friendly", "from .backend import prepare\n"),
                   ("backend", "import subprocess\ndef prepare():\n    pass\n"))
        with self.shortcuts_case(world, source, helpers=helpers) as case, \
                self.assertRaises(ScenarioBoundaryError) as raised:
            case.invoke(world, events)
        self.assertIn("backend.py:1", str(raised.exception))
        self.assertEqual(events, [])
        self.assertEqual(world.inputs, [])
        self.assertEqual(world.commands, [])

    def test_every_retained_case_facade_refuses_after_its_actual_case_returns(self):
        world = RuntimeGuest()
        with self.shortcuts_case(world, "def body(context):\n    return context\n", name="first") as case:
            retained = case.invoke(world)
        commands = tuple(world.commands)
        attempts = (
            lambda: retained.ui.perform(world.action, world.outcome, deadline=world.deadline()),
            lambda: retained.observations.wait(world.outcome, deadline=world.deadline()),
            lambda: retained.fixtures.prepare_entries(),
            lambda: retained.experiments.run("unallocated", ProbeParameters(), deadline=world.deadline()),
        )
        with world.endpoints():
            for attempt in attempts:
                with self.subTest(attempt=attempt), self.assertRaises(IncompleteOperation):
                    attempt()
        self.assertEqual(world.inputs, [])
        self.assertEqual(tuple(world.commands), commands)

    def test_catching_a_previous_cases_facade_refusal_also_fails_the_active_case(self):
        world = RuntimeGuest()
        with self.shortcuts_case(world, "def body(context):\n    return context\n", name="first") as case:
            retained = case.invoke(world)
        source = (
            "def body(context, previous, family, action, outcome, deadline, events):\n"
            "    try:\n"
            "        if family == 'ui':\n"
            "            previous.ui.perform(action, outcome, deadline=deadline)\n"
            "        elif family == 'observation':\n"
            "            previous.observations.wait(outcome, deadline=deadline)\n"
            "        elif family == 'fixture':\n"
            "            previous.fixtures.prepare_entries()\n"
            "        else:\n"
            "            previous.experiments.run('unallocated', None, deadline=deadline)\n"
            "    except RuntimeError:\n"
            "        events.append('refused')\n"
            "    events.append('returned')\n"
            "    return 'must-not-be-accepted'\n")
        for family in ("ui", "observation", "fixture", "experiment"):
            with self.subTest(family=family), \
                    self.shortcuts_case(world, source, name="next", with_endpoints=True) as case:
                events = []
                commands = tuple(world.commands)
                with self.assertRaises(IncompleteOperation):
                    case.invoke(world, retained, family, world.action, world.outcome,
                                world.deadline(), events)
                self.assertEqual(events, ["refused", "returned"])
                self.assertEqual(world.inputs, [])
                # The refused facade reached no endpoint; the failed shortcuts
                # case then captured its evidence, which reads the inventory once.
                self.assertEqual(tuple(world.commands), (*commands, "id -u seedtest", FAILURE_INVENTORY_READ))


class RefusingGuest(RuntimeGuest):
    """The point picker never confirms the hovered control."""

    def __init__(self, reason=None):
        super().__init__()
        self.reason = reason

    def confirm(self, guest, application, node, deadline, inventory=None):
        self.preparations.append("inspect")
        if self.reason is not None:
            wait_evidence(self.reason)
        return False


class FailureEvidenceContracts(unittest.TestCase):
    """A case that spends its deadline is reported with the wait that spent it."""

    def test_a_case_that_spent_its_deadline_still_captures_its_failure_evidence(self):
        # Regression for mutator/window-control and desktop/application-shortcuts: a wait spending
        # the whole case deadline left no remaining budget for failure capture to retain client
        # evidence.
        world = RuntimeGuest()
        with tempfile.TemporaryDirectory() as directory:
            world.work = Path(directory)
            with self.assertRaises(OperationExpired) as failed, operation_scope(world.deadline(1)):
                with scenario_context(world, ScenarioResources.SHORTCUTS) as context:
                    context.observations.wait(world.outcome, deadline=world.deadline(5))
            self.assertTrue((world.work / "shortcut-failure-ui.json").exists())
        notes = "\n".join(failed.exception.__notes__)
        self.assertNotIn("failure capture was unavailable", notes)
        self.assertNotIn("Shortcut failure ui was unavailable", notes)
        # The wait that spent the deadline is named before anything else.
        self.assertRegex(failed.exception.__notes__[0],
                         r"^while waiting for ControlFlags of fixture button 'Capture' \(outcome wait, ")
        self.assertEqual(world.inputs, [])

    def test_a_refused_press_is_reported_with_its_last_refusal(self):
        # desktop/printing: 450 rounds of placement and point
        # confirmation, each refused, were reported only as the pointer read
        # that happened to hold the last tenth of a second.
        for reason, evidence in ((None, "the point picker did not confirm the hovered control"),
                                 ("sources differ", "sources differ")):
            with self.subTest(reason=reason):
                world = RefusingGuest(reason)
                with self.assertRaises(OperationExpired) as failed:
                    world.perform()
                self.assertEqual(world.inputs, [])
                notes = [note for note in failed.exception.__notes__
                         if "to be confirmed under the pointer" in note]
                self.assertEqual(len(notes), 1, failed.exception.__notes__)
                self.assertRegex(notes[0], r"^while waiting for fixture button 'Capture' to be confirmed "
                                           r"under the pointer \(press preparation wait, ")
                self.assertTrue(notes[0].endswith("; last evidence: " + evidence), notes[0])

    def test_a_control_that_never_appears_is_reported_with_what_the_inventory_held(self):
        world = RuntimeGuest()
        missing = Selector("fixture", "button", "Absent", window=7, observation=world.token,
                           session="session-one")
        navigator = Navigator(lambda deadline: semantic_ui_inventory(world, within_seconds=deadline.remaining),
                              observation=world.token)
        with self.assertRaises(OperationExpired) as failed:
            navigator.control(missing, world.deadline(1), enabled=True)
        self.assertRegex(failed.exception.__notes__[-1],
                         r"^while waiting for fixture button 'Absent' \(semantic UI wait, .*\); last evidence: "
                         r"1 fixture source\(s\), complete; none holds the button 'Absent' "
                         r"\(it held \d+ control\(s\); its buttons: .+\)$")
