#!/usr/bin/python3

from __future__ import annotations

import json
import os
from pathlib import Path
import queue
import re
import sys
import threading
import uuid

sys.path.insert(0, "/usr/share/seeddesk-vm-doubles")
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
try:
    import fake_mcp
except ImportError:  # pragma: no cover - only a hand-run double reaches this
    fake_mcp = None
import fake_provider_timing


GEMINI_STATE = Path(
    os.environ.get("ANTIGRAVITY_GEMINI_DIR", str(Path.home() / ".gemini"))
)
APP_DATA = Path(
    os.environ.get(
        "ANTIGRAVITY_APP_DATA_DIR", str(GEMINI_STATE / "antigravity-cli")
    )
)
SESSIONS = APP_DATA / "acp-sessions"
CONVERSATIONS = APP_DATA / "conversations"
OBSERVATIONS = Path(
    os.environ.get("SEEDDESK_FAKE_OBSERVATIONS", str(GEMINI_STATE))
)
INVOCATIONS = OBSERVATIONS / "seeddesk-fake-agy-invocations"
SEND_TIME = re.compile(
    r"\[Sent \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [+-]\d{2}:\d{2}\]\n\n"
)
PREAMBLE_MARKER = "SeedDesk Mutator acceptance contract v1"
DECLARED_MCP_SERVER = "seeddesk_vm"
SUPPORTED_MODELS = {"gemini-4-neon-xhigh"}


def emit(message: dict[str, object]) -> None:
    print(json.dumps(message, separators=(",", ":")), flush=True)


def record_invocation(arguments: list[str]) -> None:
    fake_provider_timing.private_directory(OBSERVATIONS, exist_ok=True)
    with INVOCATIONS.open("a", encoding="utf-8") as log:
        log.write(
            json.dumps(
                {
                    "pid": os.getpid(),
                    "cwd": os.getcwd(),
                    "arguments": arguments,
                },
                separators=(",", ":"),
            )
            + "\n"
        )


def input_log() -> Path:
    return Path(
        os.environ.get("SEEDDESK_FAKE_INPUT_LOG", "/tmp/seeddesk-mutator-inputs")
    )


def send_time_log() -> Path:
    messages = input_log()
    return messages.with_name(messages.name + "-send-times")


def split_send_time(text: str) -> tuple[str, str]:
    stamp = SEND_TIME.match(text)
    if stamp is None:
        return "unstamped", text
    return stamp.group().strip(), text[stamp.end() :]


def session_path(session_id: str) -> Path:
    return SESSIONS / f"{session_id}.json"


def read_session(session_id: str) -> dict[str, object] | None:
    path = session_path(session_id)
    if path.is_file():
        return json.loads(path.read_text(encoding="utf-8"))
    if (CONVERSATIONS / f"{session_id}.db").is_file():
        return {"model": "gemini-4-neon-xhigh", "turns": 1, "forked": True}
    return None


def write_session(session_id: str, model: str, turns: int) -> None:
    fake_provider_timing.private_directory(SESSIONS, exist_ok=True)
    document = (
        json.dumps({"model": model, "turns": turns}, separators=(",", ":"))
        + "\n"
    )
    fake_provider_timing.publish_whole(
        session_path(session_id), document, encoding="utf-8"
    )
    if OBSERVATIONS != GEMINI_STATE:
        sessions = OBSERVATIONS / "sessions"
        fake_provider_timing.private_directory(sessions, exist_ok=True)
        fake_provider_timing.publish_whole(
            sessions / f"{session_id}.json", document, encoding="utf-8"
        )


def response(identifier: object, result: object) -> None:
    emit({"jsonrpc": "2.0", "id": identifier, "result": result})


def error(identifier: object, message: str) -> None:
    emit(
        {
            "jsonrpc": "2.0",
            "id": identifier,
            "error": {"code": -32602, "message": message},
        }
    )


def declared_mcp_servers(params: dict[str, object]) -> dict[str, object] | None:
    servers = params.get("mcpServers")
    if not isinstance(servers, list) or len(servers) != 1:
        return None
    server = servers[0]
    if not isinstance(server, dict) or server.get("name") != DECLARED_MCP_SERVER:
        return None
    command = server.get("command")
    arguments = server.get("args", [])
    environment = server.get("env", [])
    if (
        not isinstance(command, str)
        or not isinstance(arguments, list)
        or not all(isinstance(argument, str) for argument in arguments)
        or not isinstance(environment, list)
    ):
        return None
    normalized_environment: dict[str, str] = {}
    for entry in environment:
        if (
            not isinstance(entry, dict)
            or not isinstance(entry.get("name"), str)
            or not isinstance(entry.get("value"), str)
        ):
            return None
        normalized_environment[str(entry["name"])] = str(entry["value"])
    return {
        DECLARED_MCP_SERVER: {
            "command": command,
            "args": arguments,
            "env": normalized_environment,
        }
    }


def record_declared_mcp(servers: dict[str, object]) -> None:
    if fake_mcp is None:
        return
    try:
        fake_mcp.record(
            GEMINI_STATE,
            {"backend": "gemini", "servers": servers},
        )
    except OSError:
        pass


def check_system_prompt(params: dict[str, object]) -> str | None:
    meta = params.get("_meta")
    if not isinstance(meta, dict):
        return "Mutator omitted _meta.antigravity.systemPrompt.append"
    antigravity = meta.get("antigravity")
    if not isinstance(antigravity, dict):
        return "Mutator omitted _meta.antigravity"
    prompt = antigravity.get("systemPrompt")
    if not isinstance(prompt, dict) or not isinstance(prompt.get("append"), str):
        return "Mutator omitted _meta.antigravity.systemPrompt.append"
    if PREAMBLE_MARKER not in prompt["append"]:
        return "Mutator omitted its mandatory validation preamble"
    return None


def record_prompt_input(params: dict[str, object]) -> str:
    blocks = params.get("prompt", [])
    text = blocks[0].get("text", "") if blocks else ""
    sent_at, text = split_send_time(text)
    with input_log().open("a", encoding="utf-8") as log:
        log.write(text + "\n")
    with send_time_log().open("a", encoding="utf-8") as log:
        log.write(sent_at + "\n")
    return text


def acp(arguments: list[str]) -> int:
    record_invocation(arguments)
    violation = None
    for required in ("--stdio", "--dangerously-skip-permissions", "--disable-telemetry"):
        if required not in arguments:
            violation = f"the Mutator omitted mandatory {required}"

    incoming: queue.Queue[dict[str, object] | None] = queue.Queue()

    def read_stdin() -> None:
        for raw in sys.stdin:
            raw = raw.strip()
            if not raw:
                continue
            incoming.put(json.loads(raw))
        incoming.put(None)

    threading.Thread(target=read_stdin, daemon=True).start()

    active_session: str | None = None
    model = "gemini-4-neon-xhigh"
    turns = 0
    mcp_recorded = False
    while True:
        message = incoming.get()
        if message is None:
            break
        method = message.get("method")
        identifier = message.get("id")
        params = message.get("params", {})
        if method == "initialize":
            if violation is not None:
                error(identifier, violation)
                continue
            response(
                identifier,
                {
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": True,
                        "sessionCapabilities": {"resume": {}},
                        "promptCapabilities": {"image": True},
                    },
                    "authMethods": [
                        {"id": "google_oauth", "name": "Google OAuth"}
                    ],
                },
            )
        elif method == "session/new":
            declared = declared_mcp_servers(params)
            if declared is None:
                error(
                    identifier,
                    "Mutator did not declare exactly one MCP server named seeddesk_vm",
                )
                continue
            prompt_error = check_system_prompt(params)
            if prompt_error is not None:
                error(identifier, prompt_error)
                continue
            if not mcp_recorded:
                record_declared_mcp(declared)
                mcp_recorded = True
            active_session = str(uuid.uuid4())
            turns = 0
            write_session(active_session, model, turns)
            response(identifier, {"sessionId": active_session})
        elif method in ("session/resume", "session/load"):
            declared = declared_mcp_servers(params)
            if declared is None:
                error(
                    identifier,
                    "Mutator did not declare exactly one MCP server named seeddesk_vm",
                )
                continue
            prompt_error = check_system_prompt(params)
            if prompt_error is not None:
                error(identifier, prompt_error)
                continue
            if not mcp_recorded:
                record_declared_mcp(declared)
                mcp_recorded = True
            requested = params.get("sessionId")
            stored = (
                read_session(requested) if isinstance(requested, str) else None
            )
            if stored is None:
                error(identifier, f'Session "{requested}" not found')
                continue
            active_session = str(requested)
            turns = int(stored.get("turns", 0))
            model = str(stored.get("model", model))
            if method == "session/load":
                emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": active_session,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {
                                    "type": "text",
                                    "text": "REPLAY MUST NOT APPEAR",
                                },
                            },
                        },
                    }
                )
            response(identifier, {"sessionId": active_session})
        elif method == "session/set_model":
            requested_model = params.get("modelId")
            if (
                active_session is None
                or params.get("sessionId") != active_session
                or requested_model not in SUPPORTED_MODELS
            ):
                error(identifier, f"unsupported model {requested_model!r}")
                continue
            model = str(requested_model)
            write_session(active_session, model, turns)
            response(identifier, {})
        elif method == "session/prompt":
            if active_session is None or params.get("sessionId") != active_session:
                error(identifier, "no active session")
                continue
            text = record_prompt_input(params)
            turns += 1
            write_session(active_session, model, turns)
            if "HOLD_FOR_STEER" in text:
                emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": active_session,
                            "update": {
                                "sessionUpdate": "tool_call",
                                "toolCallId": f"call-{turns}",
                                "title": "waiting for steer",
                                "status": "in_progress",
                                "kind": "execute",
                            },
                        },
                    }
                )
                cancelled = False
                steered_text = text
                while True:
                    followup = incoming.get()
                    if followup is None:
                        return 0
                    follow_method = followup.get("method")
                    follow_id = followup.get("id")
                    follow_params = followup.get("params", {})
                    if follow_method == "session/cancel":
                        cancelled = True
                        break
                    if follow_method == "session/prompt":
                        if follow_params.get("sessionId") != active_session:
                            error(follow_id, "no active session")
                            continue
                        # Mirror real `agy acp`: yielding the superseded prompt
                        # returns `end_turn` immediately without a `usage` object
                        # while transferring the running turn lease to `follow_id`.
                        response(identifier, {"stopReason": "end_turn"})
                        identifier = follow_id
                        steered_text = record_prompt_input(follow_params)
                        turns += 1
                        write_session(active_session, model, turns)
                        if "HOLD_FOR_STEER" not in steered_text:
                            break
                    elif follow_id is not None and follow_method is not None:
                        error(
                            follow_id,
                            f"unsupported fake Gemini ACP method {follow_method}",
                        )
                if cancelled:
                    response(identifier, {"stopReason": "cancelled"})
                    continue
                emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": active_session,
                            "update": {
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": f"call-{turns - 1}",
                                "title": "waiting for steer",
                                "status": "completed",
                                "kind": "execute",
                            },
                        },
                    }
                )
                answer = f"Steered Gemini. You sent {steered_text}."
                emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": active_session,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": answer},
                            },
                        },
                    }
                )
                response(
                    identifier,
                    {
                        "stopReason": "end_turn",
                        "usage": {
                            "inputTokens": 100,
                            "outputTokens": 20,
                            "totalTokens": 120,
                        },
                    },
                )
                continue
            answer = f"Hello from Gemini. You sent {text}."
            midpoint = max(1, len(answer) // 2)
            for chunk in (answer[:midpoint], answer[midpoint:]):
                emit(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": active_session,
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": chunk},
                            },
                        },
                    }
                )
                fake_provider_timing.pause(1.0)
            response(
                identifier,
                {
                    "stopReason": "end_turn",
                    "usage": {
                        "inputTokens": 100,
                        "outputTokens": 20,
                        "totalTokens": 120,
                    },
                },
            )
        elif method == "session/cancel":
            continue
        elif identifier is not None and method is None:
            continue
        elif identifier is not None:
            error(identifier, f"unsupported fake Gemini ACP method {method}")
    return 0


def acp_login() -> int:
    print(
        "Open this URL in your browser to sign in:\n"
        "https://accounts.google.com/o/oauth2/auth?client_id=seeddesk-fake&response_type=code\n"
        "Enter the authorization code:",
        flush=True,
    )
    code = sys.stdin.readline().strip()
    if not code:
        print("missing authorization code", file=sys.stderr)
        return 1
    fake_provider_timing.private_directory(APP_DATA, exist_ok=True)
    email = os.environ.get("SEEDDESK_FAKE_GEMINI_EMAIL", f"{code}@example.invalid")
    token_path = APP_DATA / "antigravity-oauth-token"
    token_doc = json.dumps(
        {
            "auth_method": "consumer",
            "id_token_email": email,
            "token": {
                "access_token": f"fake-access-{code}",
                "refresh_token": f"fake-refresh-{code}",
                "token_type": "Bearer",
                "expires_in": 3600,
            },
        },
        separators=(",", ":"),
    )
    fake_provider_timing.publish_whole(token_path, token_doc, encoding="utf-8")
    os.chmod(token_path, 0o600)
    print(f"Signed in as {email}", flush=True)
    return 0


def print_usage() -> int:
    token_path = APP_DATA / "antigravity-oauth-token"
    if not token_path.is_file() and os.environ.get("SEEDDESK_FAKE_AGY_REQUIRE_TOKEN") == "1":
        print(json.dumps({"error": "not signed in"}))
        return 1
    payload = {
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Gemini Models",
                        "buckets": [
                            {
                                "window": "5h",
                                "remaining_fraction": 0.92,
                                "reset_time": "2099-01-01T05:00:00Z",
                            },
                            {
                                "window": "weekly",
                                "remaining_fraction": 0.85,
                                "reset_time": "2099-01-08T00:00:00Z",
                            },
                        ],
                    }
                ]
            },
        }
    }
    print(json.dumps(payload, separators=(",", ":")))
    return 0


def main() -> int:
    arguments = sys.argv[1:]
    if arguments == ["--version"]:
        print("1.5.17")
        return 0
    if arguments == ["acp", "--login"]:
        return acp_login()
    if "--print" in arguments and "/usage" in arguments:
        return print_usage()
    if arguments and arguments[0] == "acp":
        return acp(arguments)
    print(f"unsupported fake agy invocation: {arguments!r}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
