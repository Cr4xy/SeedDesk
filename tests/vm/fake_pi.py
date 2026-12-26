#!/usr/bin/python3
"""A deterministic Pi RPC double for the Mutator's hosted frontend tests.

It speaks the small JSONL dialect SeedDesk's Pi client uses: `get_state`,
`prompt` (including steering), `abort`, and `get_available_models`, plus the
`--version` and `--list-models` probes used by provider setup. Every command
is appended to `SEEDDESK_FAKE_INPUT_LOG` when that variable is set, so tests
can inspect what the Mutator dispatched.
"""

from __future__ import annotations

import json
import os
import sys


def emit(message: dict[str, object]) -> None:
    print(json.dumps(message, separators=(",", ":")), flush=True)


def respond(command: str, request_id: str, data: dict[str, object]) -> None:
    emit(
        {
            "id": request_id,
            "type": "response",
            "command": command,
            "success": True,
            "data": data,
        }
    )


def record(command: dict[str, object]) -> None:
    path = os.environ.get("SEEDDESK_FAKE_INPUT_LOG")
    if path:
        with open(path, "a", encoding="utf-8") as log:
            log.write(json.dumps(command, separators=(",", ":")) + "\n")


def rpc() -> None:
    active = False
    for line in sys.stdin:
        try:
            command = json.loads(line)
        except json.JSONDecodeError:
            continue
        record(command)
        kind = command.get("type")
        request_id = str(command.get("id", ""))
        if kind == "get_state":
            respond(
                "get_state",
                request_id,
                {
                    "sessionId": "00000000-0000-0000-0000-000000000001",
                    "isStreaming": active,
                },
            )
        elif kind == "get_available_models":
            respond(
                "get_available_models",
                request_id,
                {"models": [{"id": "seeddesk-local-model", "provider": "seeddesk-local"}]},
            )
        elif kind == "prompt":
            respond("prompt", request_id, {"disposition": "started"})
            if command.get("streamingBehavior") == "steer":
                continue
            active = True
            emit({"type": "agent_start"})
            emit({"type": "turn_start"})
            emit({"type": "message_start", "message": {"role": "user", "content": command.get("message", "")}})
            emit({"type": "message_end", "message": {"role": "user", "content": command.get("message", "")}})
            emit({"type": "message_start", "message": {"role": "assistant", "content": []}})
            emit(
                {
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "contentIndex": 0,
                        "delta": "Hello from fake Pi",
                    },
                }
            )
            emit({"type": "message_end", "message": {"role": "assistant", "content": []}})
            emit({"type": "turn_end", "toolResults": []})
            emit({"type": "agent_end", "messages": [], "willRetry": False})
            emit({"type": "agent_settled", "aborted": False})
            active = False
        elif kind == "abort":
            respond("abort", request_id, {})
            if active:
                emit({"type": "agent_settled", "aborted": True})
                active = False


def main() -> None:
    arguments = sys.argv[1:]
    if "--version" in arguments:
        print("pi 1.0.0")
        return
    if "--list-models" in arguments:
        print("provider  model")
        print("seeddesk-local  seeddesk-local-model")
        return
    if "--mode" in arguments and "rpc" in arguments:
        rpc()


if __name__ == "__main__":
    main()
