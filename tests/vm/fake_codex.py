#!/usr/bin/python3
"""Deterministic Codex app-server double for the isolated VM acceptance layer."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import shlex
import socket
import subprocess
import sys
import time
import tomllib
import uuid

# The doubles are installed on their own, away from this checkout, so the
# shared MCP probe is reached where the runtime setup installs it. Its own
# directory comes first for a double run straight out of the repository.
sys.path.insert(0, "/usr/share/seeddesk-vm-doubles")
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
try:
    import fake_mcp
except ImportError:  # pragma: no cover - only a hand-run double reaches this
    fake_mcp = None
import fake_provider_timing

# The one server SeedDesk declares to every chat.
DECLARED_MCP_SERVER = "seeddesk_vm"


# The real app-server stores threads in the chat's private native profile,
# which outlives one provider process. The double uses that profile too, so
# resuming a thread it never stored fails here for the same reason it fails there.
STATE = Path(os.environ.get("CODEX_HOME", str(Path.home() / ".codex")))
THREADS = STATE / "seeddesk-fake-threads"
GOALS = STATE / "fixture-goals"
OBSERVATIONS = (Path(os.environ["SEEDDESK_FAKE_OBSERVATIONS"])
                if "SEEDDESK_FAKE_OBSERVATIONS" in os.environ else None)
# Mutator prepends a local-time header (tested in Rust); the double strips it so logged and echoed
# messages match what the user typed.
SEND_TIME = re.compile(r"\[Sent \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [+-]\d{2}:\d{2}\]\n\n")

# One turn reserved for the Mutator VM layer's provider-activity scenario.
# The exact strings are mirrored by vm_test.py, which reads the durable
# transcript and activity journal rather than trusting this process's output.
PROVIDER_ACTIVITY_TRIGGER = "Show provider activity"
PROVIDER_ACTIVITY_BEFORE = "I will run the visible fixture command now."
PROVIDER_ACTIVITY_AFTER = "The visible fixture command has finished."
PROVIDER_ACTIVITY_LINES = tuple(
    f"provider-activity-line-{line:02d}" for line in range(1, 19)
)
PROVIDER_ACTIVITY_MARKER = "/tmp/seeddesk-provider-activity-command"
PROVIDER_ACTIVITY_CALLS = 256

# Graphical VM mode holds the first ordinary answer after chunk 1 until the Mutator journals and
# draws it, preventing busy-guest frame coalescing.
# Isolated process tests use immediate timing and never wait on this fence.
STREAM_FENCE_MESSAGES = frozenset(("Hi", "Smoke"))
STREAM_FENCE_HELD = Path("/tmp/seeddesk-fake-codex-stream-held")
STREAM_FENCE_RELEASE = Path("/tmp/seeddesk-fake-codex-stream-release")


# The models the Prepare-chat triggers ask for, as Claude, Codex and Gemini.
# A harness hands the ones its picker offers; these are the fallback.
PREPARE_MODELS = tuple(
    os.environ.get(
        "SEEDDESK_FAKE_PREPARE_MODELS",
        "claude:claude-opus-5-5 codex:gpt-6-astra gemini:gemini-4-neon-xhigh",
    ).split()
)


def provider_activity_command() -> str:
    marker = os.environ.get(
        "SEEDDESK_FAKE_ACTIVITY_MARKER", PROVIDER_ACTIVITY_MARKER
    )
    arguments = " \\\n".join(
        f"  {shlex.quote(line)}" for line in PROVIDER_ACTIVITY_LINES
    )
    return (
        "printf '%s\\n' \\\n"
        f"{arguments} \\\n"
        f"  > {shlex.quote(marker)}"  # atomic-write: exempt the tests read the marker only after this subprocess.run returned; the visible command text is asserted verbatim
    )


def provider_activity_extra_command(index: int) -> str:
    """One harmless distinct command used to fill the retained activity bound."""
    return f"printf 'provider-activity-extra-{index:03d}\\n' >/dev/null"


def selection_fixture_message(message: int, lines: int) -> str:
    # Keep the 20,000-line case below the projection's per-message byte bound.
    # Its visible suffix has ordinary-width text to select with the same drag.
    return "".join(
        (f"row {line:05d}\n" if lines == 20000 and line < lines - 32 else
         f"Selection fixture {message:03d} row {line:05d}: alpha beta gamma delta.\n")
        for line in range(lines)
    )


def diagnostic_client_result(client: str, request: list[str]) -> dict:
    result = subprocess.run(
        [client, "--seeddesk-mutator-diagnostics-client", *request],
        check=False,
        capture_output=True,
        # Intentionally omit timeout: hosted tests advance the session clock and guest cases bound
        # waits and reap the guest.
        # Capture raw bytes because text mode's universal-newline conversion changes approved
        # snapshots.
    )
    return {"returncode": result.returncode,
            "stdout": result.stdout.decode("utf-8"),
            "stderr": result.stderr.decode("utf-8")}


# The build broker's request, as `make check` sends it through the copied
# build client (`build_broker_request` in crates/seeddesk-mutator/src/gate/
# protocol.rs): the protocol word, the chat's credential and the operation.
BUILD_BROKER_PROTOCOL_MAGIC = "seeddesk-mutator-build-v2"

# The client a backgrounded `make check` leaves running: it holds the gate's
# connection, reading what the gate prints, until the gate ends or the
# provider that started it is reaped with everything it started.
GATE_CLIENT = """
import socket, sys
connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
connection.connect(sys.argv[1])
connection.sendall(sys.argv[2].encode())
connection.shutdown(socket.SHUT_WR)
while connection.recv(65536):
    pass
"""


def start_gate_client(kind: str, command: str | None = None) -> None:
    """Start this chat's gate in a client that outlives this turn, or with
    `command` the focused command `make focused CMD=<command>` asks for: its
    one command line travels as a JSON string."""
    request = (
        f"{BUILD_BROKER_PROTOCOL_MAGIC}\n"
        f"{os.environ['SEEDDESK_MUTATOR_BUILD_CREDENTIAL']}\n{kind}\n"
    )
    if command is not None:
        request += json.dumps(command) + "\n"
    subprocess.Popen(
        [sys.executable, "-B", "-c", GATE_CLIENT,
         os.environ["SEEDDESK_MUTATOR_BUILD_SOCKET"], request],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )


def make_check_outcome() -> Path:
    return mutator_input_log().with_name("seeddesk-mutator-make-check")


def run_make_check(kind: str = "acceptance", command: str | None = None) -> None:
    """Run a synchronous brokered gate (`acceptance`, `flake_gate`, or focused `command`) within the
    turn, recording every output/error frame and exit status.
    """
    request = (
        f"{BUILD_BROKER_PROTOCOL_MAGIC}\n"
        f"{os.environ['SEEDDESK_MUTATOR_BUILD_CREDENTIAL']}\n{kind}\n"
    )
    if command is not None:
        request += json.dumps(command) + "\n"
    connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    said, status = [], None
    try:
        connection.connect(os.environ["SEEDDESK_MUTATOR_BUILD_SOCKET"])
        connection.sendall(request.encode())
        connection.shutdown(socket.SHUT_WR)
        received = b""
        while chunk := connection.recv(65536):
            received += chunk
    finally:
        connection.close()
    offset = 0
    while offset + 5 <= len(received):
        kind = received[offset]
        length = int.from_bytes(received[offset + 1:offset + 5], "big")
        payload = received[offset + 5:offset + 5 + length]
        offset += 5 + length
        if kind in (1, 2, 4):
            said.append(payload.decode(errors="replace"))
        if kind == 3:
            raw = int.from_bytes(payload, "big", signed=True)
            status = raw >> 8 if raw & 0x7F == 0 else 128 + (raw & 0x7F)
        elif kind == 4 and status is None:
            status = 1
    fake_provider_timing.publish_whole(
        make_check_outcome(),
        json.dumps({"status": status, "output": "".join(said)}),
        encoding="utf-8",
    )


def gate_park_outcome() -> Path:
    return mutator_input_log().with_name("seeddesk-fake-gate-park.json")


def park_running_gate(declared: dict | None, *, by_attempt: bool, phase: str | None = None) -> None:
    """
    Park the active gate once its source is known (`inspect_gate` with `park`, or `by_attempt` via
    `park_gate`) and record the response.
    An accepted park returns immediately like a refusal; the host reaps this process only after the
    turn ends.
    """
    if fake_mcp is None or declared is None:
        raise RuntimeError("the declared MCP server is unavailable")
    (_, server), = declared.items()
    tool = (str(server["command"]), list(server.get("args", [])), dict(server.get("env", {})))
    outcome = None
    # counted wait: exempt the hosted MCP server tells a client nothing on its own, so this stand-in asks again,
    # paced and bounded with its sleep
    for _ in range(2400):
        # Wait for the background client's admission, not for jobs to start.
        # Once an attempt has a source, make exactly one park call: a refused
        # preparation must remain visible to the hosted test, never retried.
        inspected = fake_mcp.probe(*tool, call="inspect_gate", call_arguments={})
        state = inspected["call"]["structured"] or {}
        if not state.get("active") or not state.get("revision_oid") \
                or (phase is not None and state.get("phase") != phase):
            # sleep: exempt waiting for the background client's admission
            time.sleep(0.05)
            continue
        if not by_attempt:
            answered = fake_mcp.probe(
                *tool,
                call="inspect_gate",
                call_arguments={"park": True},
                timeout_seconds=130,
            )
        else:
            answered = fake_mcp.probe(
                *tool,
                call="park_gate",
                call_arguments={"attempt_id": state["attempt_id"]},
                timeout_seconds=130,
            )
        outcome = answered["call"]
        break
    fake_provider_timing.publish_whole(
        gate_park_outcome(), json.dumps({"outcome": outcome}), encoding="utf-8"
    )


def emit(message: dict[str, object]) -> None:
    print(json.dumps(message, separators=(",", ":")), flush=True)


def mutator_input_log() -> Path:
    """
    Path where Mutator inputs are logged; inside a chat sandbox `/tmp` is a private tmpfs read by
    the VM layer via `/proc/<pid>/root`.
    Outside-sandbox harness tests set `SEEDDESK_FAKE_INPUT_LOG` to avoid writing to shared `/tmp`.
    """
    return Path(os.environ.get("SEEDDESK_FAKE_INPUT_LOG", "/tmp/seeddesk-mutator-inputs"))


def prepared_chat_outcome() -> Path:
    return mutator_input_log().with_name("seeddesk-mutator-prepared-chat")


def opened_worktree_outcome() -> Path:
    """Where this process records what its last open_worktree call returned,
    and what committing in the opened worktree from inside the sandbox did."""
    return mutator_input_log().with_name("seeddesk-mutator-opened-worktree")


def thread_start_record() -> Path:
    """Where this process records what it was started in: the working
    directory the Mutator gave the thread and the process, whether its
    preamble names the worktree tool, and the instructions file it found."""
    return mutator_input_log().with_name("seeddesk-mutator-thread-start")


def landing_park_outcome() -> Path:
    """
    Path beside the message log recording `park_until_landed` outcomes (`parked`, immediate answer,
    or refused).
    Even a parked call returns before the turn ends and the host reaps this process.
    """
    return mutator_input_log().with_name("seeddesk-mutator-landing-park")


def park_until_landed(declared: dict | None, chats: list[str]) -> None:
    try:
        if fake_mcp is None or declared is None:
            raise RuntimeError("the declared MCP server is unavailable")
        (_, server), = declared.items()
        document = {
            "tool_result": fake_mcp.probe(
                str(server["command"]),
                list(server.get("args", [])),
                dict(server.get("env", {})),
                call="park_until_landed",
                call_arguments={"chats": chats},
                timeout_seconds=130,
            )
        }
    except Exception as error:  # noqa: BLE001 - fixture records the exact failure
        document = {"probe_error": f"{type(error).__name__}: {error}"}
    fake_provider_timing.publish_whole(
        landing_park_outcome(), json.dumps(document), encoding="utf-8"
    )



def tool_call_outcome(tool: str) -> Path:
    return mutator_input_log().with_name(f"seeddesk-mutator-tool-{tool}")


def call_tool(declared: dict | None, tool: str, arguments: dict) -> None:
    """Call the typed MCP tool `tool` with exactly `arguments`, as an agent
    does, and record the answer: the one trigger every tool a test drives
    without a trigger of its own shares."""
    try:
        if fake_mcp is None or declared is None:
            raise RuntimeError("the declared MCP server is unavailable")
        (_, server), = declared.items()
        document = {
            "tool_result": fake_mcp.probe(
                str(server["command"]),
                list(server.get("args", [])),
                dict(server.get("env", {})),
                call=tool,
                call_arguments=arguments,
                # Each agent call has a distinct MCP request identity even
                # though this double opens a bridge connection per call.
                request_id=uuid.uuid4().hex,
                timeout_seconds=130,
            )
        }
    except Exception as error:  # noqa: BLE001 - fixture records the exact failure
        document = {"probe_error": f"{type(error).__name__}: {error}"}
    fake_provider_timing.publish_whole(
        tool_call_outcome(tool), json.dumps(document), encoding="utf-8"
    )


def park_until_restarted(declared: dict | None, commit: str | None) -> None:
    try:
        if fake_mcp is None or declared is None:
            raise RuntimeError("the declared MCP server is unavailable")
        (_, server), = declared.items()
        document = {"tool_result": fake_mcp.probe(
            str(server["command"]), list(server.get("args", [])),
            dict(server.get("env", {})), call="park_until_restarted",
            call_arguments={} if commit is None else {"commit": commit},
            timeout_seconds=130,
        )}
    except Exception as error:  # noqa: BLE001 - fixture records the exact failure
        document = {"probe_error": f"{type(error).__name__}: {error}"}
    fake_provider_timing.publish_whole(
        mutator_input_log().with_name("seeddesk-mutator-restart-park"),
        json.dumps(document), encoding="utf-8"
    )


def mutator_send_time_log() -> Path:
    """Path beside the message log recording one send-time line per message so the VM layer pairs
    each message with its Mutator timestamp.
    """
    messages = mutator_input_log()
    return messages.with_name(messages.name + "-send-times")


def split_send_time(text: str) -> tuple[str, str]:
    """Split a message into `(send_time, body)`, reporting `'unstamped'` when absent so missing
    conversation-clock stamps remain visible.
    """
    stamp = SEND_TIME.match(text)
    if stamp is None:
        return "unstamped", text
    return stamp.group().strip(), text[stamp.end() :]


def carried_fixture_input(text: str) -> str:
    """Extract the fixture command after Mutator launch or continuation notice framing while
    preserving the complete framed prompt in the input log.
    """
    if not text.startswith("=== The Mutator wrote ===\n"):
        return text
    for heading in ("=== The user now writes ===", "=== The Mutator now writes ==="):
        _, found, message = text.partition(f"\n\n{heading}\n")
        if found:
            return message.partition("\n\n=== The Mutator wrote after the opening ===\n")[0]
    return text


def record_thread_model(thread_id: str, model: str) -> None:
    """Persist the Mutator-declared model beside the thread on every thread request; the VM layer
    reads it back to prove start and resume ran on the same fixed model.
    """
    fake_provider_timing.private_directory(THREADS, exist_ok=True)
    fake_provider_timing.publish_whole(THREADS / f"{thread_id}.model", f"{model}\n", encoding="utf-8")
    if OBSERVATIONS is not None and OBSERVATIONS != STATE:
        models = OBSERVATIONS / "thread-models"
        fake_provider_timing.private_directory(models, exist_ok=True)
        fake_provider_timing.publish_whole(models / f"{thread_id}.model", f"{model}\n", encoding="utf-8")


def store_thread_turns(thread_id: str, turns: int) -> None:
    """Atomically write the thread's turn count so a resuming process never reads a truncated file
    when continuing turn and item identities.
    """
    fake_provider_timing.private_directory(THREADS, exist_ok=True)
    fake_provider_timing.publish_whole(THREADS / thread_id, f"{turns}\n", encoding="utf-8")


def fork_source(thread_id: str) -> bool:
    """Resolve the requested identity only within the chat's staged lineage."""
    matches = [
        path
        for directory in ("sessions", "archived_sessions")
        for path in (STATE / directory).rglob("*.jsonl")
        if path.stem.endswith(thread_id) and path.is_file() and not path.is_symlink()
    ]
    if len(matches) != 1:
        return False
    with matches[0].open(encoding="utf-8") as rollout:
        header = json.loads(rollout.readline())
    return header["type"] == "session_meta" and header["payload"]["id"] == thread_id


def thread_response(request_id: object, thread_id: str, path: Path | None = None, params: dict | None = None) -> None:
    params = params or {}
    thread = {"id": thread_id, "daybreakEnabled": params.get("daybreakEnabled", False)}
    if path is not None:
        thread["path"] = str(path)
        with path.open(encoding="utf-8") as rollout:
            thread["forkedFromId"] = json.loads(rollout.readline())["payload"].get("forked_from_id")
    emit(
        {
            "id": request_id,
            "result": {
                "thread": thread,
                "model": params.get("model", "fake"),
                "modelProvider": "openai",
                "reasoningEffort": params.get("config", {}).get("model_reasoning_effort"),
                "serviceTier": params.get("serviceTier"),
                "cwd": "/home/seedtest/SeedDesk",
                "approvalPolicy": "never",
                "approvalsReviewer": "user",
                "sandbox": {"type": "dangerFullAccess"},
            },
        }
    )


# Account rate-limit fixture: the separately metered model is intentionally most consumed so tests
# verify the plan's weekly window still binds.
# Reset timestamps sit far enough out that guest clock skew cannot turn countdowns into past ones.
RATE_LIMITS = {
    "rateLimits": {
        "limitId": "codex",
        "limitName": None,
        "primary": {
            "usedPercent": 62,
            "windowDurationMins": 10080,
            "resetsAt": 4102444800,
        },
        "secondary": None,
        "planType": "pro",
    },
    "rateLimitsByLimitId": {
        "codex": {
            "limitId": "codex",
            "limitName": None,
            "primary": {
                "usedPercent": 62,
                "windowDurationMins": 10080,
                "resetsAt": 4102444800,
            },
            "secondary": {
                "usedPercent": 5,
                "windowDurationMins": 300,
                "resetsAt": 4102444800,
            },
        },
        "codex_fakemodel": {
            "limitId": "codex_fakemodel",
            "limitName": "Fake Model",
            "primary": {
                "usedPercent": 91,
                "windowDurationMins": 10080,
                "resetsAt": 4102444800,
            },
            "secondary": None,
        },
    },
    "rateLimitResetCredits": {"availableCount": 0, "credits": []},
}


def turn_token_usage(turns: int) -> dict[str, int]:
    """Return deterministic per-turn-stepped token counts in app-server shape; the real server never
    reports price, so Mutator derives cost from these counts and published model rates.
    """
    return {
        "totalTokens": turns * 11_000,
        "inputTokens": turns * 10_000,
        "cachedInputTokens": turns * 6_000,
        "cacheWriteInputTokens": 0,
        "outputTokens": turns * 1_000,
        "reasoningOutputTokens": turns * 400,
    }


def window_control_session(declared: dict) -> None:
    """Accept bounded fixture operations from the VM inside this live sandbox."""
    request_path = STATE / "seeddesk-window-request.json"
    response_path = STATE / "seeddesk-window-response.json"
    ready = STATE / "seeddesk-window-ready"
    # Resolved before the readiness marker is written. The VM waits on that
    # marker, so a fixture that announced itself and then died of its own
    # configuration would leave the case blaming the session it never began.
    if fake_mcp is None or declared is None:
        raise RuntimeError("the declared MCP server is unavailable")
    (_, server), = declared.items()
    seen = None
    # The owning scenario explicitly finishes this wire; its independently
    # bounded fixture/session retirement ends the provider on every failure.
    # An unrelated elapsed lifetime must not expire before an admitted step.
    client = fake_mcp.Client(server["command"], list(server.get("args", [])), dict(server.get("env", {})))
    try:
        fake_provider_timing.publish_whole(ready, "ready", encoding="utf-8")
        while True:
            # The double runs in the guest too, where only it and its own
            # helpers are installed, so the scenario's next request is looked
            # for again rather than watched for.
            try:
                request = json.loads(request_path.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                time.sleep(0.05)  # sleep: exempt no request yet, and nothing installed here announces one
                continue
            if request["id"] == seen:
                time.sleep(0.05)  # sleep: exempt no new request yet, and nothing installed here announces one
                continue
            seen = request["id"]
            if request.get("finish"):
                return
            arguments = request["arguments"]
            if "sequence" in arguments:
                calls = client.sequence(arguments["sequence"], STATE / "seeddesk-window-capture.png", retry_busy=True)
                result = {"call": {"sequence_calls": calls, "image_bytes": calls[-1]["image_bytes"]}}
            else:
                result = client.call("window_control", arguments, STATE / "seeddesk-window-capture.png")
            fake_provider_timing.publish_whole(response_path, json.dumps({"id": seen, "result": result}),
                                               encoding="utf-8")
    finally:
        try:
            client.close()
        finally:
            ready.unlink(missing_ok=True)


def app_server(declared: dict | None) -> int:
    provider_incarnation = uuid.uuid4().hex
    turn_number = 0
    # Never derive `thread_id` from PID: each chat provider runs in its own PID namespace with the
    # same small PID, causing cross-chat thread collisions and reused item IDs on resume.
    thread_id = f"thread-seeddesk-{uuid.uuid4().hex}"
    input_log = mutator_input_log()
    send_time_log = mutator_send_time_log()
    pending_question = None
    for line in sys.stdin:
        message = json.loads(line)
        method = message.get("method")
        request_id = message.get("id")
        if method is None and pending_question is not None and request_id == pending_question[0]:
            question_id, question_thread, question_turn = pending_question
            with input_log.with_name(input_log.name + "-question-replies").open("a", encoding="utf-8") as replies:
                replies.write(json.dumps(message) + "\n")
            emit({"method": "serverRequest/resolved", "params": {"threadId": question_thread, "requestId": question_id}})
            emit({"method": "turn/completed", "params": {"threadId": question_thread, "turn": {"id": question_turn, "status": "completed", "items": []}}})
            pending_question = None
        elif method == "turn/steer":
            if pending_question is None or message["params"]["expectedTurnId"] != pending_question[2]:
                emit({"id": request_id, "error": {"code": -32600, "message": "The requested turn is no longer active"}})
            else:
                _, text = split_send_time(message["params"]["input"][0]["text"])
                with input_log.open("a", encoding="utf-8") as log:
                    log.write(text + "\n")
                emit({"id": request_id, "result": {"turnId": pending_question[2]}})
                emit({"method": "item/agentMessage/delta", "params": {"threadId": thread_id, "itemId": "independent-steer", "delta": "Independent work continued while the question was open."}})
        elif method == "initialize":
            emit({"id": request_id, "result": {"userAgent": "SeedDesk fake Codex"}})
        elif method == "initialized":
            continue
        elif method == "account/read":
            emit({"id": request_id, "result": {"account": {
                "type": "chatgpt", "email": "codex@example.invalid", "planType": "plus",
            }}})
        elif method == "model/list":
            # Usage refreshes also discover account-specific programs. This
            # double grants none; Blue tests provide their own explicit facts.
            emit({"id": request_id, "result": {"data": [], "nextCursor": None}})
        elif method == "account/rateLimits/read":
            # The account question a usage reading asks. It starts no thread,
            # so the double answers it from a process that never becomes a
            # chat, exactly as the real app server does.
            emit({"id": request_id, "result": RATE_LIMITS})
        elif method == "thread/list":
            emit({"id": request_id, "result": {"data": [], "nextCursor": None}})
        elif method == "thread/goal/set":
            params = message["params"]
            # The supplied budget is the remainder. The private copy starts
            # its own meter, without charging the parent a second time.
            goal = {**params, "tokensUsed": 0}
            fake_provider_timing.private_directory(GOALS, exist_ok=True)
            fake_provider_timing.publish_whole(GOALS / params["threadId"], json.dumps(goal))
            emit({"id": request_id, "result": {"goal": goal}})
        elif method == "thread/goal/get":
            goal_path = GOALS / message["params"]["threadId"]
            goal = json.loads(goal_path.read_text(encoding="utf-8")) if goal_path.is_file() else None
            emit({"id": request_id, "result": {"goal": goal}})
        elif method in ("thread/start", "thread/resume", "thread/fork"):
            params = message.get("params", {})
            # Require the declared MCP server only on thread start/resume/fork; account usage-only
            # processes never start a thread and must not launch an unused MCP bridge.
            if declared is None:
                emit(
                    {
                        "id": request_id,
                        "error": {
                            "code": -32602,
                            "message": (
                                "Mutator started a thread without declaring exactly "
                                f"one MCP server named {DECLARED_MCP_SERVER}"
                            ),
                        },
                    }
                )
                continue
            instructions = params.get("developerInstructions", "")
            # Rust unit tests prove the contract's detailed semantics. This
            # stable version marker keeps the VM double coupled to that tested
            # contract without coupling it to prose that agents merely read.
            if "SeedDesk Mutator acceptance contract v1" not in instructions:
                emit(
                    {
                        "id": request_id,
                        "error": {
                            "code": -32602,
                            "message": "Mutator omitted its mandatory validation preamble",
                        },
                    }
                )
                continue
            model = params.get("model")
            if not isinstance(model, str) or not model:
                emit(
                    {
                        "id": request_id,
                        "error": {
                            "code": -32602,
                            "message": "Mutator omitted the chat's exact model",
                        },
                    }
                )
                continue
            if method == "thread/resume":
                # Taking a thread up again continues it, item identities
                # included: a resumed process that restarted them would
                # overwrite the transcript the earlier process recorded.
                thread_id = message.get("params", {}).get("threadId", "")
                stored = THREADS / thread_id if thread_id else None
                if stored is None or not stored.is_file():
                    emit(
                        {
                            "id": request_id,
                            "error": {
                                "code": -32602,
                                "message": f"no stored thread {thread_id}",
                            },
                        }
                    )
                    continue
                turn_number = int(stored.read_text(encoding="utf-8").strip() or 0)
            native_path = None
            inherited_goal = None
            if method == "thread/fork":
                if "path" in params or not fork_source(params["threadId"]) or not params.get("deferGoalContinuation"):
                    emit({"id": request_id, "error": {"message": "fork needs private history and deferred goal continuation"}})
                    continue
                thread_id = str(uuid.uuid4())
                native_path = STATE / "sessions" / f"rollout-{thread_id}.jsonl"
                native_path.parent.mkdir(parents=True, exist_ok=True)
                fake_provider_timing.publish_whole(native_path, json.dumps({
                    "type": "session_meta", "payload": {"id": thread_id, "forked_from_id": params["threadId"]}
                }) + "\n", encoding="utf-8")
                store_thread_turns(thread_id, 0)
                goal_path = GOALS / params["threadId"]
                if goal_path.is_file():
                    inherited_goal = json.loads(goal_path.read_text(encoding="utf-8"))
                    inherited_goal["threadId"] = thread_id
                    fake_provider_timing.publish_whole(GOALS / thread_id, json.dumps(inherited_goal))
            elif method == "thread/resume":
                candidate = STATE / "sessions" / f"rollout-{thread_id}.jsonl"
                if candidate.is_file():
                    native_path = candidate
            record_thread_model(thread_id, model)
            instructions_file = Path(os.getcwd()) / "AGENTS.md"
            fake_provider_timing.publish_whole(
                thread_start_record(),
                json.dumps(
                    {
                        "method": method,
                        "thread_id": thread_id,
                        "source_thread": params.get("threadId"),
                        "defer_goal": params.get("deferGoalContinuation"),
                        "inherited_goal": inherited_goal,
                        "native_path": str(native_path) if native_path else None,
                        "cwd": params.get("cwd"),
                        "process_cwd": os.getcwd(),
                        "preamble_names_open_worktree": "open_worktree" in instructions,
                        "agents_md": instructions_file.read_text(encoding="utf-8")
                        if instructions_file.is_file()
                        else None,
                    }
                ),
                encoding="utf-8",
            )
            thread_response(request_id, thread_id, native_path, params)
            if turn_number:
                # Replay cumulative `thread/tokenUsage/updated` on resume before answering, matching
                # the real app server and testing that clients do not double-charge earlier turns.
                emit(
                    {
                        "method": "thread/tokenUsage/updated",
                        "params": {
                            "threadId": thread_id,
                            "turnId": f"turn-{turn_number}",
                            "tokenUsage": {
                                "total": turn_token_usage(turn_number),
                                "last": turn_token_usage(turn_number),
                                "modelContextWindow": 121600,
                            },
                        },
                    }
                )
        elif method == "turn/start":
            turn_number += 1
            sent_at, text = split_send_time(message["params"]["input"][0]["text"])
            with input_log.open("a", encoding="utf-8") as log:
                log.write(text + "\n")
            with send_time_log.open("a", encoding="utf-8") as log:
                log.write(sent_at + "\n")
            # A thread exists from its first turn on, exactly as the real
            # app-server's stored one does, and carries how far it has come.
            store_thread_turns(thread_id, turn_number)
            turn_id = f"turn-{turn_number}"
            item_id = f"message-{turn_number}"
            stream_control = fake_provider_timing.ProviderTurnControl.armed(
                provider_incarnation, request_id, thread_id, turn_number,
            )
            crash_diagnostics = re.fullmatch(
                r"CrashDiagnostics ([0-9a-f]{32})", text
            )
            build_diagnostics = re.fullmatch(r"BuildDiagnostics ([a-zA-Z0-9_.-]+)", text)
            if (
                text == "Diagnostics"
                or crash_diagnostics is not None
                or build_diagnostics is not None
            ):
                # Block this turn on the authenticated diagnostics portal until the VM layer makes
                # the trusted card visible and physically clicks Share once before returning host
                # journal or crash bytes.
                client = os.environ["SEEDDESK_MUTATOR_DIAGNOSTICS_CLIENT"]
                request = (
                    [
                        "capsule",
                        crash_diagnostics.group(1),
                        "262144",
                        "Verify the VM application crash capsule consent path",
                    ]
                    if crash_diagnostics is not None
                    else [
                        "journal",
                        "30",
                        "4096",
                        "Verify the VM consent path",
                    ]
                )
                if build_diagnostics is not None:
                    request = [
                        "build", build_diagnostics.group(1), "4096",
                        "Read this frozen test build log",
                    ]
                result = diagnostic_client_result(client, request)
                fake_provider_timing.publish_whole(Path("/tmp/seeddesk-mutator-diagnostics"),
                    json.dumps(result),
                    encoding="utf-8",
                )
            if text.startswith("PrepareChatBatch "):
                # The typed tool prepares one chat. A model uses the retained
                # stdin interface for a bounded fleet, whose complete shared
                # opening still travels as inert input rather than shell text.
                client = os.environ["SEEDDESK_MUTATOR_PREPARE_CHAT_CLIENT"]
                result = subprocess.run(
                    [
                        client,
                        "--seeddesk-mutator-prepare-chat",
                        PREPARE_MODELS[0],
                        "2",
                        PREPARE_MODELS[1],
                        "1",
                        PREPARE_MODELS[2],
                        "1",
                    ],
                    input=text[len("PrepareChatBatch ") :] + "\n",
                    check=False,
                    capture_output=True,
                    text=True,
                    # No limit of its own: what bounds a provider's command is
                    # the case's wait for the outcome this turn publishes.
                )
                document = {
                    "returncode": result.returncode,
                    "stdout": result.stdout,
                    "stderr": result.stderr,
                }
                fake_provider_timing.publish_whole(prepared_chat_outcome(),
                    json.dumps(document),
                    encoding="utf-8",
                )
            elif text.startswith("PrepareChatMulti "):
                # One typed request may carry several independent openings,
                # each with its own ordered model/count fleet. The whole
                # proposal remains blocked on one trusted card.
                first_opening = text[len("PrepareChatMulti ") :]
                try:
                    if fake_mcp is None or declared is None:
                        raise RuntimeError("the declared MCP server is unavailable")
                    (_, server), = declared.items()
                    document = {
                        "tool_result": fake_mcp.probe(
                            str(server["command"]),
                            list(server.get("args", [])),
                            dict(server.get("env", {})),
                            call="prepare_mutator_chat",
                            call_arguments={
                                "launches": [
                                    {
                                        "opening": first_opening,
                                        "models": [
                                            {
                                                "model": PREPARE_MODELS[0],
                                                "count": 2,
                                            },
                                            {
                                                "model": PREPARE_MODELS[1],
                                                "count": 1,
                                            },
                                        ],
                                    },
                                    {
                                        "opening": (
                                            "Audit the first half independently and "
                                            "report only concrete risks."
                                        ),
                                        "models": [
                                            {
                                                "model": PREPARE_MODELS[2],
                                                "count": 1,
                                            },
                                            {"model": "mixed", "count": 1},
                                        ],
                                    },
                                ]
                            },
                            timeout_seconds=130,
                        )
                    }
                except Exception as error:  # noqa: BLE001 - fixture records the exact failure
                    document = {
                        "probe_error": f"{type(error).__name__}: {error}"
                    }
                fake_provider_timing.publish_whole(prepared_chat_outcome(),
                    json.dumps(document),
                    encoding="utf-8",
                )
            elif text.startswith("PrepareChat "):
                # Request a prepared chat via the typed MCP tool with the opening passed strictly as
                # a JSON string (never in a shell command); blocks until the test answers the
                # trusted card.
                try:
                    if fake_mcp is None or declared is None:
                        raise RuntimeError("the declared MCP server is unavailable")
                    (_, server), = declared.items()
                    document = {
                        "tool_result": fake_mcp.probe(
                            str(server["command"]),
                            list(server.get("args", [])),
                            dict(server.get("env", {})),
                            call="prepare_mutator_chat",
                            call_arguments={
                                "opening": text[len("PrepareChat ") :],
                                "model": PREPARE_MODELS[0],
                            },
                            timeout_seconds=130,
                        )
                    }
                except Exception as error:  # noqa: BLE001 - fixture records the exact failure
                    document = {
                        "probe_error": f"{type(error).__name__}: {error}"
                    }
                fake_provider_timing.publish_whole(prepared_chat_outcome(),
                    json.dumps(document),
                    encoding="utf-8",
                )
            opening = re.fullmatch(r"OpenWorktree (\S+)( and commit)?", text)
            if opening is not None:
                # Open the chat's worktree on the real typed tool, then, when
                # asked, commit in it from inside this sandbox: the Git grants
                # a worktree opened after the sandbox started relies on.
                try:
                    if fake_mcp is None or declared is None:
                        raise RuntimeError("the declared MCP server is unavailable")
                    (_, server), = declared.items()
                    document = {
                        "tool_result": fake_mcp.probe(
                            str(server["command"]),
                            list(server.get("args", [])),
                            dict(server.get("env", {})),
                            call="open_worktree",
                            call_arguments={"repository": opening.group(1)},
                            timeout_seconds=130,
                        )
                    }
                    if opening.group(2):
                        worktree = Path(os.getcwd()) / opening.group(1)
                        fake_provider_timing.publish_whole(
                            worktree / "opened.txt", "written by the agent\n", encoding="utf-8"
                        )
                        # No limit of their own: the case judges the
                        # recorded commit, and its own operation bounds that.
                        committed = subprocess.run(
                            ["git", "-C", str(worktree), "add", "opened.txt"],
                            capture_output=True, text=True, check=False,
                        )
                        if committed.returncode == 0:
                            committed = subprocess.run(
                                ["git", "-C", str(worktree), "-c", "user.name=Agent",
                                 "-c", "user.email=agent@example.invalid",
                                 "commit", "-q", "-m", "Work in the opened worktree"],
                                capture_output=True, text=True, check=False,
                            )
                        document["commit"] = {
                            "returncode": committed.returncode,
                            "stderr": committed.stderr,
                        }
                except Exception as error:  # noqa: BLE001 - fixture records the exact failure
                    document = {"probe_error": f"{type(error).__name__}: {error}"}
                fake_provider_timing.publish_whole(opened_worktree_outcome(),
                    json.dumps(document),
                    encoding="utf-8",
                )
            make_check = re.fullmatch(r"MakeCheck(?: (\S+)(?: (.+))?)?", text)
            if make_check is not None:
                # Run a synchronous brokered request (`make check`, `make flake-gate`, or focused
                # command) within the turn, matching an agent shell.
                run_make_check(make_check.group(1) or "acceptance", make_check.group(2))
            workspace_make = re.fullmatch(r"WorkspaceMake (.+)", text)
            if workspace_make is not None:
                # Exercise the generated workspace Makefile inside the agent sandbox (testing broker
                # clients and mounts); intentionally un-timed since the test case bounds the wait.
                result = subprocess.run(
                    ["make", "--no-print-directory", *shlex.split(workspace_make.group(1))],
                    capture_output=True, text=True, check=False,
                )
                fake_provider_timing.publish_whole(
                    mutator_input_log().with_name("seeddesk-mutator-workspace-make"),
                    json.dumps({"status": result.returncode,
                                "output": result.stdout + result.stderr}), encoding="utf-8",
                )
            gate = re.fullmatch(r"StartGate (acceptance|flake_gate)( and park)?", text)
            if gate is not None:
                # Start a gate the way a backgrounded `make check` does, and
                # either end the turn with it running or park on it.
                start_gate_client(gate.group(1))
            focused = re.fullmatch(r"StartFocused (\S+)( and park(?: sandbox)?)?", text)
            if focused is not None:
                start_gate_client("focused_command", focused.group(1))
            emit(
                {
                    "id": request_id,
                    "result": {"turn": {"id": turn_id, "status": "inProgress", "items": []}},
                }
            )
            # An agent waits for other chats from inside a turn its provider
            # has accepted, naming them by their exact identities.
            landing = re.fullmatch(r"ParkUntilLanded((?: [0-9a-f]{32})+)", text)
            if landing is not None:
                park_until_landed(declared, landing.group(1).split())
            tool = re.fullmatch(r"CallTool ([a-z_]+) (\{.*\})", carried_fixture_input(text), re.DOTALL)
            if tool is not None:
                call_tool(declared, tool.group(1), json.loads(tool.group(2)))
            restart = re.search(r"^ParkUntilRestarted(?: ([0-9a-f]{40}))?$", text, re.MULTILINE)
            if restart is not None:
                park_until_restarted(declared, restart.group(1))
            park = re.search(r"^ParkGate( by attempt)?$", text, re.MULTILINE)
            if (gate is not None and gate.group(2)) or (focused is not None and focused.group(2)) \
                    or park is not None:
                park_running_gate(
                    declared, by_attempt=park is not None and park.group(1) is not None,
                    phase="preparing sandbox" if focused is not None
                    and focused.group(2) == " and park sandbox" else None,
                )
            if stream_control is not None:
                stream_control.hold("turn-accepted")
            if text in ("Question fixture", "Question cancel fixture", "Question stale fixture", "Question recovery fixture"):
                question_id = f"question-{turn_number}"
                emit({"method": "item/tool/requestUserInput", "id": question_id, "params": {
                    "threadId": thread_id, "turnId": turn_id, "itemId": f"ask-{turn_number}", "isBlocking": False, "autoResolutionMs": 1,
                    "questions": [{"id": "direction", "header": "Direction", "question": "Which direction should the panel move?", "isOther": True, "isSecret": False,
                                   "options": [{"label": "Left", "description": "Keep it beside the list"}, {"label": "Right", "description": "Put it beside the preview"}]}]}})
                emit({"method": "item/agentMessage/delta", "params": {"threadId": thread_id, "itemId": f"independent-{turn_number}", "delta": "Independent work continued while the question was open."}})
                if text == "Question stale fixture":
                    emit({"method": "serverRequest/resolved", "params": {"threadId": thread_id, "requestId": question_id}})
                else:
                    pending_question = (question_id, thread_id, turn_id)
                    continue
            elif text == "Async question fixture":
                emit({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {
                    "type": "agentMessage", "id": f"async-ask-{turn_number}", "delivery": "async", "text": "Which direction should the panel move?",
                    "questions": [{"title": "Which direction should the panel move?", "options": ["Left", "Right"]}]}}})
            elif re.fullmatch(r"Selection fixture (8 32|512 32|1 20000)", text):
                messages, lines = map(int, text.split()[2:])
                for message in range(messages):
                    source = selection_fixture_message(message, lines)
                    emit({"method": "item/completed", "params": {
                        "threadId": thread_id, "turnId": turn_id,
                        "item": {"type": "agentMessage", "id": f"{item_id}-{message}",
                                 "text": source},
                    }})
            elif text == PROVIDER_ACTIVITY_TRIGGER:
                # Deliberately one provider turn (not three exchanges): tool calls start after
                # assistant item 1 completes and assistant item 2 starts only after all calls
                # finish, giving Mutator an unambiguous chronological insertion point.
                emit(
                    {
                        "method": "item/completed",
                        "params": {
                            "threadId": thread_id,
                            "turnId": turn_id,
                            "item": {
                                "type": "agentMessage",
                                "id": f"{item_id}-before",
                                "text": PROVIDER_ACTIVITY_BEFORE,
                            },
                        },
                    }
                )
                for command_index in range(PROVIDER_ACTIVITY_CALLS):
                    command = (
                        provider_activity_command()
                        if command_index == 0
                        else provider_activity_extra_command(command_index)
                    )
                    command_item = f"command-{turn_number}-{command_index:03d}"
                    emit(
                        {
                            "method": "item/started",
                            "params": {
                                "threadId": thread_id,
                                "turnId": turn_id,
                                "item": {
                                    "type": "commandExecution",
                                    "id": command_item,
                                    "command": command,
                                    "status": "inProgress",
                                },
                            },
                        }
                    )
                    executed = subprocess.run(
                        command,
                        shell=True,
                        executable="/bin/sh",
                        check=False,
                        capture_output=True,
                        text=True,
                    )
                    emit(
                        {
                            "method": "item/completed",
                            "params": {
                                "threadId": thread_id,
                                "turnId": turn_id,
                                "item": {
                                    "type": "commandExecution",
                                    "id": command_item,
                                    "command": command,
                                    "status": (
                                        "completed"
                                        if executed.returncode == 0
                                        else "failed"
                                    ),
                                    "aggregatedOutput": executed.stdout + executed.stderr,
                                },
                            },
                        }
                    )
                emit(
                    {
                        "method": "item/completed",
                        "params": {
                            "threadId": thread_id,
                            "turnId": turn_id,
                            "item": {
                                "type": "agentMessage",
                                "id": f"{item_id}-after",
                                "text": PROVIDER_ACTIVITY_AFTER,
                            },
                        },
                    }
                )
            else:
                answer_text = carried_fixture_input(text) if tool is not None else text
                answer = f"Hello from Codex. You sent {answer_text}."
                if text == "WindowControlSession":
                    window_control_session(declared)
                    answer = "Window control session finished."
                for prefix, tool, record, finished in (
                    ("WindowControl ", "window_control", "seeddesk-fake-window-control.json",
                        "Window control probe finished."),
                    ("AppCall ", "app_call", "seeddesk-fake-app-call.json", "App call probe finished."),
                ):
                    if not text.startswith(prefix):
                        continue
                    arguments = json.loads(text.removeprefix(prefix))
                    if fake_mcp is None or declared is None:
                        raise RuntimeError("the declared MCP server is unavailable")
                    (_, server), = declared.items()
                    result = fake_mcp.probe(server["command"], list(server.get("args", [])),
                        dict(server.get("env", {})), call=tool, call_arguments=arguments)
                    fake_provider_timing.publish_whole((OBSERVATIONS or STATE) / record,
                        json.dumps({"request": arguments, "result": result}, sort_keys=True), encoding="utf-8")
                    answer = finished
                midpoint = max(1, len(answer) // 2)
                for chunk_index, chunk in enumerate(
                    (answer[:midpoint], answer[midpoint:])
                ):
                    emit(
                        {
                            "method": "item/agentMessage/delta",
                            "params": {
                                "threadId": thread_id,
                                "turnId": turn_id,
                                "itemId": item_id,
                                "delta": chunk,
                            },
                        }
                    )
                    if chunk_index == 0 and stream_control is not None:
                        stream_control.hold("first-chunk")
                    if (
                        chunk_index == 0
                        and turn_number == 1
                        and text in STREAM_FENCE_MESSAGES
                    ):
                        fake_provider_timing.TIMING.hold_until_released(
                            STREAM_FENCE_HELD,
                            STREAM_FENCE_RELEASE,
                        )
                    fake_provider_timing.pause(1.5)
                emit(
                    {
                        "method": "item/completed",
                        "params": {
                            "threadId": thread_id,
                            "turnId": turn_id,
                            "item": {
                                "type": "agentMessage",
                                "id": item_id,
                                "text": answer,
                            },
                        },
                    }
                )
            if stream_control is not None:
                stream_control.hold("completion-pending")
            # Report cumulative thread usage using the persisted `turn_number` rather than a
            # process-local count, matching how the real app server totals across resumes.
            emit(
                {
                    "method": "thread/tokenUsage/updated",
                    "params": {
                        "threadId": thread_id,
                        "turnId": turn_id,
                        "tokenUsage": {
                            "total": turn_token_usage(turn_number),
                            "last": turn_token_usage(1),
                            "modelContextWindow": 121600,
                        },
                    },
                }
            )
            emit(
                {
                    "method": "turn/completed",
                    "params": {
                        "threadId": thread_id,
                        "turn": {"id": turn_id, "status": "completed", "items": []},
                    },
                }
            )
    return 0


def configuration_overrides(arguments: list[str]) -> list[str]:
    """Extract `-c key=value` overrides in CLI order without merging `~/.codex/config.toml`,
    allowing SeedDesk's declared config to be compared across backends.
    """

    overrides = []
    index = 0
    while index < len(arguments):
        if arguments[index] == "-c" and index + 1 < len(arguments):
            overrides.append(arguments[index + 1])
            index += 2
            continue
        index += 1
    return overrides


def declared_mcp_servers(overrides: list[str]) -> dict | None:
    """
    Reassemble Codex's dotted `-c` keys into `{command, args, env}` matching Claude's JSON shape.
    Every other MCP server in overrides must be switched off to keep the account's own servers out
    of a chat.
    """

    server: dict[str, object] = {}
    for override in overrides:
        key, separator, value = override.partition("=")
        if not separator or not key.startswith("mcp_servers."):
            continue
        rest = key[len("mcp_servers.") :]
        name, _, field = rest.partition(".")
        if name != DECLARED_MCP_SERVER:
            if field != "enabled" or value.strip() != "false":
                return None
            continue
        if field in {"command", "args", "env"}:
            # Match Codex's TOML decoding, including embedded JSON model
            # lists and quoted strings inside the environment table.
            server[field] = tomllib.loads(f"value = {value}")["value"]
    if "command" not in server:
        return None
    return {DECLARED_MCP_SERVER: server}



def record_declared_mcp(servers: dict) -> None:

    if fake_mcp is None:
        return
    try:
        fake_mcp.record(STATE, {"backend": "codex", "servers": servers})
    except OSError:
        pass


def main() -> int:
    if sys.argv[1:] == ["--version"]:
        print("codex-cli 0.153.0")
        return 0
    if sys.argv[1:] == ["login", "status"]:
        print("Logged in using ChatGPT")
        return 0
    arguments = sys.argv[1:]
    if arguments and arguments[-1] == "app-server":
        overrides = configuration_overrides(arguments[:-1])
        if len(overrides) * 2 != len(arguments) - 1:
            print(
                "the Mutator passed something other than -c overrides before app-server",
                file=sys.stderr,
            )
            return 2
        # Allow zero overrides here because account usage queries use this protocol without starting
        # a thread; missing MCP declarations are enforced at `thread/start`.
        declared = declared_mcp_servers(overrides) if overrides else None
        if overrides and declared is None:
            print(
                "the Mutator did not declare exactly one MCP server named "
                f"{DECLARED_MCP_SERVER}",
                file=sys.stderr,
            )
            return 2
        if declared is not None:
            record_declared_mcp(declared)
        return app_server(declared)
    print("unsupported fake Codex invocation", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
