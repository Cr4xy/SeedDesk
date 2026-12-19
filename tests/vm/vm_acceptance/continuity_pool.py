"""Runner custody for explicitly transferred, already-acquired fixture resources."""
from dataclasses import dataclass
from threading import RLock
import uuid

from .application_operations import ApplicationInstance, ApplicationObserver, ProcessIdentity
from .continuity_fixtures import ContinuityKind, OwnedFixtureRef
from .native_leases import NativeLeaseRecord, retain_native_peers
from .operation import StaleObservation, operation_scope
from .scenario_transport import AccessPurpose, transport_access
from .ui_outcomes import WindowRef


@dataclass
class _ContinuityEntry:
    fixture: object
    reference: OwnedFixtureRef
    instance: ApplicationInstance
    lease: object
    terminal: object = None
    ended: frozenset = frozenset()
    finished: bool = False


class ContinuityFacade:
    """Only declared exports and issued current-case inputs are accessible."""

    __slots__ = ("__binding",)

    def __init__(self, binding):
        self.__binding = binding

    def retain(self, fixture: str, owner, *, deadline):
        return self.__binding.retain(fixture, owner, deadline)

    def window(self, reference: OwnedFixtureRef, *, deadline):
        return self.__binding.window(reference, deadline)

    def finish(self, reference: OwnedFixtureRef, *, deadline):
        self.__binding.finish(reference, deadline)


class _ContinuityCase:
    def __init__(self, pool, case, ledger, native, bridge, arguments):
        self.pool, self.case, self.ledger = pool, case, ledger
        self.native, self.bridge = native, bridge
        self.inputs = dict(zip(case.requires, arguments))
        self.exports = {}
        self.accepted = False
        self.live = True
        self.due = {}
        self.native_claimed = False
        self.dependents_attempted = set()

    def bind_bridge(self, bridge):
        self.bridge = bridge
        for fixture, reference in self.inputs.items():
            if fixture in self.pool.kinds:
                entry = self.pool._issued(fixture, reference)
                if entry.terminal is not None:
                    bridge.bind_terminal_record(entry.terminal, borrowed=True)

    def checkpoint_inputs(self):
        if self.bridge is None:
            return
        for fixture, reference in self.inputs.items():
            if fixture in self.pool.kinds:
                entry = self.pool._issued(fixture, reference)
                if entry.terminal is not None and not entry.finished:
                    entry.terminal = self.bridge.terminal_custody_record(entry.terminal.terminal)

    def check(self, *, cleanup=False):
        self.ledger._admit() if cleanup else self.ledger.assert_accepted()
        self.pool._check()
        if not self.live or self.pool.active is not self:
            raise StaleObservation("the continuity facade belongs to an ended case")

    def _input(self, reference):
        if type(reference) is not OwnedFixtureRef:
            raise TypeError("continuity access requires an issued fixture reference")
        matches = [fixture for fixture, value in self.inputs.items() if value is reference]
        if len(matches) != 1:
            raise StaleObservation("this case did not declare that continuity resource input")
        return self.pool._issued(matches[0], reference)

    def retain(self, name, owner, deadline):
        invocation = self.ledger._begin()
        try:
            self.pool._check()
            if not self.live or self.pool.active is not self:
                raise StaleObservation("continuity export belongs to an ended case")
            choices = [fixture for fixture in self.case.provides
                       if fixture in self.pool.kinds and fixture.value == name]
            if type(name) is not str or len(choices) != 1:
                raise ValueError("this case did not declare that resource export")
            fixture = choices[0]
            if fixture in self.exports:
                raise RuntimeError("a continuity resource can be reserved only once")
            instance = owner.instance if type(owner) is WindowRef else owner
            if type(instance) is not ApplicationInstance:
                raise TypeError("continuity export requires its owned application incarnation")
            with transport_access(self.pool.guest, AccessPurpose.OBSERVATION, owner=self.ledger), \
                    operation_scope(deadline, guest=self.pool.guest):
                self.native.require(instance, deadline)
                record = self.native.transfer_record(instance)
                terminal = None
                kind = self.pool.kinds[fixture]
                if kind is ContinuityKind.TERMINAL:
                    if type(owner) is not WindowRef:
                        raise TypeError("terminal continuity requires its attached window")
                    terminal = self.bridge.transfer_terminal_record(owner)
                key = (record.session, record.serial)
                if any((value[1].session, value[1].launch_serial) == key
                       for value in self.exports.values()):
                    raise RuntimeError("one native lifetime cannot back two fixture exports")
                reference = OwnedFixtureRef(kind, uuid.uuid4().hex)
                self.exports[fixture] = (reference, instance, terminal)
            self.ledger._complete(invocation)
            return reference
        except BaseException as error:
            self.ledger._fail(invocation, error)
            raise

    def window(self, reference, deadline):
        invocation = self.ledger._begin()
        try:
            self.pool._check()
            if not self.live or self.pool.active is not self:
                raise StaleObservation("continuity access belongs to an ended case")
            entry = self._input(reference)
            if entry.finished or entry.instance.window is None:
                raise StaleObservation("the continuity resource has no live owned window")
            with transport_access(self.pool.guest, AccessPurpose.OBSERVATION, owner=self.ledger), \
                    operation_scope(deadline, guest=self.pool.guest):
                snapshot = self.native.read(deadline)
                if self.pool.observer.from_snapshot(entry.instance, snapshot) is None:
                    raise StaleObservation("the retained continuity window is no longer mapped")
            self.ledger._complete(invocation)
            # The immutable incarnation is data, not an old case capability.
            # Actual focus/value/input readiness is rechecked by the executor.
            return WindowRef(entry.instance)
        except BaseException as error:
            self.ledger._fail(invocation, error)
            raise

    def finish(self, reference, deadline):
        invocation = self.ledger._begin()
        try:
            self.pool._check()
            if not self.live or self.pool.active is not self:
                raise StaleObservation("continuity completion belongs to an ended case")
            entry = self._input(reference)
            if self.pool.last_use[entry.fixture] != self.case.case_id:
                raise RuntimeError("a continuity resource still has a later declared consumer")
            if entry.finished:
                raise RuntimeError("the continuity resource already finished")
            terminal = (self.bridge.terminal_custody_record(entry.terminal.terminal)
                        if entry.terminal is not None else None)
            extra = (() if terminal is None else (ProcessIdentity(
                terminal.receipt.shell.pid, terminal.receipt.shell.start_ticks),))
            with transport_access(self.pool.guest, AccessPurpose.OBSERVATION, owner=self.ledger), \
                    operation_scope(deadline, guest=self.pool.guest):
                reaped = self.native.await_retained_reaped(
                    NativeLeaseRecord.of(entry.lease, set(entry.ended)), deadline, additional=extra)
                if terminal is not None:
                    entry.terminal = self.bridge.finish_terminal_record(terminal, deadline)
                entry.ended = reaped
                entry.finished = True
            self.ledger._complete(invocation)
        except BaseException as error:
            self.ledger._fail(invocation, error)
            raise


class RunFixturePool:
    """One plan owns resource records; no previous case wrapper is retained."""

    def __init__(self, guest, plan):
        from .scenario_graph import VM_FIXTURE_SPECS, resource_lifetime_violation
        self.guest, self.plan = guest, plan
        self.kinds = {fixture: VM_FIXTURE_SPECS[fixture].resource_kind
                      for case in plan.cases for fixture in (*case.requires, *case.provides)
                      if VM_FIXTURE_SPECS[fixture].resource_kind is not None}
        self.last_use = {}
        self.producer = {}
        for index, case in enumerate(plan.cases):
            for fixture in case.provides:
                if fixture in self.kinds:
                    if fixture in self.producer:
                        raise ValueError("continuity has two declared producers")
                    self.producer[fixture] = (index, case.case_id)
                    self.last_use[fixture] = case.case_id
            for fixture in case.requires:
                if fixture in self.kinds:
                    if fixture not in self.producer:
                        raise ValueError("continuity consumer precedes its declared producer")
                    self.last_use[fixture] = case.case_id
        # One owner for the span rule: an ordering chooses a linearization by
        # asking the same question before it moves anything.
        violation = resource_lifetime_violation(plan.cases)
        if violation is not None:
            raise ValueError(violation)
        self.token = guest.observation_authority.capture() if self.kinds else None
        self.observer = ApplicationObserver(guest) if self.kinds else None
        self.entries = {}
        self.active = None
        self.aborted = False
        self.closed = False
        self._lock = RLock()
        self._next_case = 0
        self.cleanup_deadline = None

    def _check(self):
        if self.closed:
            raise StaleObservation("the continuity fixture plan has ended")
        if self.token is not None:
            self.token.check()

    def __enter__(self):
        self._check()
        return self

    def __exit__(self, kind, error, traceback):
        self.closed = True
        if self.entries:
            problem = RuntimeError("continuity resources remain unretired; Guest teardown retains responsibility")
            if error is not None:
                error.add_note(str(problem))
            else:
                raise problem

    def enter_case_scope(self, case):
        self._check()
        if self.kinds and (self.active is not None or self._next_case >= len(self.plan.cases)
                           or self.plan.cases[self._next_case] is not case):
            raise StaleObservation("the outer case scope is not the next declared case")
        self.cleanup_deadline = None

    def abort_scope(self, case, failure):
        if not self.entries:
            return
        from .scenario_runtime import _retire_continuity_after_scope
        try:
            _retire_continuity_after_scope(self, case, self.cleanup_deadline)
        except BaseException as error:
            failure.add_note("outer case scope continuity retirement also failed: " + str(error))
            for note in getattr(error, "__notes__", ()):
                failure.add_note(note)

    def _issued(self, fixture, reference):
        self._check()
        entry = self.entries.get(fixture)
        if entry is None or entry.reference is not reference:
            raise StaleObservation("the runner did not issue that resource to this fixture edge")
        return entry

    def bind_case(self, case, ledger, native, bridge, arguments):
        self._check()
        if not self.kinds:
            return None
        if (self.active is not None or self._next_case >= len(self.plan.cases)
                or self.plan.cases[self._next_case] is not case):
            raise StaleObservation("continuity case is not the current declared plan member")
        binding = _ContinuityCase(self, case, ledger, native, bridge, arguments)
        self.active = binding
        return binding

    def session_restarted(self):
        self._check()
        if (any(not entry.finished or not entry.lease.births <= entry.ended
                or entry.terminal is not None and entry.terminal.profile_pending
                for entry in self.entries.values())
                or self.active is not None and self.active.exports):
            raise StaleObservation("a desktop restart cannot preserve a live continuity fixture")
        # Before the first resource exists (or after final use), the trusted
        # restart acknowledgement may start a new broker observation lifetime.
        self.observer = ApplicationObserver(self.guest)

    def ingest(self, snapshot, deadline):
        self._check()
        if not self.kinds:
            return
        snapshot = self.observer.accept_snapshot(snapshot, deadline)
        retain_native_peers({(entry.lease.session, entry.lease.serial): entry.lease
                             for entry in self.entries.values() if not entry.finished}, snapshot, self.observer)

    def accept_plain(self, case, result):
        case.returned_fixtures(result)
        if self.kinds:
            if self.entries or self.plan.cases[self._next_case] is not case:
                raise StaleObservation("raw execution cannot cross a retained resource lifetime")
            self._next_case += 1

    def accept_result(self, case, result):
        values = case.returned_fixtures(result)
        if not self.kinds:
            return
        binding = self.active
        if binding is None or binding.case is not case:
            raise StaleObservation("continuity return belongs to another invocation")
        binding.check()
        invocation = binding.ledger._begin()
        try:
            with self._lock:
                self._check()
                expected = {fixture for fixture in case.provides if fixture in self.kinds}
                if set(binding.exports) != expected:
                    raise RuntimeError("the case did not reserve exactly its declared resource outputs")
                pending = []
                for fixture in expected:
                    reference, instance, _ = binding.exports[fixture]
                    if values[fixture] is not reference or fixture in self.entries:
                        raise StaleObservation("the case returned an unissued or repeated continuity reference")
                    native = binding.native.transfer_record(instance)
                    terminal = (binding.bridge.transfer_terminal_record(WindowRef(instance))
                                if reference.kind is ContinuityKind.TERMINAL else None)
                    pending.append((fixture, reference, instance, native, terminal))
                binding.checkpoint_inputs()
                staged = {fixture: _ContinuityEntry(fixture, reference, instance,
                    native.lease(), terminal, native.ended)
                    for fixture, reference, instance, native, terminal in pending}
                # Publish cleanup custody before detaching either producer.
                # If cancellation interrupts the in-memory moves, these refs
                # are not accepted and cleanup merges any retained local copy.
                self.entries.update(staged)
                binding.bridge.detach_terminal_records(tuple(value[4] for value in pending if value[4] is not None))
                binding.native.detach_records(tuple(value[3] for value in pending))
                binding.ledger._complete(invocation)
                binding.accepted = True
        except BaseException as error:
            binding.ledger._fail(invocation, error)
            raise

    def prepare_cleanup(self, binding, *, failed):
        if binding is None:
            return
        binding.check(cleanup=True)
        self.aborted |= failed or not binding.accepted
        binding.due.update({fixture: entry for fixture, entry in self.entries.items()
                            if self.aborted or self.last_use[fixture] == binding.case.case_id})

    def retire_dependents(self, binding, deadline):
        binding.check(cleanup=True)
        failures = []
        for entry in binding.due.values():
            if entry.fixture in binding.dependents_attempted:
                continue
            binding.dependents_attempted.add(entry.fixture)
            if not entry.finished and entry.terminal is not None and entry.terminal.profile_pending:
                try:
                    deadline.check("retiring the due terminal allocation")
                    if binding.bridge is None:
                        if entry.terminal.profile_pending:
                            raise RuntimeError("due terminal profile retirement has no constructed driver")
                    else:
                        binding.bridge.bind_terminal_record(entry.terminal, borrowed=False)
                        binding.bridge.retire_terminal_record(entry.terminal, deadline)
                        entry.terminal = binding.bridge.terminal_custody_record(entry.terminal.terminal)
                except BaseException as error:
                    failures.append(error)
        if failures:
            first = failures[0]
            for error in failures[1:]:
                first.add_note("another terminal fixture retirement failed: " + str(error))
            raise first

    def claim_native_retirement(self, binding, native=None):
        binding.check(cleanup=True)
        records = tuple(NativeLeaseRecord.of(entry.lease, set(entry.ended),
                                             entry.ended if entry.finished else frozenset())
                        for entry in binding.due.values())
        (binding.native if native is None else native).admit_retirement(records)
        binding.native_claimed = True
        for fixture in binding.due:
            del self.entries[fixture]
        binding.due.clear()

    def end_case(self, binding):
        if binding is not None:
            binding.live = False
            self.active = None
            self._next_case += 1
