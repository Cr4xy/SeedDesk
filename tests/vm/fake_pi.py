#!/usr/bin/python3
"""A deterministic Pi RPC double for the Mutator's hosted frontend tests.

It speaks the small JSONL dialect SeedDesk's Pi client uses: `get_state`,
`prompt` (including steering), `abort`, `get_available_models` and
`set_model`, plus the `--version` and `--list-models` probes used by provider
setup. Every command is appended to `SEEDDESK_FAKE_INPUT_LOG` when that
variable is set, so tests can inspect what the Mutator dispatched.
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


def refuse(command: str, request_id: str, message: str) -> None:
    emit(
        {
            "id": request_id,
            "type": "response",
            "command": command,
            "success": False,
            "error": message,
        }
    )


def record(command: dict[str, object]) -> None:
    path = os.environ.get("SEEDDESK_FAKE_INPUT_LOG")
    if path:
        with open(path, "a", encoding="utf-8") as log:
            log.write(json.dumps(command, separators=(",", ":")) + "\n")


def rpc(session_id: str, arguments: list[str]) -> None:
    models = [
        {
            "id": "seeddesk-local-model",
            "provider": "seeddesk-local",
            "name": "SeedDesk Local Model",
        },
        {
            "id": "seeddesk-local-model-two",
            "provider": "seeddesk-local",
            "name": "SeedDesk Local Model Two",
        },
    ]
    current = models[0]
    record({"type": "startup", "arguments": arguments})
    provider = None
    requested = None
    if "--provider" in arguments:
        index = arguments.index("--provider")
        if index + 1 < len(arguments):
            provider = arguments[index + 1]
    if "--model" in arguments:
        index = arguments.index("--model")
        if index + 1 < len(arguments):
            requested = arguments[index + 1]
    if requested is not None:
        chosen = next(
            (
                model
                for model in models
                if (provider is None or model["provider"] == provider)
                and model["id"] == requested
            ),
            None,
        )
        if chosen is None:
            sys.stderr.write(f"fake_pi: unknown model {provider}/{requested}\n")
            sys.exit(2)
        current = chosen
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
                    "sessionId": session_id,
                    "model": current,
                    "isStreaming": active,
                },
            )
        elif kind == "get_available_models":
            respond("get_available_models", request_id, {"models": models})
        elif kind == "set_model":
            wanted = models
            chosen = next(
                (
                    model
                    for model in wanted
                    if model["provider"] == command.get("provider")
                    and model["id"] == command.get("modelId")
                ),
                None,
            )
            if chosen is None:
                refuse(
                    "set_model",
                    request_id,
                    f"Model not found: {command.get('provider')}/{command.get('modelId')}",
                )
            else:
                current = chosen
                respond("set_model", request_id, chosen)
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
        print("seeddesk-local  seeddesk-local-model-two")
        return
    if "--mode" in arguments and "rpc" in arguments:
        session_id = "00000000-0000-0000-0000-000000000001"
        if "--session-id" in arguments:
            index = arguments.index("--session-id")
            if index + 1 < len(arguments):
                session_id = arguments[index + 1]
        rpc(session_id, arguments)


if __name__ == "__main__":
    main()
