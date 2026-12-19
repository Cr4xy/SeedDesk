"""Private finite touchscreen credential submission with one PAM outcome: gestures are transport
receipts, not text-entry outcomes. Uses one unmodified provider-owned keyboard surface; fresh prep
may retarget a pending gesture but never replays a sent one.
"""
from dataclasses import dataclass, field, replace
from contextlib import nullcontext
import json

from .authentication_types import (
    AuthenticationCondition, AuthenticationPhase, AuthenticationRef, AuthenticationResult,
    AuthenticationSnapshot, _CredentialLease,
)
from .operation import StaleObservation
from .scheduling import observation_pause
from .semantic_operations import AimedPoint, PreparedPress, Selector
from .touch_operations import InputSourceFence, PreparedTouch, TouchOwner, touch_bounds
from .ui_outcomes import ControlRef, UnsupportedOutcome, observe_authentication

FAMILY = "authentication_touch_submit"
KEY_PREFIX = "onscreen-keyboard.key."
PANEL_PREFIX = "onscreen-keyboard.panel."


@dataclass(frozen=True)
class AuthenticationTouchInput:
    target: AuthenticationRef
    credential: _CredentialLease = field(repr=False)

    def family(self):
        if type(self.target) is not AuthenticationRef or type(self.credential) is not _CredentialLease:
            raise TypeError("touch authentication requires its owned private credential lease")
        return FAMILY


@dataclass(frozen=True)
class PreparedAuthenticationTouch:
    authentication: AuthenticationSnapshot
    source: InputSourceFence
    owner: TouchOwner
    surface: ControlRef = field(repr=False)
    keys: tuple = field(repr=False)


@dataclass(frozen=True)
class PreparedAuthenticationAccess:
    authentication: AuthenticationSnapshot
    source: InputSourceFence
    owner: TouchOwner
    access: ControlRef = field(repr=False)


@dataclass(frozen=True)
class AuthenticationTouchReceipt:
    source: InputSourceFence
    target: AuthenticationRef
    gestures: tuple[tuple[int, tuple[int, int]], ...]


def _selector(target, identity, *, ancestry=None):
    return Selector("seeddesk-desktop", "button", "Authentication key", build=target.build,
                    session=target.session, observation=target.token, control_id=identity,
                    ancestry=ancestry)


def _keyboard_provider(observed):
    providers = [source for source in observed.inventory["sources"]
                 if source.get("application_id") == "seeddesk-desktop" and source.get("window") is None]
    if (len(providers) != 1 or providers[0].get("status") != "complete"
            or providers[0].get("nodes_complete") is not True):
        raise UnsupportedOutcome("touch authentication requires the complete keyboard provider")
    return providers[0]


def _has_panel(provider):
    return any(node.get("role") == "panel" and type(node.get("control_id")) is str
               and node["control_id"].startswith(PANEL_PREFIX) for node in provider["nodes"])


def prepare_authentication_control(target, observed, guest):
    """Aim via the shell's read-only point-provider hit geometry (modal widget picker cannot own
    input during a lock prompt). Shell inventory uses the same hit/occlusion path, and the adapter
    re-confirms this region before touch.
    """
    _keyboard_provider(observed)
    selector = target.selector
    identity = selector.control_id
    if (selector.application != "seeddesk-desktop" or selector.role != "button"
            or type(identity) is not str or not (
                identity.startswith(KEY_PREFIX) or identity.endswith(":onscreen-keyboard.access"))):
        raise UnsupportedOutcome("authentication touch requires its exact shell keyboard control")
    nodes = selector.matching(observed.inventory, enabled=True, supports_press=True)
    if len(nodes) != 1:
        raise UnsupportedOutcome("the owned authentication touch control is absent")
    node = nodes[0]
    for span in node.get("region", {}).get("spans", []):
        if span.get("coverage", 255) != 255:
            continue
        rect = span["rectangle"]
        point = AimedPoint.from_pointer(((rect["x"] + rect["width"] // 2) // 1024,
                                        (rect["y"] + rect["height"] // 2) // 1024))
        if point.inside(node):
            return PreparedTouch(PreparedPress(selector, node, point), InputSourceFence.capture(observed),
                                 touch_bounds(guest), TouchOwner.capture(guest))
    raise UnsupportedOutcome("the authentication control has no exact pixel-addressable hit region")


def prepare_authentication_touch(action, observed, guest):
    auth = observe_authentication(observed, action.target)
    if (auth is None or auth.phase is not AuthenticationPhase.PROMPT or auth.masked is not True
            or auth.input_ready is not True):
        raise UnsupportedOutcome("touch authentication requires its live masked prompt")
    provider = _keyboard_provider(observed)
    if not _has_panel(provider):
        # The output prefix is observed, never reconstructed from a guessed
        # output name. A single complete provider must name one closed access.
        access = []
        for node in provider["nodes"]:
            identity = node.get("control_id")
            if type(identity) is str and identity.endswith(":onscreen-keyboard.access"):
                access.extend(_selector(action.target, identity).matching(observed.inventory,
                    enabled=True, supports_press=True, expanded=False))
        if len(access) != 1:
            raise UnsupportedOutcome("touch authentication requires one exact keyboard access control")
        owned = ControlRef.from_node("seeddesk-desktop", access[0])
        outputs = [row.get("control_id") for row in json.loads(owned.selector.ancestry)
                   if row.get("role") == "output"]
        if (len(outputs) != 1 or type(outputs[0]) is not str
                or owned.selector.control_id != outputs[0] + ":onscreen-keyboard.access"):
            raise UnsupportedOutcome("the keyboard access does not retain its exact output ancestor")
        return PreparedAuthenticationAccess(auth, InputSourceFence.capture(observed),
            TouchOwner.capture(guest), owned)
    caps = _selector(action.target, KEY_PREFIX + "58").matching(observed.inventory,
        enabled=True, supports_press=True, selected=False)
    if len(caps) != 1:
        raise UnsupportedOutcome("touch authentication requires one unmodified keyboard surface")
    surface = ControlRef.from_node("seeddesk-desktop", caps[0])
    ancestry = json.loads(surface.selector.ancestry)
    if not any(type(row.get("control_id")) is str
               and row["control_id"].startswith(PANEL_PREFIX)
               and len(row["control_id"]) > len(PANEL_PREFIX) for row in ancestry):
        raise UnsupportedOutcome("the keyboard has no exact shown-surface lifetime")
    for code in (42, 100):
        modifiers = _selector(action.target, KEY_PREFIX + str(code), ancestry=surface.selector.ancestry).matching(
            observed.inventory, enabled=True, supports_press=True, selected=False)
        if len(modifiers) != 1:
            raise UnsupportedOutcome("touch authentication requires unmodified accepted key labels")
    keys = []
    for source in observed.inventory["sources"]:
        if source.get("application_id") != "seeddesk-desktop" or source.get("window") is not None:
            continue
        for node in source["nodes"]:
            identity = node.get("control_id")
            if type(identity) is not str or not identity.startswith(KEY_PREFIX):
                continue
            selected = _selector(action.target, identity, ancestry=surface.selector.ancestry).matching(
                observed.inventory, enabled=True, supports_press=True)
            if len(selected) == 1:
                ref = ControlRef.from_node("seeddesk-desktop", selected[0])
                ref = replace(ref, selector=replace(ref.selector, label="Authentication key"))
                keys.append((node["label"], identity, ref))
    return PreparedAuthenticationTouch(auth, InputSourceFence.capture(observed),
                                       TouchOwner.capture(guest), surface, tuple(keys))


def _credential_gestures(prepared, secret):
    """Bounded ASCII fixture planning using display labels for physical keys: Caps is a persistent
    toggle, and planning never inspects transient modifier state after an acked gesture to decide
    the next key.
    """
    by_id = {identity: ref for _, identity, ref in prepared.keys}
    caps, submit = by_id.get(KEY_PREFIX + "58"), by_id.get(KEY_PREFIX + "28")
    if caps is None or submit is None:
        raise UnsupportedOutcome("the owned keyboard has no fixture submission controls")
    gestures = []
    upper = False
    for character in secret:
        if not character.isascii() or not character.isalnum():
            raise UnsupportedOutcome("the fixture credential has no qualified keyboard mapping")
        wanted = character.isupper()
        if character.isalpha() and wanted != upper:
            gestures.append(caps)
            upper = wanted
        candidates = [ref for label, _, ref in prepared.keys if label == character.lower()]
        if len(candidates) != 1:
            raise UnsupportedOutcome("the fixture credential has no unique accepted keyboard mapping")
        gestures.append(candidates[0])
    if upper:
        gestures.append(caps)
    gestures.append(submit)
    return tuple(gestures)


def _same_prompt(prepared, observed):
    prepared.source.check(observed)
    current = observe_authentication(observed, prepared.authentication.target)
    if current is None:
        return False
    previous = prepared.authentication
    if (current.phase is not AuthenticationPhase.PROMPT or current.masked is not True
            or (current.reset_sequence, current.attempt, current.prompt)
            != (previous.reset_sequence, previous.attempt, previous.prompt)):
        raise StaleObservation("the owned authentication prompt changed during touchscreen submission")
    return current.input_ready


def _gesture(prepared, target, adapter, deadline, ledger):
    from .operation_executor import PreparedControlMoved
    from .touch_operations import dispatch_touch

    while True:
        deadline.check("preparing the next owned authentication touch")
        prepared.owner.check(adapter._touch_guest())
        started = deadline.clock.monotonic()
        observed = adapter.observe(deadline)
        if not _same_prompt(prepared, observed):
            observation_pause(deadline, max(0.0, deadline.clock.monotonic() - started))
            continue
        aimed = adapter._prepare_authentication_touch(target, observed, deadline)
        try:
            confirmed = adapter._confirm_touch(target, aimed, deadline)
        except PreparedControlMoved:
            # Only this unsent gesture may be prepared again.
            observation_pause(deadline, max(0.0, deadline.clock.monotonic() - started))
            continue
        _keyboard_provider(confirmed)
        if not _same_prompt(prepared, confirmed):
            observation_pause(deadline, max(0.0, deadline.clock.monotonic() - started))
            continue
        receipt = dispatch_touch(adapter._touch_guest(), aimed, adapter._next_touch_tracking(), deadline, ledger)
        return receipt.tracking, receipt.request_ids


def dispatch_authentication_touch(action, prepared, adapter, deadline, ledger):
    if (type(prepared) not in (PreparedAuthenticationAccess, PreparedAuthenticationTouch)
            or prepared.authentication.target != action.target):
        raise UnsupportedOutcome("touch authentication preparation belongs to another conversation")
    receipts = []
    secret = action.credential._consume(action.target, ledger)
    try:
        if type(prepared) is PreparedAuthenticationAccess:
            receipts.append(_gesture(prepared, prepared.access, adapter, deadline, ledger))
            while True:
                deadline.check("observing the keyboard opened by the owned touch")
                prepared.owner.check(adapter._touch_guest())
                started = deadline.clock.monotonic()
                observed = adapter.observe(deadline)
                if _same_prompt(prepared, observed) and _has_panel(_keyboard_provider(observed)):
                    keyboard = prepare_authentication_touch(action, observed, adapter._touch_guest())
                    if type(keyboard) is not PreparedAuthenticationTouch:
                        raise UnsupportedOutcome("the owned keyboard did not retain its shown surface")
                    # Keep the original prompt/source/guest owner through the
                    # open and every key; panel discovery grants no new lease.
                    prepared = replace(keyboard, authentication=prepared.authentication,
                                       source=prepared.source, owner=prepared.owner)
                    break
                observation_pause(deadline, max(0.0, deadline.clock.monotonic() - started))
        gestures = _credential_gestures(prepared, secret)
    finally:
        secret = None
    for target in gestures:
        receipts.append(_gesture(prepared, target, adapter, deadline, ledger))
    return AuthenticationTouchReceipt(prepared.source, action.target, tuple(receipts))


def submit_touchscreen_authentication(executor, *, deadline, prompt=None, _reservation=None):
    """Private fixture composition; starts only at an owned fresh masked prompt."""
    from .guest_recipes import selected_guest_recipe

    with executor._composite(deadline) if _reservation is None else nullcontext(_reservation) as chain:
        auth, _ = executor._authentication(chain.deadline, chain, None if prompt is None else prompt.target)
        if auth.phase is not AuthenticationPhase.PROMPT or auth.masked is not True:
            raise UnsupportedOutcome("touchscreen submission requires an established masked prompt")
        if prompt is not None and (auth.target != prompt.target or
                (auth.reset_sequence, auth.attempt, auth.prompt) !=
                (prompt.reset_sequence, prompt.attempt, prompt.prompt)):
            raise StaleObservation("the established touchscreen authentication prompt was replaced")
        required = AuthenticationCondition(auth.target, auth.phase, auth.reset_sequence,
                                            auth.attempt, auth.prompt, masked=True)
        complete = AuthenticationCondition(auth.target, AuthenticationPhase.INACTIVE,
            auth.reset_sequence, auth.attempt, auth.prompt, result=AuthenticationResult.ACCEPTED)
        credential = _CredentialLease(auth.target, executor.ledger, selected_guest_recipe().password)
        try:
            result = executor._execute(AuthenticationTouchInput(auth.target, credential), complete,
                deadline=chain.deadline, ensure=False, requires=required, _reservation=chain)
        finally:
            credential._retire()
        chain.evidence = result.evidence
    return result
