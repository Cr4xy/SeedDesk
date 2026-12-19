"""
Preparatory placement is repeatable, but an actionable press is never repeated because an unanswered
gesture may already have changed the app.
Tests of physical input must use device primitives directly instead of this navigation engine.
"""
from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, field, replace
import json

from .operation import (Deadline, ObservationToken, OperationExpired, StaleObservation,
                        operation_scope)
from .wait_evidence import waiting_for


#: How many of a window's controls of the wanted role a lookup failure names.
HELD_SHOWN = 12


class AmbiguousControl(RuntimeError):
    """A selector identifies more than one live control."""


class ChangedProvider(RuntimeError):
    """The session or application behind a resolved control was replaced."""


class Control(dict):
    """JSON-compatible evidence retaining its unprinted observation lifetime."""
    def __init__(self, value: dict, *, observation: ObservationToken | None = None,
                 session: str | None = None):
        super().__init__(value)
        self.observation = observation
        self.session = session


def _provider_control(source: dict, node: dict, inventory: dict,
                      observation: ObservationToken | None) -> Control:
    ancestors = []
    parent = node.get("parent")
    visited = set()
    while parent is not None:
        if (type(parent) is not int or parent in visited
                or not 0 <= parent < len(source["nodes"])):
            raise ValueError("the control provider returned an invalid parent chain")
        visited.add(parent)
        preceding = source["nodes"][parent]
        ancestor = {key: preceding.get(key) for key in ("role", "label", "sources")}
        if preceding.get("control_id") is not None:
            ancestor["control_id"] = preceding["control_id"]
        if preceding.get("role") == "output":
            # The shell publishes identically named bars on every output.
            # Its output region is the published scope identity; discarding
            # it makes their otherwise distinct descendants indistinguishable.
            ancestor["region"] = preceding.get("region")
        ancestors.insert(0, ancestor)
        parent = preceding.get("parent")
    return Control({**node, "provider_window": source.get("window"),
                    "provider_build_id": source.get("build_id"),
                    "provider_ancestors": ancestors}, observation=observation,
                   session=inventory.get("session_id"))


def _candidate_summary(candidate: dict) -> str:
    def short(text: object) -> str:
        text = str(text)
        return text if len(text) <= 60 else text[:57] + "..."

    scope = " > ".join(f"{ancestor.get('role')} {short(ancestor.get('label'))!r}"
                       for ancestor in candidate.get("provider_ancestors", [])[-3:])
    spans = (candidate.get("region") or {}).get("spans") or [{}]
    rectangle = spans[0].get("rectangle") or {}
    region = ",".join(f"{rectangle.get(key, 0) / 1024:g}" for key in ("x", "y", "width", "height"))
    sources = ", ".join(f"{str(source.get('file', '?')).rsplit('/', 1)[-1]}:{source.get('line', '?')}"
                        for source in candidate.get("sources", [])[:3])
    state = ",".join(key for key, value in sorted((candidate.get("interaction") or {}).items())
                     if value is True)
    return (f"the child of node {candidate.get('parent')} in window {candidate.get('provider_window')}"
            f" under [{scope}] at ({region}) from [{sources}], {state or 'inert'}")


def _ancestor_identity(ancestors: list[dict]) -> str:
    """
    Bind structural ancestry omitting `list` labels (which embed volatile counts/selection
    summaries); retain `control_id` when present, `label` for unidentified windows/dialogs, and
    `region` for per-output shell bars.
    Multiple lists with matching children still fail as ambiguous rather than choosing the first.
    """
    return json.dumps([
        {**{key: entry.get(key) for key in ("role", "sources")},
         **({"control_id": entry["control_id"]} if entry.get("control_id") is not None else
            {"label": entry.get("label")} if entry.get("role") != "list" else {}),
         **({"region": entry.get("region")} if entry.get("role") == "output" else {})}
        for entry in ancestors
    ], sort_keys=True)


@dataclass(frozen=True)
class PressReceipt:
    """The input transport acknowledged; dispatch/consumption are not asserted."""
    selector: Selector


@dataclass(frozen=True)
class AimedPoint:
    """The placement's retained point in the inventory's scene coordinates."""
    x: int
    y: int

    @classmethod
    def from_pointer(cls, point: tuple[int, int]) -> AimedPoint:
        """Retain the mapped logical point, including its pixel quantization."""
        return cls(point[0] * 1024, point[1] * 1024)

    def inside(self, node: dict) -> bool:
        return any(
            rectangle["x"] <= self.x < rectangle["x"] + rectangle["width"]
            and rectangle["y"] <= self.y < rectangle["y"] + rectangle["height"]
            for span in node.get("region", {}).get("spans", [])
            if span.get("coverage", 255) > 0
            for rectangle in [span["rectangle"]]
        )


@dataclass(frozen=True)
class PreparedPress:
    """A confirmed target and point; no application action has been sent."""
    selector: Selector
    control: Control
    point: AimedPoint


@dataclass(frozen=True)
class Selector:
    application: str
    role: str
    label: str | tuple[str, ...]
    window: int | None = None
    build: str | None = None
    sources: str | None = None
    ancestry: str | None = None
    ancestor: tuple[str, str] | None = None
    observation: ObservationToken | None = field(default=None, repr=False, compare=False)
    session: str | None = None
    from_observation: bool = field(default=False, repr=False)
    control_id: str | None = None

    def __post_init__(self) -> None:
        if self.control_id is not None and (
                not isinstance(self.control_id, str) or not self.control_id
                or len(self.control_id.encode("utf-8")) > 128
                or any(ord(character) < 32 or 127 <= ord(character) <= 159
                       for character in self.control_id)):
            raise ValueError("a control identity must be bounded, nonempty provider data")
        if isinstance(self.label, str):
            return
        if (not isinstance(self.label, tuple) or not 1 <= len(self.label) <= 16
                or any(not isinstance(label, str) or not label for label in self.label)
                or len(set(self.label)) != len(self.label)):
            raise ValueError("a selector requires one label or up to 16 distinct exact labels")

    def matches_label(self, label: object) -> bool:
        return label in self.label if isinstance(self.label, tuple) else label == self.label

    @classmethod
    def from_node(cls, application: str, node: dict) -> Selector:
        window, build = node.get("provider_window"), node.get("provider_build_id")
        application_window = type(window) is int and window > 0
        shell_source = window is None and application == "seeddesk-desktop"
        if not (application_window or shell_source) or not isinstance(build, str) or not build:
            raise ValueError("a control must name its canonical window and provider build")
        return cls(application, node["role"], node["label"], window, build,
                   json.dumps(node.get("sources", []), sort_keys=True),
                   _ancestor_identity(node["provider_ancestors"])
                   if "provider_ancestors" in node else None,
                   observation=getattr(node, "observation", None),
                   session=getattr(node, "session", None), from_observation=True,
                   control_id=node.get("control_id"))

    def bind(self, node: dict) -> Selector:
        """
        Pin a resolved control while keeping declared label alternatives when no stable provider
        `control_id` exists.
        Provider and lifetime facts come from the exact node, and an unstamped saved selector cannot
        acquire a new observation lifetime.
        """
        bound = Selector.from_node(self.application, node)
        if self.observation is not None:
            self.observation.check()
            if (bound.observation is None
                    or bound.observation.authority is not self.observation.authority):
                raise StaleObservation("the resolved control belongs to a different guest")
        elif self.from_observation and bound.observation is not None:
            raise StaleObservation("saved control has no observation lifetime; resolve a fresh intent")
        if (self.role != bound.role or (self.control_id is None
                and not self.matches_label(bound.label))):
            raise ChangedProvider("the resolved control does not match its discovery intent")
        for name in ("window", "build", "sources", "ancestry", "session", "control_id"):
            expected = getattr(self, name)
            if expected is not None and expected != getattr(bound, name):
                raise ChangedProvider("the resolved control changed its provider or scope")
        if self.ancestor is not None and not any(
                (ancestor.get("role"), ancestor.get("label")) == self.ancestor
                for ancestor in node.get("provider_ancestors", [])):
            raise ChangedProvider("the resolved control is outside the requested ancestor")
        return replace(bound, label=self.label)

    def matching(self, inventory: dict, **state: bool) -> list[dict]:
        if self.observation is not None:
            self.observation.check()
        if self.session is not None and inventory.get("session_id") != self.session:
            raise ChangedProvider("the saved control belongs to a different desktop session")
        found = []
        for source in inventory.get("sources", []):
            if source.get("application_id") != self.application:
                continue
            if self.window is not None and source.get("window") != self.window:
                continue
            if self.build is not None and source.get("build_id") not in (None, self.build):
                raise ChangedProvider("the selected control's provider build changed")
            if source.get("status") == "unavailable":
                continue
            if self.build is not None and source.get("build_id") is None:
                continue
            for node in source.get("nodes", []):
                identity_matches = (node.get("control_id") == self.control_id
                                    if self.control_id is not None
                                    else self.matches_label(node.get("label")))
                if (node.get("role") != self.role or not identity_matches
                        or (self.sources is not None and json.dumps(
                            node.get("sources", []), sort_keys=True) != self.sources)):
                    continue
                candidate = _provider_control(source, node, inventory, self.observation)
                ancestors = candidate["provider_ancestors"]
                if self.ancestry is not None and _ancestor_identity(ancestors) != self.ancestry:
                    continue
                if self.ancestor is not None and not any(
                    (entry["role"], entry["label"]) == self.ancestor for entry in ancestors
                ):
                    continue
                if all(node.get("interaction", {}).get(key) is value
                       for key, value in state.items()):
                    found.append(candidate)
        if len(found) > 1:
            # The read that held them is gone once this is raised, so say
            # what each one was: two equal controls are the provider's
            # evidence, and only their scopes and sources tell which.
            described = "; ".join(_candidate_summary(candidate) for candidate in found[:4])
            raise AmbiguousControl(
                f"{self.application}'s {self.role} {self.label!r} names {len(found)} controls; "
                f"select its exact window and provider identity. They are: {described}"
            )
        return found

    def absent(self, inventory: dict) -> bool:
        """
        Prove absence via a complete source set or one non-truncated matching provider (at most one
        source per canonical window; global clipping marks a source truncated).
        Unrelated clipped sources do not erase a present provider's completeness statement, while a
        missing provider proves nothing.
        """
        if self.matching(inventory):
            return False
        relevant = [source for source in inventory.get("sources", [])
                    if source.get("application_id") == self.application
                    and (self.window is None or source.get("window") == self.window)]
        identities = [source.get("window") for source in relevant]
        if len(set(identities)) != len(identities):
            raise ChangedProvider("the inventory repeats a canonical provider source")
        exact = self.window is not None or self.application == "seeddesk-desktop"
        local = (exact and self.build is not None and len(relevant) == 1
                 and relevant[0].get("window") == self.window)
        if not local and inventory.get("sources_complete") is not True:
            return False
        return all(source.get("status") == "complete"
                   and source.get("nodes_complete") is True
                   and (self.build is None or source.get("build_id") == self.build)
                   for source in relevant)


def _held(selector: Selector, sources: list[dict]) -> str:
    """What the selected window's sources held instead, bounded, so that a
    control that is absent can be told apart from a view that is empty,
    scrolled, collapsed or filtered."""
    nodes = [node for source in sources if selector.window is None or source.get("window") == selector.window
             for node in source.get("nodes", [])]
    same = [str(node.get("control_id") or node.get("label")) for node in nodes if node.get("role") == selector.role]
    shown = ", ".join(repr(name) for name in same[:HELD_SHOWN])
    if len(same) > HELD_SHOWN:
        shown += f" and {len(same) - HELD_SHOWN} more"
    return f" (it held {len(nodes)} control(s); its {selector.role}s: {shown or 'none'})"


def _lookup_evidence(selector: Selector, inventory: dict, state: dict[str, bool]) -> str:
    sources = [source for source in inventory.get("sources", [])
               if source.get("application_id") == selector.application]
    if not sources:
        return f"the inventory held no source for {selector.application}"
    statuses = ", ".join(sorted({str(source.get("status")) for source in sources}))
    published = f"{len(sources)} {selector.application} source(s), {statuses}"
    try:
        candidates = selector.matching(inventory)
    except (AmbiguousControl, ChangedProvider) as error:
        return f"{published}; {error}"
    if not candidates:
        return f"{published}; none holds the {selector.role} {selector.label!r}{_held(selector, sources)}"
    interaction = candidates[0].get("interaction", {})
    unmet = [f"{key} is {interaction.get(key)!r}" for key, value in state.items()
             if interaction.get(key) is not value]
    return f"{published}; the {selector.role} {selector.label!r} is present but " + (
        ", ".join(unmet) if unmet else "was not matched")


class Navigator:
    """One operation engine for real VM adapters and adversarial test schedules."""

    def __init__(self, read: Callable[[Deadline], dict], *,
                 observation: ObservationToken | None = None):
        self.read = read
        self.session: str | None = None
        self.observation = observation
        # The last inventory read, which a point confirmation checks the
        # desktop's own state in rather than reading it again.
        self.latest: dict | None = None

    def _validate_selector(self, selector: Selector) -> None:
        if (selector.from_observation and self.observation is not None
                and selector.observation is None):
            raise StaleObservation("saved control has no observation lifetime; resolve it in this guest")
        if selector.observation is not None:
            selector.observation.check()
            if (self.observation is None
                    or self.observation.authority is not selector.observation.authority):
                raise StaleObservation("the saved control belongs to a different guest")

    def snapshot(self, deadline: Deadline) -> dict:
        deadline.check("reading the control's current state")
        if self.observation is not None:
            self.observation.check()
        inventory = self.read(deadline)
        if self.observation is not None:
            self.observation.check()
        deadline.check("receiving the control's current state")
        self.latest = inventory
        session = inventory.get("session_id")
        if self.session is not None and session != self.session:
            raise ChangedProvider("the desktop session changed during the operation")
        if isinstance(session, str):
            self.session = session
        return inventory

    def pause(self, deadline: Deadline, cost: float = 0.0) -> None:
        deadline.check("waiting for the control's next state")
        from .scheduling import DelayLane, sleep_for
        sleep_for(max(0.1, min(cost, 2.0)), lane=DelayLane.NAVIGATION,
                  clock=deadline.clock, deadline=deadline)

    def wait(self, predicate: Callable[[dict], bool], deadline: Deadline,
             *, boundary: str, describe: Callable[[dict], str] | None = None) -> dict:
        with waiting_for(boundary.removeprefix("waiting for "), family="semantic UI",
                         deadline=deadline) as frame:
            cost = 0.0
            while True:
                deadline.check(boundary)
                # A read that took longer than what is left cannot answer in
                # time: starting it would report the guest command's own timeout
                # instead of the boundary this wait was bounded by.
                if 0.0 < deadline.remaining < cost:
                    raise OperationExpired(f"operation deadline expired at {boundary}")
                started = deadline.clock.monotonic()
                inventory = self.snapshot(deadline)
                cost = deadline.clock.monotonic() - started
                if predicate(inventory):
                    return inventory
                if describe is not None:
                    try:
                        frame.evidence = describe(inventory)
                    except Exception:
                        # A description that cannot be formed never replaces
                        # the wait's own outcome.
                        frame.forget_evidence()
                self.pause(deadline, cost)

    def controls(self, application: str, deadline: Deadline, *,
                 role: str | None = None, window: int | None = None) -> list[Control]:
        """Enumerate live evidence without erasing source or guest identity."""
        inventory = self.snapshot(deadline)
        return [_provider_control(source, node, inventory, self.observation)
                for source in inventory.get("sources", [])
                if source.get("application_id") == application
                and (window is None or source.get("window") == window)
                and source.get("status") != "unavailable"
                for node in source.get("nodes", [])
                if role is None or node.get("role") == role]

    def control(self, selector: Selector, deadline: Deadline, **state: bool) -> dict:
        self._validate_selector(selector)
        inventory = self.wait(lambda value: bool(selector.matching(value, **state)),
                              deadline, boundary=f"waiting for {selector.application} {selector.role} {selector.label!r}",
                              describe=lambda value: _lookup_evidence(selector, value, state))
        node = selector.matching(inventory, **state)[0]
        return Control(node, observation=self.observation or selector.observation,
                       session=self.session)

    def current(self, selector: Selector, deadline: Deadline, **state: bool) -> dict | None:
        """
        Return the control in `state` from one read, or None; never waits.
        Safe while the pointer rests on the control, where waiting could stall on updates the
        resting pointer itself holds back.
        """
        self._validate_selector(selector)
        found = selector.matching(self.snapshot(deadline), **state)
        if not found:
            return None
        return Control(found[0], observation=self.observation or selector.observation,
                       session=self.session)

    def settled_control(self, selector: Selector, deadline: Deadline, *,
                        withdraw: Callable[[], None], **state: bool) -> dict:
        """
        Return the control in `state` immediately if present; otherwise withdraw the pointer to
        neutral before waiting.
        Apps freeze list updates while the pointer rests on them, so pending observations cannot
        arrive until the pointer leaves.
        """
        node = self.current(selector, deadline, **state)
        if node is not None:
            return node
        withdraw()
        return self.control(selector, deadline, **state)

    def prepare_press(self, selector: Selector, deadline: Deadline, *,
                      position: Callable[[dict], AimedPoint],
                      confirm: Callable[[dict], bool],
                      withdraw: Callable[[], None],
                      prepare: Callable[[], None] | None = None) -> PreparedPress:
        """
        Resolve target and point without dispatching input; placement/inspection may repeat
        (withdrawing first on refusal), while caller `prepare` runs at most once and never
        acknowledges input.
        Apps (e.g. File Explorer's device list, with no settling timer) hold lists still under a
        resting pointer, so waiting runs only after `withdraw` and placed reads are single looks.
        """
        # Each refused round says why in the wait's evidence, so a press that
        # spends its whole deadline here is reported with the last refusal
        # rather than as whichever read happened to hold the final moment.
        with operation_scope(deadline) as deadline, waiting_for(
                f"{selector.application} {selector.role} {selector.label!r} to be confirmed under the pointer",
                family="press preparation", deadline=deadline) as frame:
            self._validate_selector(selector)

            def refuse(reason: str | None) -> None:
                if reason is not None:
                    frame.evidence = reason
                withdraw()
                self.pause(deadline)

            while True:
                node = self.settled_control(selector, deadline, withdraw=withdraw,
                                            enabled=True, supports_press=True)
                selector = selector.bind(node)
                aimed = position(node)
                if not isinstance(aimed, AimedPoint):
                    raise TypeError("control placement must return its actual mapped scene point")
                hovered = self.current(selector, deadline, enabled=True, supports_press=True)
                if hovered is None:
                    refuse("the control offered no press once the pointer rested on it")
                    continue
                if not aimed.inside(hovered):
                    refuse(f"the control was no longer under the point the pointer was placed on "
                           f"({aimed.x / 1024:g}, {aimed.y / 1024:g})")
                    continue
                # The confirmation records its own reason when it can name one.
                frame.forget_evidence()
                if not confirm(hovered):
                    refuse(None if frame.has_evidence else "the point picker did not confirm the hovered control")
                    continue
                current = self.current(selector, deadline, enabled=True, supports_press=True)
                if (current is None or not aimed.inside(current)
                        or current.get("label") != hovered.get("label")):
                    refuse("the control moved, changed its label or stopped offering a press "
                           "after the point picker confirmed it")
                    continue
                if prepare is not None:
                    prepare()
                    current = self.current(selector, deadline, enabled=True, supports_press=True)
                    if current is None:
                        raise ChangedProvider("caller preparation left the selected control offering no press")
                    if not aimed.inside(current):
                        raise ChangedProvider("caller preparation moved the selected control away from the retained point")
                    if current.get("label") != hovered.get("label"):
                        raise ChangedProvider("caller preparation changed the confirmed control's presentation")
                deadline.check("finishing input target preparation")
                return PreparedPress(selector, current, aimed)

    def press(self, selector: Selector, deadline: Deadline, *,
              position: Callable[[dict], AimedPoint],
              confirm: Callable[[dict], bool],
              withdraw: Callable[[], None],
              inject: Callable[[], None],
              prepare: Callable[[], None] | None = None,
              complete: Callable[[dict, dict], bool] | None = None,
              describe: Callable[[dict], str] | None = None) -> dict | PressReceipt:
        """
        Prepare, dispatch one press, and withdraw the pointer before observing completion so a
        resting pointer never blocks updates (`describe` supplies failure evidence only).
        Requires a live desktop for `withdraw`; session-ending confirmations (log out, restart, shut
        down) must use keys instead.
        """
        with operation_scope(deadline) as deadline:
            self._validate_selector(selector)
            baseline = self.snapshot(deadline)
            prepared = self.prepare_press(selector, deadline, position=position,
                                          confirm=confirm, withdraw=withdraw, prepare=prepare)
            deadline.check("sending the one actionable press")
            inject()
            withdraw()
            deadline.check("receiving the actionable press acknowledgement")
            if complete is None:
                return PressReceipt(prepared.selector)
            return self.wait(lambda value: complete(baseline, value), deadline,
                             boundary=f"waiting for {prepared.selector.label!r}'s effect",
                             describe=describe)
