"""Case-owned native launches, independent of mapping and UI readiness."""
from dataclasses import dataclass, field

from .application_operations import ApplicationInstance, ApplicationObserver
from .native_processes import native_process_status
from .operation import StaleObservation
from .scheduling import DelayLane, sleep_for
from .ui_outcomes import AllOf, NewApplication, receiver_references


@dataclass
class _NativeLease:
    application: str
    session: str
    serial: int
    births: set = field(default_factory=set)
    windows: set = field(default_factory=set)
    borrowed: frozenset = frozenset()


@dataclass(frozen=True)
class NativeLeaseRecord:
    """Private transfer data; no case ledger, Guest, watch or deadline escapes."""

    application: str
    session: str
    serial: int
    births: frozenset
    windows: frozenset
    borrowed: frozenset
    ended: frozenset
    reaped: frozenset = frozenset()

    @classmethod
    def of(cls, lease, ended, reaped=frozenset()):
        return cls(lease.application, lease.session, lease.serial,
                   frozenset(lease.births), frozenset(lease.windows), lease.borrowed,
                   frozenset(lease.births & ended), frozenset(lease.births & reaped))

    def lease(self):
        return _NativeLease(self.application, self.session, self.serial,
                            set(self.births), set(self.windows), self.borrowed)


def retain_native_peers(leases, snapshot, observer):
    """Accumulate births only on already-owned canonical launch serials."""
    for key, lease in leases.items():
        if key[0] != snapshot["session_id"]:
            continue
        launch = next((row for row in snapshot["launches"] if row["serial"] == key[1]), None)
        if launch is not None:
            root = observer.process(launch)
            if root is not None and root not in lease.borrowed:
                lease.births.add(root)
        for row in snapshot["windows"]:
            if row.get("launch_serial") != key[1]:
                continue
            lease.windows.add(row["id"])
            peer = observer.process(row, field="client_process")
            if peer is not None and peer not in lease.borrowed:
                lease.births.add(peer)


class NativeLaunchWatch:
    """Private trigger reservation; observing a window alone cannot create it."""

    def __init__(self, tracker, application, baseline, deadline):
        self._tracker = tracker
        self.application = application
        self.session = baseline["session_id"]
        self.excluded = frozenset(row["serial"] for row in baseline["launches"])
        self.borrowed = frozenset(
            process for row in baseline["launches"]
            if (process := ApplicationObserver.process(row)) is not None) | frozenset(
            process for row in baseline["windows"]
            if (process := ApplicationObserver.process(row, field="client_process")) is not None)
        self.started = False
        self.serial = None
        self.problem = None
        self.completed = False
        self.deadline = deadline

    def dispatching(self):
        self._tracker._watch(self)
        self.deadline.check("authorizing the one native launch trigger")
        if self.started:
            raise RuntimeError("the native launch trigger was already consumed")
        self.started = True

    def await_instance(self, *, deadline, require_window=True):
        """Await the launch's instance (and mapped window unless require_window=False), never
        keyboard focus: desktop shortcuts get focus on arrival, while program-requested launches get
        it only within FOREGROUND_LAUNCH_MICROS (crates/seeddesk-desktop/src/desktop/foreground.rs)
        unless explicitly given via GiveKeyboard.
        """
        self._tracker._watch(self)
        if not self.started:
            raise RuntimeError("the native launch trigger has not been consumed")
        while True:
            snapshot = self._tracker.read(deadline)
            if self.serial is not None:
                found = self._tracker.observer.candidates(snapshot, self.application,
                    excluding=frozenset(row["serial"] for row in snapshot["launches"]
                                        if row["serial"] != self.serial),
                    require_window=require_window)
                if found:
                    self.completed = True
                    return found[0]
            self._tracker._pause(deadline)


class NativeLeaseTracker:
    """Only acquired launch lineages authorize normal exit waits or signals."""

    def __init__(self, guest, ledger, token, *, continuity=None):
        self.guest, self.ledger, self.token = guest, ledger, token
        self.observer = ApplicationObserver(guest)
        self._watches = []
        self._leases = {}
        self._retired = False
        self.retirement = ()
        self._ended = set()
        self._reaped = set()
        self._retirement_complete = False
        if continuity is not None:
            from .continuity_pool import RunFixturePool
            if type(continuity) is not RunFixturePool:
                raise TypeError("native continuity requires the runner's closed pool")
            continuity._check()
        self._continuity = continuity
        self._transferred = set()

    @property
    def has_continuity(self):
        return self._continuity is not None

    def _check(self, *, retired=False):
        self.ledger._admit()
        self.token.check()
        if self._retired and not retired:
            raise StaleObservation("the native lease tracker has retired")

    def _watch(self, watch):
        self._check()
        if not any(item is watch for item in self._watches):
            raise StaleObservation("the native launch watch belongs to another case")
        if watch.problem is not None:
            raise StaleObservation(watch.problem)

    @staticmethod
    def _pause(deadline):
        deadline.check("waiting for the owned native lifetime")
        sleep_for(min(.1, deadline.remaining), lane=DelayLane.OBSERVATION,
                  clock=deadline.clock, deadline=deadline)

    def begin(self, application, baseline, deadline):
        self._check()
        deadline.check("reserving the native launch baseline")
        if type(application) is not str or not application:
            raise TypeError("a native launch needs its declared application")
        self.observer.accept_snapshot(baseline, deadline)
        watch = NativeLaunchWatch(self, application, baseline, deadline)
        self._watches.append(watch)
        return watch

    def dispatch(self, outcome, baseline, deadline):
        """Called only after the real input permit has been consumed."""
        self._check()
        receiver_references(outcome)  # Validate the closed, bounded algebra.
        pending = [outcome]
        applications = []
        while pending:
            value = pending.pop()
            if type(value) is AllOf:
                pending.extend(value.outcomes)
            elif type(value) is NewApplication and value.application not in applications:
                applications.append(value.application)
        watches = tuple(self.begin(application, baseline.desktop, deadline) for application in applications)
        for watch in watches:
            watch.dispatching()
        return watches

    def complete(self, watches, evidence):
        self._check()
        for watch in watches:
            self._watch(watch)
            matches = [instance for instance in evidence.applications
                       if instance.application == watch.application]
            if (watch.serial is None or len(matches) != 1 or
                    (matches[0].session, matches[0].launch_serial) != (watch.session, watch.serial)):
                raise StaleObservation("the completed launch differs from its acquired native lineage")
        for watch in watches:
            watch.completed = True

    def ingest(self, value, deadline):
        self._check()
        if self._continuity is not None:
            self._continuity.ingest(value, deadline)
        value = self.observer.accept_snapshot(value, deadline)
        failures = []
        for watch in self._watches:
            if not watch.started or watch.completed or watch.session != value["session_id"]:
                continue
            launches = [row for row in value["launches"]
                        if row["application_id"] == watch.application
                        and row["serial"] not in watch.excluded]
            if len(launches) > 1:
                watch.problem = "more than one new canonical launch matches the native acquisition"
            elif launches:
                serial = launches[0]["serial"]
                if watch.serial is not None and watch.serial != serial:
                    watch.problem = "the acquired native launch was replaced by another serial"
                else:
                    watch.serial = serial
                    key = (watch.session, serial)
                    self._leases.setdefault(key, _NativeLease(watch.application, *key,
                                                             borrowed=watch.borrowed))
            if watch.problem is not None:
                failures.append(watch.problem)
        # Once acquired, the serial remains owned even after the launch
        # operation completes. Later peers never replace prior retained births.
        retain_native_peers(self._leases, value, self.observer)
        if failures:
            raise StaleObservation("; ".join(dict.fromkeys(failures)))
        return value

    def read(self, deadline):
        self._check()
        deadline.check("reading canonical native ownership")
        return self.ingest(self.guest.observe_desktop(), deadline)

    def require(self, instance, deadline):
        self._check()
        if type(instance) is not ApplicationInstance:
            raise TypeError("native ownership requires an actual application incarnation")
        instance.check(self.guest)
        if instance.observation != self.token:
            raise StaleObservation("native ownership belongs to another Guest epoch")
        self.read(deadline)
        lease = self._leases.get((instance.session, instance.launch_serial))
        if (lease is None or lease.application != instance.application
                or instance.window is not None and instance.window not in lease.windows):
            raise StaleObservation("the case did not acquire this native launch")
        for birth in (instance.process, instance.client_process):
            if birth is not None and birth not in lease.births:
                raise StaleObservation("the native process was not acquired by this case")
        return lease

    def await_exit(self, instance, deadline):
        lease = self.require(instance, deadline)
        if not lease.births:
            raise RuntimeError("the acquired native launch has no observed process birth")
        while True:
            self._check()
            statuses = native_process_status(self.guest, lease.births, deadline=deadline)
            errors = [row for row in statuses if row.state == "error"]
            if errors:
                raise RuntimeError("native exit observation failed: " + "; ".join(row.reason for row in errors))
            if all(row.state in {"gone", "replaced"} for row in statuses):
                self._ended.update(row.process for row in statuses)
                return
            self._pause(deadline)

    def session_restarted(self):
        self._check()
        if self._continuity is not None:
            self._continuity.session_restarted()
        # A new broker session cannot revive old ordinary identity. Retained
        # births remain solely for retirement under this same Guest epoch.
        self.observer = ApplicationObserver(self.guest)

    def await_retained_reaped(self, record, deadline, *, additional=()):
        """Verify retirement only for the exact retained births (plus a terminal's separate Bash
        birth); never adopt arbitrary descendants or a replacement broker's apps.
        """
        self._check()
        if type(record) is not NativeLeaseRecord or not record.births:
            raise TypeError("native retirement requires a retained nonempty lifetime record")
        births = record.births | frozenset(additional)
        while True:
            self._check()
            statuses = native_process_status(self.guest, births, deadline=deadline, require_reaped=True)
            if any(row.state == "error" for row in statuses):
                raise RuntimeError("the retained native birth's disappearance could not be observed")
            if all(row.state in {"gone", "replaced"} for row in statuses):
                self._ended.update(record.births)
                self._reaped.update(record.births)
                return frozenset(row.process for row in statuses)
            self._pause(deadline)

    def require_ended(self, instance):
        self._check(retired=True)
        if type(instance) is not ApplicationInstance:
            raise TypeError("native completion requires an actual application incarnation")
        instance.check(self.guest)
        if instance.observation != self.token:
            raise StaleObservation("native completion belongs to another Guest epoch")
        lease = self._leases.get((instance.session, instance.launch_serial))
        if (lease is None or lease.application != instance.application or not lease.births
                or instance.window is not None and instance.window not in lease.windows
                or not lease.births <= self._ended):
            raise RuntimeError("the owned native writer is not proven ended")

    def require_retired(self):
        """Restoration also covers acquired writers never returned to a fixture."""
        self._check(retired=True)
        births = {birth for lease in self._leases.values() for birth in lease.births}
        if (self._transferred or not self._retired or not self._retirement_complete
                or not births <= self._ended):
            raise RuntimeError("the case's native writers are not all proven retired")

    def transfer_record(self, instance):
        """Preview one already-verified acquisition during runner sealing."""
        self._check()
        if type(instance) is not ApplicationInstance:
            raise TypeError("native transfer requires its acquired application incarnation")
        instance.check(self.guest)
        key = (instance.session, instance.launch_serial)
        lease = self._leases.get(key)
        watches = [watch for watch in self._watches
                   if (watch.session, watch.serial) == key and watch.started]
        if (instance.observation != self.token or lease is None or not lease.births
                or lease.application != instance.application
                or instance.window is not None and instance.window not in lease.windows
                or not watches or any(not watch.completed or watch.problem for watch in watches)
                or any(birth is not None and birth not in lease.births
                       for birth in (instance.process, instance.client_process))):
            raise StaleObservation("only a completed, already-acquired native lifetime can transfer")
        return NativeLeaseRecord.of(lease, self._ended, self._reaped)

    def detach_records(self, records):
        """Runner commit after all exports validate; this method performs no IO."""
        self._check()
        keys = [(record.session, record.serial) for record in records]
        if len(keys) != len(set(keys)) or any(
                type(record) is not NativeLeaseRecord
                or self._leases.get(key) is None
                or NativeLeaseRecord.of(self._leases[key], self._ended, self._reaped) != record
                for key, record in zip(keys, records)):
            raise StaleObservation("native transfer changed before its atomic seal")
        for key in keys:
            del self._leases[key]
            self._transferred.add(key)

    def admit_retirement(self, records):
        """Move runner-issued due records into this one native cleanup batch."""
        self._check()
        for record in records:
            if type(record) is not NativeLeaseRecord:
                raise TypeError("native retirement accepts only a sealed lifetime record")
            key = (record.session, record.serial)
            current = self._leases.get(key)
            if current is not None and (current.application != record.application
                    or current.borrowed != record.borrowed):
                raise StaleObservation("a native lifetime has conflicting retirement custody")
        for record in records:
            key = (record.session, record.serial)
            current = self._leases.get(key)
            if current is None:
                self._leases[key] = record.lease()
            else:
                # An interrupted seal may leave both copies. Merge the one
                # canonical lineage into one batch, never signal it twice.
                current.births.update(record.births)
                current.windows.update(record.windows)
            self._ended.update(record.ended)
            self._reaped.update(record.reaped)
            self._transferred.discard(key)

    def retire(self, deadline):
        self._check()
        failures = []
        try:
            if (any(not lease.births or not lease.births <= self._reaped for lease in self._leases.values())
                    or any(w.started and (w.session, w.serial) not in self._leases for w in self._watches)):
                try:
                    self.read(deadline)
                except Exception as error:
                    failures.append(error)
            unresolved = [watch for watch in self._watches
                          if watch.started and (watch.serial is None or watch.problem is not None)]
            if unresolved:
                failures.append(RuntimeError(
                    "a dispatched native acquisition remains unresolved; Guest teardown retains responsibility"))
            if any(not lease.births for lease in self._leases.values()):
                failures.append(RuntimeError(
                    "an acquired launch never exposed an owned native birth; canonical absence is not process-exit proof"))
            births = tuple(dict.fromkeys(birth for lease in self._leases.values()
                                         for birth in lease.births if birth not in self._reaped))
            if births:
                try:
                    self.token.check()
                    deadline.check("starting reserved native retirement")
                    self.retirement = native_process_status(self.guest, births, deadline=deadline, terminate=True)
                    self._ended.update(row.process for row in self.retirement
                                       if row.state in {"gone", "replaced"})
                    for row in self.retirement:
                        if row.state not in {"gone", "replaced"}:
                            failures.append(RuntimeError(f"native process retirement {row.state}: {row.reason}"))
                except Exception as error:
                    failures.append(error)
        finally:
            self._retired = True
        if failures:
            error = RuntimeError("native lease retirement was incomplete")
            for failure in failures:
                error.add_note(str(failure))
            raise error
        self._retirement_complete = True
