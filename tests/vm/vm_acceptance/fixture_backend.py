from __future__ import annotations

import json

import atomic_file
from . import interactive, visual
from .application_operations import ApplicationObserver
from .operation import StaleObservation, operation_scope
from .scheduling import DelayLane, sleep_for
from .ui_outcomes import WindowRef


def equal_json(left, right) -> bool:
    if type(left) is not type(right):
        return False
    if type(left) is dict:
        return left.keys() == right.keys() and all(equal_json(value, right[key]) for key, value in left.items())
    if type(left) in (list, tuple):
        return len(left) == len(right) and all(equal_json(a, b) for a, b in zip(left, right))
    return left == right


def await_value(
    deadline, description: str, sample, *, interval: float = 0.1, lane: DelayLane = DelayLane.OBSERVATION,
    check_after: bool = True, cap_interval: bool = False, clock=None, sleep=None,
):
    sleeper = sleep_for if sleep is None else sleep
    while True:
        deadline.check(description)
        value = sample()
        if check_after:
            deadline.check(description)
        if value is not None:
            return value
        delay = min(interval, deadline.remaining) if cap_interval else interval
        if clock is None:
            sleeper(delay, lane=lane, deadline=deadline)
        else:
            sleeper(delay, lane=lane, clock=clock, deadline=deadline)


def complete_probe_terminal(
    owner, deadline, extra_record_message: str, *, finish: bool = True, retire: bool = False,
    retirement_message: str | None = None,
) -> None:
    owner.acknowledge(deadline=deadline)
    if owner.read(deadline=deadline) is not None:
        raise RuntimeError(extra_record_message)
    owner.acknowledge(deadline=deadline)
    if finish:
        owner.finish(deadline=deadline)
    if retire:
        owner.retire(deadline=deadline)
        if retirement_message is not None and (owner.retired is not True or owner.retirement is None):
            raise RuntimeError(retirement_message)


def run_probe_once(
    owner, deadline, validate, extra_record_message: str, *, business_deadline=None,
    retire: bool = True, retire_in_finally: bool = False, retire_note_prefix: str | None = None,
    retirement_message: str | None = None,
):
    active = deadline if business_deadline is None else business_deadline
    failure = None
    try:
        owner.start(deadline=active)
        result = validate(owner.read(deadline=active))
        complete_probe_terminal(
            owner, active, extra_record_message, finish=True, retire=retire and not retire_in_finally,
            retirement_message=None if retire_in_finally else retirement_message,
        )
        return result
    except BaseException as error:
        failure = error
        raise
    finally:
        if retire_in_finally:
            if retire_note_prefix is None:
                owner.retire(deadline=deadline)
            else:
                try:
                    owner.retire(deadline=deadline)
                except BaseException as cleanup_error:
                    if failure is None:
                        raise
                    failure.add_note(retire_note_prefix + type(cleanup_error).__name__)
            if failure is None and retirement_message is not None and (
                owner.retired is not True or owner.retirement is None
            ):
                raise RuntimeError(retirement_message)


def raise_cleanup_failures(
    failures: list[BaseException], *, note_prefix: str = "", note_format=str, summary: str | None = None,
) -> None:
    if not failures:
        return
    if summary is not None:
        combined = RuntimeError(summary)
        for failure in failures:
            combined.add_note(note_prefix + note_format(failure))
        raise combined
    first = failures[0]
    for error in failures[1:]:
        first.add_note(note_prefix + note_format(error))
    raise first


def run_cleanup_steps(
    steps, deadline, failures: list[BaseException] | None = None, *, reserve: int = 0, guest=None,
    catch=Exception, label_note=None, check_label: bool = False,
) -> list[BaseException]:
    errors = [] if failures is None else failures
    total = len(steps)
    for index, step in enumerate(steps):
        label, action = step if isinstance(step, tuple) else (None, step)
        try:
            share = deadline.cap(deadline.remaining / (total - index + reserve), dilate=False)
            if guest is not None:
                with operation_scope(share, guest=guest) as bound:
                    if check_label and label is not None:
                        bound.check(label)
                    action(bound)
            else:
                if check_label and label is not None:
                    share.check(label)
                action(share)
        except catch as error:
            if label_note is not None and label is not None:
                error.add_note(label_note(label, error))
            errors.append(error)
    return errors


def retire_owners(
    owners, deadline, failures: list[BaseException] | None = None, *, reserve: int = 0, force: bool = False,
    catch=BaseException, failed_owners: list | None = None,
) -> list[BaseException]:
    errors = [] if failures is None else failures
    items = list(owners)
    total = len(items)
    for index, owner in enumerate(items):
        try:
            share = deadline.cap(deadline.remaining / (total - index + reserve), dilate=False)
            owner.retire(deadline=share, force=True) if force else owner.retire(deadline=share)
        except catch as error:
            errors.append(error)
            if failed_owners is not None:
                failed_owners.append(owner)
    return errors


def retire_receivers(receivers, references, failures: list[BaseException], *, clear: bool = True) -> None:
    for reference in references:
        try:
            receivers.retire(reference)
        except Exception as error:
            failures.append(error)
    if clear:
        references.clear()


def capture_failure_notes(error: BaseException, steps, *, format_note=None) -> None:
    for label, action in steps:
        try:
            action()
        except Exception as diagnostic:
            error.add_note(f"{label}: {type(diagnostic).__name__}" if format_note is None else format_note(label, diagnostic))


def capture_ui_inventory_summary(
    guest, filename: str, deadline, *, node_fields: tuple[str, ...], within_seconds: float | None = None, capture_ui=None,
) -> str:
    reader = interactive.semantic_ui_inventory if capture_ui is None else capture_ui
    inventory = reader(guest, within_seconds=deadline.remaining if within_seconds is None else within_seconds)
    evidence = {
        "observation_metadata": {key: value for key, value in inventory.items() if key != "sources"},
        "sources": [
            {
                "application_id": source.get("application_id"),
                "window": source.get("window"),
                "status": source.get("status"),
                "nodes": [{key: node.get(key) for key in node_fields} for node in source.get("nodes", [])],
            }
            for source in inventory.get("sources", [])
        ],
    }
    atomic_file.write_text(guest.work / filename, json.dumps(evidence), encoding="utf-8")
    return filename


def capture_failure_diagnostics(
    guest, error: BaseException, deadline, *, diagnostics_file: str, frame_prefix: str | None = None,
    frame_timeout: float = 2.0, frame_reason_limit: int = 512, ui_file: str | None = None, ui_timeout: float = 3.0,
    ui_reason_limit: int = 512, initial: dict | None = None, extra_steps=(), capture_frame=None, capture_ui=None,
    detail_limit: int = 4096,
) -> dict:
    diagnostics: dict = {"failure": {"type": type(error).__name__, "detail": str(error)[:detail_limit]}}
    if initial:
        diagnostics.update(initial)
    frame_reader = visual.settle_frame if capture_frame is None else capture_frame
    ui_reader = interactive.semantic_ui_inventory if capture_ui is None else capture_ui
    with operation_scope(deadline, guest=guest):
        if frame_prefix is not None:
            try:
                frame_reader(guest, frame_prefix, lambda _: True, deadline_seconds=min(frame_timeout, deadline.remaining))
                diagnostics["frame"] = f"{frame_prefix}-0.ppm"
            except Exception as diagnostic:
                diagnostics["frame"] = {"available": False, "reason": str(diagnostic)[:frame_reason_limit]}
        if ui_file is not None:
            try:
                inventory = ui_reader(guest, within_seconds=min(ui_timeout, deadline.remaining))
                atomic_file.write_text(guest.work / ui_file, json.dumps(inventory))
                diagnostics["ui"] = ui_file
            except Exception as diagnostic:
                diagnostics["ui"] = {"available": False, "reason": str(diagnostic)[:ui_reason_limit]}
        for note_label, step in extra_steps:
            try:
                step(diagnostics)
            except Exception as diagnostic:
                error.add_note(f"{note_label}: {type(diagnostic).__name__}")
    atomic_file.write_text(guest.work / diagnostics_file, json.dumps(diagnostics, indent=2, default=str))
    return diagnostics


class GuestFixtureBackend:

    def _init_backend(
        self, guest, bridge=None, observations=None, executor=None, receivers=None,
        *, with_token: bool = True, with_observer: bool = False,
    ) -> None:
        self._guest, self._bridge, self._observations, self._executor, self._receivers = (
            guest, bridge, observations, executor, receivers,
        )
        if with_token:
            self._token = guest.observation_authority.capture()
        if with_observer:
            self._observer = ApplicationObserver(guest)
        self._retired = False

    def _check_not_retired(self, message: str) -> None:
        if self._retired:
            raise RuntimeError(message)

    def _require_session_of(self, session, expected_type, message: str, *, extra_missing: bool = False) -> None:
        self._token.check()
        if type(session) is not expected_type or session != self._session or extra_missing or self._retired:
            raise StaleObservation(message)

    def _require_owned_window(
        self, window, deadline, *, live: bool = True, not_owned_message: str, closed_message: str,
        check_native_when_closed: bool = False,
    ):
        if type(window) is not WindowRef or window not in self._windows:
            raise StaleObservation(not_owned_message)
        window.instance.check(self._guest)
        if live or check_native_when_closed:
            self._bridge.require_native(window.instance, deadline=deadline)
        if live and self._observer.refresh(window.instance, deadline) is None:
            raise StaleObservation(closed_message)
        return window.instance

    def _close_owned_window(self, window, deadline, *, still_mapped_message: str, check_window=None) -> None:
        with operation_scope(deadline, guest=self._guest):
            if check_window is not None:
                check_window(window, deadline)
            if self._observer.refresh(window.instance, deadline) is not None:
                raise RuntimeError(still_mapped_message)
            self._bridge.await_native_exit(window.instance, deadline=deadline)
            self._windows.remove(window)
