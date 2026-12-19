"""Canonical application lineage separate from launch input: a new serial after a menu request
proves a new launch (the protocol cannot attribute concurrent launches), and PID reuse, old windows,
or old controls cannot substitute.
"""
from __future__ import annotations

from dataclasses import dataclass
from collections import Counter
from contextlib import contextmanager
import shlex

from .journal import journal_record
from .operation import Deadline, ObservationToken, StaleObservation
from .semantic_operations import ChangedProvider, Selector


class AmbiguousApplication(RuntimeError):
    """More than one canonical instance satisfies the requested observation."""


def new_journal_lines(before: str, after: str) -> str:
    """Return journal lines added since before, using multiset counts so repeated identical records
    and trimmed old history never turn an existing line into new evidence.
    """
    old = Counter(before.splitlines())
    new = []
    for line in after.splitlines():
        if old[line]:
            old[line] -= 1
        else:
            new.append(line)
    return "\n".join(new)


@dataclass(frozen=True)
class ProcessIdentity:
    pid: int
    start_ticks: int

    def __post_init__(self):
        if type(self.pid) is not int or self.pid <= 0 or type(self.start_ticks) is not int or self.start_ticks < 0:
            raise ValueError("process identity requires a positive PID and nonnegative birth ticks")

    def require_current(self, guest: object) -> None:
        # Read state and birth ticks (fields 1 and 20 after the last ')' in comm) via shell tools
        # instead of python3, saving ~20 ms per bracketed check (~660 ms per chain).
        result = guest.ssh(f"sed 's/.*) //' /proc/{self.pid}/stat | cut -d' ' -f1,20", check=False)
        fields = result.stdout.split()
        if (result.returncode != 0 or len(fields) != 2 or len(fields[0]) != 1
                or fields[0] in {"Z", "X", "x"} or fields[1] != str(self.start_ticks)):
            raise ChangedProvider("the observed application process exited or its PID was reused")

    @contextmanager
    def checked(self, guest: object):
        self.require_current(guest)
        yield self
        self.require_current(guest)


@dataclass(frozen=True)
class ApplicationInstance:
    application: str
    session: str
    launch_serial: int
    process: ProcessIdentity | None
    window: int | None
    observation: ObservationToken
    rectangle: tuple[int, int, int, int] | None = None
    focused: bool = False
    client_process: ProcessIdentity | None = None

    def check(self, guest: object) -> None:
        self.observation.check()
        if getattr(guest, "observation_authority", None) is not self.observation.authority:
            raise StaleObservation("application evidence belongs to another guest")

    def selector(self, role: str, label: str) -> Selector:
        self.observation.check()
        if self.window is None:
            raise ValueError("a headless launch has no semantic window controls")
        return Selector(self.application, role, label, window=self.window,
                        observation=self.observation, session=self.session,
                        from_observation=True)

    def has_new_client_record(self, before: str, after: str) -> bool:
        """Supplementary journal assertion only; canonical peer evidence owns identity. Never derive
        client_process from legacy numeric journal PIDs, which cannot establish process birth.
        """
        self.observation.check()
        if self.client_process is None:
            return False
        for line in new_journal_lines(before, after).splitlines():
            record = journal_record(line)
            fields = record.get("fields", {}) if record is not None else {}
            if (fields.get("event") != "wayland_client_connected"
                    or fields.get("application_id") != f'Some("{self.application}")'
                    or fields.get("pid") != self.client_process.pid
                    or (self.process is not None and fields.get("launch_pid") != f"Some({self.process.pid})")):
                continue
            return True
        return False

    @contextmanager
    def process_scope(self, guest: object):
        self.check(guest)
        if self.process is None:
            raise ChangedProvider("the canonical launch has no current root process identity")
        with self.process.checked(guest) as process:
            yield process
            self.check(guest)
        self.check(guest)

    @contextmanager
    def client_scope(self, guest: object):
        self.check(guest)
        if self.client_process is None:
            raise ChangedProvider("the canonical window has no current native client process identity")
        with self.client_process.checked(guest) as process:
            yield process
            self.check(guest)
        self.check(guest)


class ApplicationObserver:
    """Own one complete baseline and reject identity reuse during observation."""

    def __init__(self, guest: object):
        self.guest = guest
        self.observation = guest.observation_authority.capture()
        self.session: str | None = None
        self.launches: dict[int, tuple[str, ProcessIdentity | None]] = {}
        self.windows: dict[int, tuple[str | None, int | None]] = {}
        self.clients: dict[int, ProcessIdentity] = {}
        self._snapshot: dict | None = None

    def read(self, deadline: Deadline) -> dict:
        self.observation.check()
        deadline.check("reading canonical application lineage")
        value = self.guest.observe_desktop()
        return self.accept_snapshot(value, deadline)

    def accept_snapshot(self, value: dict, deadline: Deadline) -> dict:
        self.observation.check()
        deadline.check("receiving canonical application lineage")
        if value.get("schema") != 1 or not isinstance(value.get("session_id"), str) or not value["session_id"]:
            raise ValueError("canonical application observation has no supported session identity")
        for kind in ("launches", "windows"):
            records = value.get(kind)
            if (not isinstance(records, list) or value.get(f"{kind}_complete") is not True
                    or type(value.get(f"{kind}_total")) is not int
                    or value[f"{kind}_total"] != len(records)):
                raise ValueError(f"canonical application observation has incomplete {kind}")
        if self.session is None:
            self.session = value["session_id"]
        elif self.session != value["session_id"]:
            raise ChangedProvider("the broker session changed while observing application lineage")
        current_launches = {}
        for launch in value["launches"]:
            serial, application = launch.get("serial"), launch.get("application_id")
            if type(serial) is not int or serial <= 0 or not isinstance(application, str) or not application or serial in current_launches:
                raise ValueError("canonical application observation has invalid launch identities")
            process = self.process(launch)
            known = self.launches.get(serial)
            if known is not None and (known[0] != application or (
                    known[1] is not None and process is not None and known[1] != process)):
                raise ChangedProvider("a canonical launch serial was reused for another application or process")
            self.launches[serial] = (application, process if process is not None else known[1] if known else None)
            current_launches[serial] = application
        current_windows = set()
        for window in value["windows"]:
            identity, application, serial = window.get("id"), window.get("application_id"), window.get("launch_serial")
            if type(identity) is not int or identity <= 0 or identity in current_windows:
                raise ValueError("canonical application observation has invalid window identities")
            current_windows.add(identity)
            if serial is not None and (type(serial) is not int or current_launches.get(serial) != application):
                raise ValueError("canonical window has no matching application launch")
            lineage = (application, serial)
            if identity in self.windows and self.windows[identity] != lineage:
                raise ChangedProvider(
                    "a canonical window identity was reused for another launch: window "
                    f"{identity} was {self.windows[identity]!r} and is now {lineage!r}")
            self.windows[identity] = lineage
            client = self.process(window, field="client_process")
            if client is not None:
                if identity in self.clients and self.clients[identity] != client:
                    raise ChangedProvider("a canonical window changed its native peer process identity")
                self.clients[identity] = client
        self._snapshot = value
        return value

    @staticmethod
    def process(launch: dict, *, field: str = "process") -> ProcessIdentity | None:
        value = launch.get(field)
        if value is None:
            return None
        if (not isinstance(value, dict) or type(value.get("pid")) is not int or value["pid"] <= 0
                or type(value.get("start_ticks")) is not int or value["start_ticks"] < 0):
            raise ValueError("canonical launch has invalid process identity")
        return ProcessIdentity(value["pid"], value["start_ticks"])

    @staticmethod
    def rectangle(window: dict | None) -> tuple[int, int, int, int] | None:
        if window is None:
            return None
        geometry = window.get("geometry")
        if not isinstance(geometry, dict) or any(type(geometry.get(key)) is not int
                for key in ("x", "y", "width", "height")):
            raise ValueError("canonical application window has no complete geometry")
        rectangle = tuple(geometry[key] for key in ("x", "y", "width", "height"))
        if rectangle[2] <= 0 or rectangle[3] <= 0:
            raise ValueError("canonical application window has invalid geometry")
        return rectangle

    def candidates(self, value: dict, application: str, *,
                   excluding: frozenset[int] = frozenset(), require_window: bool = True) -> list[ApplicationInstance]:
        self.observation.check()
        candidates = []
        for launch in value["launches"]:
            if launch["application_id"] != application or launch["serial"] in excluding:
                continue
            windows = [window for window in value["windows"] if window.get("mapped") is True
                       and window.get("launch_serial") == launch["serial"]
                       and window.get("application_id") == application]
            if not require_window:
                windows = [None]
            for window in windows:
                candidates.append(ApplicationInstance(application, value["session_id"], launch["serial"],
                                                      self.process(launch), window["id"] if window else None,
                                                      self.observation, self.rectangle(window),
                                                      window.get("focused") is True if window else False,
                                                      self.process(window, field="client_process") if window else None))
        if len(candidates) > 1:
            raise AmbiguousApplication(f"more than one {application} instance satisfies the application request")
        return candidates

    def refresh(self, instance: ApplicationInstance, deadline: Deadline) -> ApplicationInstance | None:
        instance.check(self.guest)
        return self.from_snapshot(instance, self.read(deadline))

    def from_snapshot(self, instance: ApplicationInstance, value: dict) -> ApplicationInstance | None:
        """Resolve owned instances against this observer's latest snapshot so focus comparisons
        never mix samples; this does not reserve focus for later input, which must recheck at
        dispatch.
        """
        instance.check(self.guest)
        self.observation.check()
        if value is not self._snapshot:
            raise StaleObservation("application resolution needs this observer's current canonical snapshot")
        if value["session_id"] != instance.session:
            raise ChangedProvider("application readiness belongs to another broker session")
        launch = next((launch for launch in value["launches"]
                       if launch["serial"] == instance.launch_serial), None)
        if launch is not None and launch["application_id"] != instance.application:
            raise ChangedProvider("the retained launch serial now names another application")
        window = next((window for window in value["windows"] if window["id"] == instance.window), None)
        if window is not None and (window.get("application_id") != instance.application
                                   or window.get("launch_serial") != instance.launch_serial):
            raise ChangedProvider("the retained window now names another application launch")
        if launch is None or (instance.window is not None
                              and (window is None or window.get("mapped") is not True)):
            return None
        # A live canonical connection may outlast its launch root or original
        # socket peer. Preserve explicit absence; never refill process authority
        # from the retained instance. Current process scopes require it anew.
        process = self.process(launch)
        client = self.process(window, field="client_process") if window else None
        if instance.process is not None and process is not None and process != instance.process:
            raise ChangedProvider("the retained application's canonical process birth changed")
        if instance.client_process is not None and client is not None and client != instance.client_process:
            raise ChangedProvider("the retained window's native client birth changed")
        return ApplicationInstance(instance.application, instance.session, instance.launch_serial,
                                   process, instance.window, self.observation,
                                   self.rectangle(window), window.get("focused") is True if window else False,
                                   client)
