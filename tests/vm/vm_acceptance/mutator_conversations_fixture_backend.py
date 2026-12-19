"""Inherits `mutator-shell`'s journal and inspects guardian host trees and agent mount namespaces;
owns no processes (guardian/Guest own lifecycle), so retirement is a bounded observation check
rather than a kill.
"""
from __future__ import annotations

from . import account_locations as locations

from contextlib import ExitStack
from dataclasses import dataclass, replace
import json
import re

from .application_operations import ApplicationObserver, ProcessIdentity
from .configuration import CLAUDE_CHAT_MODEL, CODEX_CHAT_MODEL
from .consent import read_consent_evidence
from .core import require
from .journal import wait_for_journal
from .mutator_chat import chat_identity
from . import mutator_process
from .operation import ObservationAuthority, ObservationToken, operation_scope


@dataclass(frozen=True)
class RetainedConversation:
    """Private immutable evidence from one original, completed provider."""

    identity: str
    backend: str
    model: str
    tree: mutator_process.ChatProcessTree
    provider_session_schema: int
    provider_session_id: str
    initial_inputs: str
    initial_transcript: str
    inputs: str
    transcript: str


@dataclass(frozen=True)
class ConversationEvidence:
    """Borrowed live evidence; no process ownership or snapshot authority."""

    observation: ObservationToken
    session: str
    unit_invocation: str
    chats: tuple[RetainedConversation, ...]


_MODELS = {"codex": CODEX_CHAT_MODEL, "claude": CLAUDE_CHAT_MODEL}
_OPENINGS = {"codex": "Hi\n", "claude": "Fresh\n"}
# AgentSession uses the shared durable sidecar schema, not diagnostic-v1's.
_SESSION_SCHEMA = 2


def _bounded_text(value, limit, *, nonempty=True):
    return (type(value) is str and (bool(value) or not nonempty)
            and len(value.encode("utf-8")) <= limit)


def _complete_transcript(value):
    if not _bounded_text(value, 2 * 1024 * 1024) or not value.endswith("\n"):
        raise ValueError("conversation evidence has no complete bounded transcript")
    if any(type(json.loads(line)) is not dict for line in value.splitlines()):
        raise ValueError("conversation evidence has a malformed transcript record")


def validate_conversation_evidence_value(value) -> None:
    """Validate the closed live-evidence codec without reading or granting custody."""
    if (type(value) is not ConversationEvidence or type(value.observation) is not ObservationToken
            or type(value.observation.authority) is not ObservationAuthority
            or type(value.observation.generation) is not int or value.observation.generation < 0
            or not _bounded_text(value.session, 4096)
            or type(value.unit_invocation) is not str
            or re.fullmatch(r"[0-9a-f]{32}", value.unit_invocation) is None
            or type(value.chats) is not tuple or len(value.chats) != 2
            or any(type(chat) is not RetainedConversation for chat in value.chats)):
        raise ValueError("conversation evidence has no complete immutable source identity")
    for chat in value.chats:
        tree = chat.tree
        if (type(chat.identity) is not str or re.fullmatch(r"[0-9a-f]{32}", chat.identity) is None
                or type(chat.backend) is not str or chat.backend not in _MODELS
                or type(chat.model) is not str or chat.model != _MODELS[chat.backend]
                or type(tree) is not mutator_process.ChatProcessTree
                or type(tree.session) is not str or tree.session != value.session
                or any(type(process) is not ProcessIdentity
                       for process in (tree.guardian, tree.host, tree.provider))
                or any(type(process.pid) is not int or process.pid <= 0
                       or type(process.start_ticks) is not int or process.start_ticks < 0
                       for process in (tree.guardian, tree.host, tree.provider))
                or len({tree.guardian, tree.host, tree.provider}) != 3
                or type(chat.provider_session_schema) is not int or chat.provider_session_schema != _SESSION_SCHEMA
                or not _bounded_text(chat.provider_session_id, 4096)
                or type(chat.initial_inputs) is not str or chat.initial_inputs != _OPENINGS[chat.backend]
                or not _bounded_text(chat.inputs, 2 * 1024 * 1024)
                or not chat.inputs.startswith(chat.initial_inputs)
                or not _bounded_text(chat.initial_transcript, 2 * 1024 * 1024)
                or not _bounded_text(chat.transcript, 2 * 1024 * 1024)
                or not chat.transcript.startswith(chat.initial_transcript)):
            raise ValueError("conversation evidence differs from its original chat/session/tree")
        if ((chat.backend == "claude" and chat.inputs != chat.initial_inputs)
                or (chat.backend == "codex"
                    and re.fullmatch(r"Hi\nCrashDiagnostics [0-9a-f]{32}\n", chat.inputs) is None)):
            raise ValueError("conversation evidence does not retain the exact completed setup inputs")
        _complete_transcript(chat.initial_transcript)
        _complete_transcript(chat.transcript)
    if ({chat.backend for chat in value.chats} != set(_MODELS)
            or len({chat.identity for chat in value.chats}) != 2):
        raise ValueError("conversation evidence must retain both distinct provider chats")
    first, second = value.chats
    if (first.tree.guardian != second.tree.guardian
            or len({first.tree.host, first.tree.provider, second.tree.host, second.tree.provider}) != 4):
        raise ValueError("the two conversations do not retain independent original host trees")


def _unit_invocation(guest):
    value = guest.ssh("/opt/seeddesk/account-session show --property=InvocationID --value").stdout.strip()
    if re.fullmatch(r"[0-9a-f]{32}", value) is None:
        raise RuntimeError("the running desktop service has no invocation identity")
    return value


def _read_chat(guest, tree, identity, backend):
    # Original births bracket every private/store read. Contents never appear
    # in failure messages, telemetry or the ordinary scenario's data parsing.
    with ExitStack() as scope:
        for process in (tree.guardian, tree.host, tree.provider):
            scope.enter_context(process.checked(guest))
        state = read_consent_evidence(guest, tree.provider.pid, identity,
                                     expected_birth=tree.provider.start_ticks)
    session = state.get("session")
    if (type(session) is not dict or set(session) != {"schema", "backend", "id"}
            or type(session.get("schema")) is not int
            or session["schema"] != _SESSION_SCHEMA or session.get("backend") != backend
            or not _bounded_text(session.get("id"), 4096)
            or type(state.get("provider_birth")) is not int
            or state.get("provider_birth") != tree.provider.start_ticks
            or not _bounded_text(state.get("inputs"), 2 * 1024 * 1024)
            or state.get("pending") is not None):
        raise RuntimeError("the retained provider has no completed original session/input state")
    _complete_transcript(state.get("transcript"))
    return state


def _require_original_tree(guest, chat, journal, observer, deadline):
    # Refuse dead/replaced originals before discovery; a new host with the
    # same UUID is never adopted as the tree this source retained.
    for process in (chat.tree.guardian, chat.tree.host, chat.tree.provider):
        process.require_current(guest)
    current = mutator_process.capture_chat_process_tree(
        guest, chat.backend, chat.identity, journal, observer=observer, deadline=deadline,
    )
    if current != chat.tree:
        raise RuntimeError("an original conversation tree changed before its handoff")


def validate_conversation_evidence(guest, evidence, journal, *, deadline) -> None:
    """Read-only shutdown admission for the exact source's still-live trees."""
    validate_conversation_evidence_value(evidence)
    evidence.observation.check()
    if evidence.observation.authority is not guest.observation_authority:
        raise RuntimeError("conversation evidence belongs to another guest")
    with operation_scope(deadline, guest=guest):
        observer = ApplicationObserver(guest)
        if (observer.read(deadline)["session_id"] != evidence.session
                or _unit_invocation(guest) != evidence.unit_invocation):
            raise RuntimeError("the conversation source session or service was replaced")
        for chat in evidence.chats:
            _require_original_tree(guest, chat, journal, observer, deadline)
            state = _read_chat(guest, chat.tree, chat.identity, chat.backend)
            if (state["session"]["id"] != chat.provider_session_id
                    or state["session"]["schema"] != chat.provider_session_schema
                    or state["inputs"] != chat.inputs or state["transcript"] != chat.transcript):
                raise RuntimeError("an original conversation changed after its source handoff")
        observer.read(deadline)
        evidence.observation.check()
        if _unit_invocation(guest) != evidence.unit_invocation:
            raise RuntimeError("the conversation service changed during its evidence read")


class GuestMutatorConversationsFixtures:
    def __init__(self, guest, bridge, observations):
        self._guest = guest
        self._bridge = bridge
        self._observations = observations
        self._journal = None
        self._baseline = None
        self._retired = False
        self._observer = None
        self._source_guardian = None
        self._unit_invocation = None
        self._retained = {}

    def begin(self, journal, *, deadline):
        deadline.check("adopting the running Mutator journal")
        self._journal = journal
        self._baseline = journal

    def journal(self, *, deadline):
        deadline.check("reading the running Mutator journal")
        return self._journal

    def current_journal(self):
        return self._journal

    def set_journal(self, journal):
        self._journal = journal

    def retain_live_session(self, guardian_pid, *, deadline):
        if self._observer is not None:
            raise RuntimeError("the original conversation session must be retained exactly once")
        with operation_scope(deadline, guest=self._guest):
            self._observer = ApplicationObserver(self._guest)
            guardians = mutator_process.capture_mutator_guardians(
                self._guest, observer=self._observer, deadline=deadline)
            matches = [guardian for guardian in guardians
                       if guardian is not None and guardian.pid == guardian_pid]
            if type(guardian_pid) is not int or len(matches) != 1:
                raise RuntimeError("the inherited Mutator has no exact current canonical guardian")
            self._source_guardian = matches[0]
            self._source_guardian.require_current(self._guest)
            self._unit_invocation = _unit_invocation(self._guest)
            self._observer.read(deadline)

    def _capture_completed_chat(self, backend, chat_id, *, deadline):
        if self._observer is None or backend in self._retained:
            raise RuntimeError("a conversation source must be captured exactly once")
        with operation_scope(deadline, guest=self._guest):
            identity = chat_identity(self._journal, chat_id)
            creations = re.findall(
                rf"mutator_chat_created(?:_deferred)? chat={chat_id} "
                rf"(?=[^\n]*identity={identity}(?: |$))"
                rf"(?=[^\n]*backend={backend}(?: |$))"
                r"[^\n]*\bmodel=([^ \n]+)", self._journal, re.MULTILINE,
            )
            if creations != [_MODELS[backend]]:
                raise RuntimeError("the source chat has no exact original model admission")
            tree = mutator_process.capture_chat_process_tree(
                self._guest, backend, identity, self._journal,
                observer=self._observer, deadline=deadline,
            )
            if tree.guardian != self._source_guardian:
                raise RuntimeError("the completed chat replaced its original guardian")
            state = _read_chat(self._guest, tree, identity, backend)
            if state["inputs"] != _OPENINGS[backend]:
                raise RuntimeError("the original provider did not consume exactly its first input")
            retained = RetainedConversation(
                identity, backend, creations[0], tree, state["session"]["schema"],
                state["session"]["id"], state["inputs"], state["transcript"],
                state["inputs"], state["transcript"],
            )
            if _unit_invocation(self._guest) != self._unit_invocation:
                raise RuntimeError("the service changed before its completed chat was retained")
            self._observer.read(deadline)
            self._retained[backend] = retained
            return tree.provider.pid

    def correlate_codex_host(self, guardian_pid, *, deadline):
        if (type(guardian_pid) is not int or self._source_guardian is None
                or self._source_guardian.pid != guardian_pid):
            raise RuntimeError("the Codex source guardian was not retained before its first turn")
        return self._capture_completed_chat("codex", 1, deadline=deadline)

    def agent_payload_pid(self, backend, *, deadline):
        if backend != "claude":
            raise ValueError("only the second Claude setup remains to be captured")
        return self._capture_completed_chat(backend, 2, deadline=deadline)

    def retained_provider(self, backend, pid, *, deadline):
        chat = self._retained[backend]
        if type(pid) is not int or pid != chat.tree.provider.pid:
            raise RuntimeError("the requested provider is not the retained original chat")
        with operation_scope(deadline, guest=self._guest):
            _require_original_tree(self._guest, chat, self._journal, self._observer, deadline)
            state = _read_chat(self._guest, chat.tree, chat.identity, backend)
            if (state["session"]["id"] != chat.provider_session_id
                    or state["session"]["schema"] != chat.provider_session_schema):
                raise RuntimeError("the retained provider's original session was replaced")
            if _unit_invocation(self._guest) != self._unit_invocation:
                raise RuntimeError("the retained provider's desktop service was replaced")
        return chat.tree.provider

    def conversation_evidence(self, incident, *, deadline):
        if type(incident) is not str or re.fullmatch(r"[0-9a-f]{32}", incident) is None:
            raise ValueError("conversation handoff needs the exact crash incident")
        with operation_scope(deadline, guest=self._guest):
            final = []
            for backend in ("codex", "claude"):
                chat = self._retained[backend]
                self.retained_provider(backend, chat.tree.provider.pid, deadline=deadline)
                state = _read_chat(self._guest, chat.tree, chat.identity, backend)
                expected = chat.initial_inputs + (f"CrashDiagnostics {incident}\n" if backend == "codex" else "")
                if (state["session"]["id"] != chat.provider_session_id or state["inputs"] != expected
                        or not state["transcript"].startswith(chat.initial_transcript)):
                    raise RuntimeError("the original conversation was replaced or received another input")
                final.append(replace(chat, inputs=state["inputs"], transcript=state["transcript"]))
            evidence = ConversationEvidence(self._observer.observation, self._observer.session,
                                            self._unit_invocation, tuple(final))
            validate_conversation_evidence(self._guest, evidence, self._journal, deadline=deadline)
            return evidence

    def chat_identity(self, chat_id, *, deadline):
        deadline.check("reading a chat identity from the journal")
        return chat_identity(self._journal, chat_id)

    def assert_crash_capsule_masked(self, codex_payload_pid, crash_incident_id, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            provider = self.retained_provider("codex", codex_payload_pid, deadline=deadline)
            provider.require_current(self._guest)
            require(
                self._guest.ssh(
                    ("sudo test ! -e "
                    f"/proc/{codex_payload_pid}/root{locations.resolve('PRIVATE_ROOT')}/"
                    f"application-crashes/{crash_incident_id}"),
                    check=False,
                ).returncode
                == 0,
                "the automatic crash capsule was visible inside an ordinary agent sandbox",
                "keep host journal and crash evidence masked until the authenticated consent portal releases one snapshot",
                (f"sudo ls -la /proc/{codex_payload_pid}/root{locations.resolve('PRIVATE_ROOT')}"),
            )
            provider.require_current(self._guest)

    def await_claude_first_turn(self, *, deadline):
        marker = "mutator_turn_completed turn=1 chat=2 backend=claude"
        before = self._baseline.count(marker)
        with operation_scope(deadline, guest=self._guest):
            self._journal, _ = wait_for_journal(
                self._guest, self._journal, lambda log: log.count(marker) > before, deadline.remaining
            )
            require(
                self._journal.count(marker) == before + 1,
                "the Claude chat did not complete its independent first turn",
                "inspect per-chat agent event routing",
                "journalctl -t seeddesk -o cat",
            )

    def retire_dependents(self, *, deadline):
        deadline.check("retiring the conversation fixture's observations")

    def restore_resources(self, *, deadline):
        deadline.check("releasing the conversation fixture")
        self._retired = True
