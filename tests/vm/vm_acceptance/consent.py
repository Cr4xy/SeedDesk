"""End-to-end consent smoke for private crash capsule/journal capture and real Mutator card click;
keyboard refusal, digest binding, frozen bytes, denial, and replay refusal are covered in
frontend::tests::conversations.
"""
from __future__ import annotations

from dataclasses import asdict, dataclass
import hashlib
import json
import re
from typing import TYPE_CHECKING
from uuid import UUID

if TYPE_CHECKING:
    from .guest import Guest

from .core import require
from .journal import wait_for_guest_path
from .mutator_chat import await_mutator_diagnostic, chat_identity
from .operation import Deadline
from .mutator_pointer import click_mutator_position, mutator_window_height, mutator_window_width
from .terminal import type_terminal_command
import atomic_file


# Read only the borrowed provider's private evidence and its own chat's durable
# transaction. The guardian/Guest remains the process owner. Both proc reads
# must see the original birth; replacing a PID never supplies a new result.
CONSENT_EVIDENCE_READER = r"""
import json, pathlib, sys, time
pid, identity, *expected_birth = sys.argv[1:]
proc = pathlib.Path('/proc') / pid
def birth():
    return int((proc / 'stat').read_text().rsplit(')', 1)[1].split()[19])
def read(path, limit, *, document=False):
    try:
        with path.open('rb') as source:
            value = source.read(limit + 1)
    except FileNotFoundError:
        return None
    if len(value) > limit:
        raise RuntimeError('conversation evidence exceeded its bound')
    return json.loads(value) if document else value.decode('utf-8')
started = birth()
if expected_birth and (len(expected_birth) != 1 or started != int(expected_birth[0])):
    raise RuntimeError('the original borrowed provider was replaced before its evidence read')
store = pathlib.Path('/home/seedtest/SeedDesk/.git/seeddesk/mutator-chats')
private = proc / 'root/tmp'
answer = {
    'provider_birth': started,
    'inputs': read(private / 'seeddesk-mutator-inputs', 2 * 1024 * 1024),
    'result': read(private / 'seeddesk-mutator-diagnostics', 2 * 1024 * 1024, document=True),
    'session': read(store / (identity + '.session'), 4096, document=True),
    'transcript': read(store / (identity + '.jsonl'), 2 * 1024 * 1024),
    'pending': read(store / (identity + '.diagnostic-v1'), 2 * 1024 * 1024, document=True),
    'now_unix_ms': time.time_ns() // 1000000,
}
if birth() != started:
    raise RuntimeError('the borrowed provider was replaced during its evidence read')
print(json.dumps(answer))
"""


def read_consent_evidence(guest: Guest, agent_pid: int, identity: str,
                          *, expected_birth: int | None = None) -> dict:
    if type(agent_pid) is not int or agent_pid <= 0 or re.fullmatch(r"[0-9a-f]{32}", identity) is None:
        raise ValueError("diagnostic evidence needs the exact provider PID and chat identity")
    if expected_birth is not None and (type(expected_birth) is not int or expected_birth < 0):
        raise ValueError("diagnostic evidence needs the original provider birth")
    birth_argument = "" if expected_birth is None else f" {expected_birth}"
    return json.loads(guest.ssh(
        f"sudo python3 - {agent_pid} {identity}{birth_argument} <<'PY'\n{CONSENT_EVIDENCE_READER}\nPY"
    ).stdout)


@dataclass(frozen=True)
class WaitingDiagnostic:
    request_id: str
    source_chat: str
    turn_epoch: int
    digest: str
    content: str
    provider_birth: int
    inputs: str


def waiting_diagnostic(evidence: dict, before: dict, identity: str, request: str,
                       incident: str | None) -> WaitingDiagnostic:
    """Bind the live original call to the exact frozen card before Share."""
    pending = evidence.get("pending")
    if not isinstance(pending, dict):
        raise ValueError("the displayed diagnostic card has no retained request")
    snapshot, consent = pending.get("snapshot"), pending.get("consent")
    if not isinstance(snapshot, dict) or not isinstance(consent, dict):
        raise ValueError("the diagnostic request has no complete snapshot/card binding")
    request_id = pending.get("request_id")
    if not isinstance(request_id, str) or str(UUID(request_id)) != request_id:
        raise ValueError("the diagnostic request has no canonical identity")
    content = snapshot.get("content")
    maximum = 256 * 1024 if incident is not None else 4096
    if not isinstance(content, str) or not 0 < len(content.encode("utf-8")) <= maximum:
        raise ValueError("the diagnostic snapshot has no bounded UTF-8 content")
    if not ("SeedDesk application crash evidence" in content and incident in content
            if incident is not None else "mutator_" in content):
        raise ValueError("the frozen snapshot does not identify the requested controller evidence")
    digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
    epoch = pending.get("source_turn_epoch")
    birth, original_birth = evidence.get("provider_birth"), before.get("provider_birth")
    inputs = evidence.get("inputs")
    if (
        type(pending.get("schema")) is not int or pending["schema"] != 1
        or pending.get("source_chat") != identity
        or consent.get("request_id") != request_id
        or type(epoch) is not int or epoch <= 0
        or type(consent.get("turn_epoch")) is not int or consent["turn_epoch"] != epoch
        or consent.get("backend") != "codex"
        or not isinstance(pending.get("source_model"), str) or not pending["source_model"]
        or pending.get("source_model") != consent.get("model")
        or not isinstance(evidence.get("session"), dict)
        or evidence["session"].get("backend") != "codex"
        or not isinstance(evidence["session"].get("id"), str) or not evidence["session"]["id"]
        or pending.get("source_session") != before.get("session")
        or evidence.get("session") != before.get("session")
        or type(birth) is not int or type(original_birth) is not int
        or birth <= 0 or birth != original_birth
        or snapshot.get("digest") != digest or consent.get("digest") != digest
        or type(snapshot.get("bytes")) is not int or snapshot["bytes"] != len(content.encode("utf-8"))
        or type(consent.get("bytes")) is not int or consent["bytes"] != snapshot["bytes"]
        or any(consent.get(field) != snapshot.get(field)
               for field in ("source", "scope", "captured_unix_ms"))
        or consent.get("reason") != pending.get("reason")
        or not isinstance(before.get("inputs"), str)
        or inputs != before["inputs"] + request + "\n"
    ):
        raise ValueError("the diagnostic card differs from its exact provider/request/turn/bytes")
    expires, now = pending.get("wait_deadline_unix_ms"), evidence.get("now_unix_ms")
    state = pending.get("state")
    if (not isinstance(state, dict) or state.get("state") != "awaiting"
            or state.get("requester_paused") is not False
            or consent.get("requester_paused") is not False
            or type(expires) is not int or type(now) is not int or now < 0 or expires <= now
            or evidence.get("result") is not None):
        raise ValueError("the original diagnostic call is no longer waiting for this Share")
    return WaitingDiagnostic(request_id, identity, epoch, digest, content, birth, inputs)


def _diagnostic_result_comparison(evidence: dict, waiting: WaitingDiagnostic) -> dict[str, bool]:
    result = evidence.get("result")
    present = isinstance(result, dict)
    return {
        "provider_birth": (type(evidence.get("provider_birth")) is int
                           and evidence["provider_birth"] == waiting.provider_birth),
        "inputs": evidence.get("inputs") == waiting.inputs,
        "pending_retired": evidence.get("pending") is None,
        "result_present": present,
        "returncode": present and type(result.get("returncode")) is int and result["returncode"] == 0,
        "stdout": present and result.get("stdout") == waiting.content,
        "stderr": present and result.get("stderr") == "",
    }


def require_original_diagnostic_result(evidence: dict, waiting: WaitingDiagnostic) -> None:
    """A continuation or recognizable-but-different capsule cannot satisfy this call."""
    failed = [name for name, passed in _diagnostic_result_comparison(evidence, waiting).items() if not passed]
    if failed:
        raise ValueError("the original waiting call did not receive exactly the approved frozen bytes: "
                         + ", ".join(failed))


def _retain_diagnostic_evidence(guest: Guest, waiting: WaitingDiagnostic, phase: str, value: dict) -> None:
    # These private operands were already read under the existing per-file
    # bounds and original provider birth. No new guest observation is needed.
    try:
        atomic_file.write_text(guest.work / f"diagnostic-consent-{waiting.request_id}-{phase}.json",
            json.dumps(value, ensure_ascii=True, separators=(",", ":")), encoding="utf-8")
    except OSError:
        # Optional local evidence must not hide the original portal failure.
        pass


def verify_raw_diagnostic_consent(
    guest: Guest,
    journal: str,
    agent_pid: int,
    application_crash_incident: str | None = None,
    *,
    deadline: Deadline,
    expected_birth: int | None = None,
) -> str:
    identity = chat_identity(journal, 1)
    result_path = f"/proc/{agent_pid}/root/tmp/seeddesk-mutator-diagnostics"
    def read():
        return read_consent_evidence(guest, agent_pid, identity, expected_birth=expected_birth)

    before = read()
    require(
        before.get("result") is None and before.get("pending") is None,
        "the diagnostic-consent check found a stale provider result or request",
        "give each fake provider sandbox its own empty /tmp",
        f"sudo ls -l {result_path}",
    )
    presented_before = journal.count("mutator_diagnostic_consent_presented")
    completed = re.compile(r"mutator_turn_completed turn=\d+ chat=1 backend=codex(?: |\n|$)")
    turns_before = len(completed.findall(journal))
    request = (f"CrashDiagnostics {application_crash_incident}"
               if application_crash_incident is not None else "Diagnostics")
    type_terminal_command(guest, request)
    journal = await_mutator_diagnostic(
        guest, journal,
        lambda log: log.count("mutator_diagnostic_consent_presented") > presented_before,
        "the provider's diagnostic request never reached a displayed permission card",
        "freeze the controller evidence and present its card before enabling Share once",
        timeout_seconds=deadline.remaining,
    )
    waiting = waiting_diagnostic(
        read(), before, identity, request,
        application_crash_incident,
    )
    _retain_diagnostic_evidence(guest, waiting, "waiting", asdict(waiting))
    width, height = mutator_window_width(journal), mutator_window_height(journal)
    card_width = max(320, min(width - 48, 680))
    card_height = max(360, min(height - 48, 500))
    card_x, card_y = (width - card_width) // 2, (height - card_height) // 2
    button_width = (card_width - 2 * 24 - 2 * 10) // 3
    share = (card_x + 24 + button_width + 10 + button_width // 2,
             card_y + card_height - 24 - 38 + 38 // 2)
    journal = click_mutator_position(guest, share, "Some(ShareDiagnostic)")
    # The provider writes its result before completing this turn. Waiting for
    # that positive completion also proves that the result is no partial file.
    journal = await_mutator_diagnostic(
        guest, journal,
        lambda log: len(completed.findall(log)) > turns_before,
        "the provider did not continue after the real diagnostic consent press",
        "carry out the Share once press and answer the waiting diagnostic portal client",
        timeout_seconds=deadline.remaining,
    )
    require(
        len(completed.findall(journal)) == turns_before + 1,
        "the diagnostic share completed more than its one original provider turn",
        "deliver the snapshot once to the waiting call instead of starting a continuation",
        "journalctl -t seeddesk -o cat",
    )
    require(
        wait_for_guest_path(
            guest,
            f"/home/seedtest/SeedDesk/.git/seeddesk/mutator-chats/{identity}.diagnostic-v1",
            present=False, seconds=deadline.remaining,
        ),
        "the delivered diagnostic request did not retire",
        "retire the exact transaction after the original portal connection receives its outcome",
        "journalctl -t seeddesk -o cat",
    )
    evidence = read()
    _retain_diagnostic_evidence(guest, waiting, "result", {
        "observed": {key: evidence.get(key) for key in ("provider_birth", "inputs", "pending", "result")},
        "comparison": _diagnostic_result_comparison(evidence, waiting),
    })
    require_original_diagnostic_result(evidence, waiting)
    return journal
