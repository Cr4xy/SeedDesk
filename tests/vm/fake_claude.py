#!/usr/bin/python3

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import re
import sys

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

REQUIRED_FLAGS = (
    "--print",
    "--include-partial-messages",
    "--verbose",
    # A chat reaches only the MCP servers SeedDesk declares, never the ones the
    # signed-in account happens to carry.
    "--strict-mcp-config",
)
DECLARED_MCP_SERVER = "seeddesk_vm"
REQUIRED_OPTIONS = (
    ("--input-format", "stream-json"),
    ("--output-format", "stream-json"),
    ("--permission-mode", "bypassPermissions"),
)
REQUIRED_PREAMBLE = (
    # Rust unit tests prove the contract's detailed semantics. The VM double
    # only needs a stable cross-process version marker.
    "SeedDesk Mutator acceptance contract v1",
)
# The real CLI stores conversations in the selected native profile, which
# outlives a provider process. The double respects the same profile override.
STATE = Path(os.environ.get("CLAUDE_CONFIG_DIR", str(Path.home() / ".claude")))
CONVERSATIONS = STATE / "seeddesk-fake-conversations"
OBSERVATIONS = Path(os.environ.get("SEEDDESK_FAKE_OBSERVATIONS", str(STATE)))
INVOCATIONS = OBSERVATIONS / "seeddesk-fake-claude-invocations"
# Mutator prepends `[Sent <local time>]` to every message; Rust unit tests verify its formatting,
# while the double strips it so logged and echoed text matches the user's raw message.
SEND_TIME = re.compile(r"\[Sent \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [+-]\d{2}:\d{2}\]\n\n")
# How the Mutator starts the CLI to read an account's usage: a control session
# that is sent `initialize` and `get_usage` and never a turn. Such a process is
# no chat, so the double answers it on its own and records nothing a chat would.
USAGE_READING = [
    "--print",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--strict-mcp-config",
    "--setting-sources",
    "",
    "--tools",
    "",
    "--no-session-persistence",
]
# What one turn of this double costs. The real CLI prices its own turns and
# reports the money; the double reports a fixed price so what a chat shows is
# a stable function of how many turns it has answered.
TURN_COST_USD = 0.01


def emit(message: dict[str, object]) -> None:
    print(json.dumps(message, separators=(",", ":")), flush=True)


def mutator_input_log() -> Path:
    """Path for logging Mutator inputs: in-sandbox `/tmp` is a private tmpfs read by the VM layer
    via `/proc/<pid>/root`, whereas non-sandboxed harness tests set `SEEDDESK_FAKE_INPUT_LOG` to
    avoid writing to shared `/tmp`.
    """
    return Path(os.environ.get("SEEDDESK_FAKE_INPUT_LOG", "/tmp/seeddesk-mutator-inputs"))


def mutator_send_time_log() -> Path:
    """Parallel line-aligned log beside `mutator_input_log()` recording each message's Mutator send
    timestamp for the VM layer to correlate with the raw input.
    """
    messages = mutator_input_log()
    return messages.with_name(messages.name + "-send-times")


def split_send_time(text: str) -> tuple[str, str]:
    """Split a message into `(send_time, body)`, returning `'unstamped'` when missing so an absent
    conversation-clock header stays visible instead of being silently logged.
    """
    stamp = SEND_TIME.match(text)
    if stamp is None:
        return "unstamped", text
    return stamp.group().strip(), text[stamp.end() :]


def option_value(arguments: list[str], name: str) -> str | None:
    if name not in arguments:
        return None
    index = arguments.index(name)
    return arguments[index + 1] if index + 1 < len(arguments) else None


def appended_instructions(arguments: list[str]) -> str:
    """Read instructions appended via `--append-system-prompt-file`, delivered as a sandbox-visible
    file path as the real CLI expects.
    """

    path = option_value(arguments, "--append-system-prompt-file")
    if path is None:
        return ""
    try:
        return Path(path).read_text(encoding="utf-8")
    except OSError:
        return ""


def contract_violation(arguments: list[str]) -> str | None:
    for flag in REQUIRED_FLAGS:
        if flag not in arguments:
            return f"the Mutator omitted the mandatory {flag} invocation"
    for name, expected in REQUIRED_OPTIONS:
        if option_value(arguments, name) != expected:
            return f"the Mutator did not declare {name} {expected}"
    preamble = appended_instructions(arguments)
    if not all(required in preamble for required in REQUIRED_PREAMBLE):
        return "the Mutator omitted its mandatory validation preamble"
    if declared_mcp_servers(arguments) is None:
        return (
            "the Mutator did not declare exactly one --mcp-config MCP server, "
            f"named {DECLARED_MCP_SERVER}"
        )
    started = option_value(arguments, "--session-id")
    resumed = option_value(arguments, "--resume")
    if (started is None) == (resumed is None):
        return (
            "a chat process either declares the conversation it records or "
            "names exactly the one it takes up again"
        )
    if not (started or resumed or "").strip():
        return "the Mutator named an empty conversation"
    return None


def declared_mcp_servers(arguments: list[str]) -> dict | None:
    """Parse `--mcp-config`, returning `None` unless valid and singular: unlike the real CLI (which
    merges repeated flags), the double rejects multiple declarations so a second cannot shadow the
    closed `--strict-mcp-config` server list.
    """

    declarations = [
        arguments[index + 1]
        for index, argument in enumerate(arguments)
        if argument == "--mcp-config" and index + 1 < len(arguments)
    ]
    if len(declarations) != 1:
        return None
    try:
        document = json.loads(declarations[0])
    except json.JSONDecodeError:
        return None
    servers = document.get("mcpServers")
    if not isinstance(servers, dict) or list(servers) != [DECLARED_MCP_SERVER]:
        return None
    return servers


def record_declared_mcp(arguments: list[str]) -> None:
    """Start the declared MCP server and record its offered tools so the VM layer can compare
    doubles by observed tools rather than provider-specific config syntax.
    """

    if fake_mcp is None:
        return
    servers = declared_mcp_servers(arguments) or {}
    try:
        fake_mcp.record(STATE, {"backend": "claude", "servers": servers})
    except OSError:
        pass


def record_invocation(arguments: list[str]) -> None:
    fake_provider_timing.private_directory(STATE, exist_ok=True)
    with INVOCATIONS.open("a", encoding="utf-8") as log:
        log.write(
            json.dumps(
                {"pid": os.getpid(), "cwd": os.getcwd(), "arguments": arguments},
                separators=(",", ":"),
            )
            + "\n"
        )


def session(arguments: list[str]) -> int:
    record_invocation(arguments)
    violation = contract_violation(arguments)
    started = option_value(arguments, "--session-id")
    session_id = started or option_value(arguments, "--resume") or "unnamed"
    transcript = CONVERSATIONS / session_id
    turn_number = 0
    if violation is None and started is None:
        # Taking a conversation up again continues it, message identities
        # included: a resumed process that restarted them would overwrite the
        # transcript the earlier process recorded.
        if not transcript.is_file():
            print(
                f"No conversation found with session ID: {session_id}",
                file=sys.stderr,
                flush=True,
            )
            emit(
                {
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": True,
                    "num_turns": 0,
                    "session_id": session_id,
                    "result": f"No conversation found with session ID: {session_id}",
                }
            )
            return 1
        turn_number = int(transcript.read_text(encoding="utf-8").strip() or 0)
    input_log = mutator_input_log()
    send_time_log = mutator_send_time_log()
    # What this process has spent so far. A resumed conversation starts its
    # process total at zero exactly as the real CLI does.
    process_cost_usd = 0.0
    for line in sys.stdin:
        message = json.loads(line)
        kind = message.get("type")
        if kind == "control_request":
            request_id = message.get("request_id")
            if violation is not None:
                emit(
                    {
                        "type": "control_response",
                        "response": {
                            "subtype": "error",
                            "request_id": request_id,
                            "error": violation,
                        },
                    }
                )
                continue
            emit(
                {
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": request_id,
                        "response": {"commands": [], "output_style": "default"},
                    },
                }
            )
        elif kind == "user":
            turn_number += 1
            sent_at, text = split_send_time(message["message"]["content"][0]["text"])
            with input_log.open("a", encoding="utf-8") as log:
                log.write(text + "\n")
            with send_time_log.open("a", encoding="utf-8") as log:
                log.write(sent_at + "\n")
            # A conversation exists from its first turn on, exactly as the real
            # CLI's stored one does, and carries how far it has come.
            fake_provider_timing.private_directory(CONVERSATIONS, exist_ok=True)
            fake_provider_timing.publish_whole(transcript, f"{turn_number}\n", encoding="utf-8")
            message_id = f"msg-{turn_number}"
            answer = f"Hello from Claude. You sent {text}."
            emit(
                {
                    "type": "system",
                    "subtype": "init",
                    "session_id": session_id,
                    "model": "fake",
                    "permissionMode": "bypassPermissions",
                }
            )
            emit(
                {
                    "type": "stream_event",
                    "session_id": session_id,
                    "event": {
                        "type": "message_start",
                        "message": {"id": message_id, "role": "assistant", "content": []},
                    },
                }
            )
            # A real turn opens a reasoning block first. The Mutator must stream
            # only the assistant text that follows it.
            for event in (
                {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {"type": "thinking", "thinking": ""},
                },
                {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": "deliberating"},
                },
                {"type": "content_block_stop", "index": 0},
            ):
                emit({"type": "stream_event", "session_id": session_id, "event": event})
            emit(
                {
                    "type": "assistant",
                    "session_id": session_id,
                    "message": {
                        "id": message_id,
                        "role": "assistant",
                        "content": [{"type": "thinking", "thinking": "deliberating"}],
                    },
                }
            )
            emit(
                {
                    "type": "stream_event",
                    "session_id": session_id,
                    "event": {
                        "type": "content_block_start",
                        "index": 1,
                        "content_block": {"type": "text", "text": ""},
                    },
                }
            )
            midpoint = max(1, len(answer) // 2)
            for chunk in (answer[:midpoint], answer[midpoint:]):
                emit(
                    {
                        "type": "stream_event",
                        "session_id": session_id,
                        "event": {
                            "type": "content_block_delta",
                            "index": 1,
                            "delta": {"type": "text_delta", "text": chunk},
                        },
                    }
                )
                fake_provider_timing.pause(1.5)
            emit(
                {
                    "type": "assistant",
                    "session_id": session_id,
                    "message": {
                        "id": message_id,
                        "role": "assistant",
                        "content": [{"type": "text", "text": answer}],
                    },
                }
            )
            emit(
                {
                    "type": "stream_event",
                    "session_id": session_id,
                    "event": {"type": "content_block_stop", "index": 1},
                }
            )
            process_cost_usd += TURN_COST_USD
            emit(
                {
                    "type": "result",
                    "subtype": "success",
                    "is_error": False,
                    "num_turns": turn_number,
                    "session_id": session_id,
                    "result": answer,
                    "total_cost_usd": round(process_cost_usd, 6),
                }
            )
    return 0


def usage_reading() -> int:

    now = datetime.now(timezone.utc)

    def limit(kind: str, group: str, percent: int, resets_in: timedelta) -> dict[str, object]:
        return {
            "kind": kind,
            "group": group,
            "percent": percent,
            "severity": "normal",
            "resets_at": (now + resets_in).isoformat(),
            "scope": None,
            "is_active": False,
        }

    for line in sys.stdin:
        message = json.loads(line)
        if message.get("type") != "control_request":
            continue
        request_id = message.get("request_id")
        subtype = message.get("request", {}).get("subtype")
        if subtype == "initialize":
            response: dict[str, object] = {
                "commands": [],
                "account": {
                    "email": "seedtest@example.invalid",
                    "subscriptionType": "Claude Max",
                    "apiProvider": "firstParty",
                },
            }
        elif subtype == "get_usage":
            response = {
                "session": {"total_cost_usd": 0, "total_api_duration_ms": 0, "model_usage": {}},
                "subscription_type": "max",
                "rate_limits_available": True,
                "rate_limits": {
                    "limits": [
                        limit("session", "session", 10, timedelta(hours=4)),
                        limit("weekly_all", "weekly", 20, timedelta(days=6)),
                    ]
                },
                "behaviors": None,
            }
        else:
            emit(
                {
                    "type": "control_response",
                    "response": {
                        "subtype": "error",
                        "request_id": request_id,
                        "error": f"Unsupported control request subtype: {subtype}",
                    },
                }
            )
            continue
        emit(
            {
                "type": "control_response",
                "response": {"subtype": "success", "request_id": request_id, "response": response},
            }
        )
    return 0


def main() -> int:
    arguments = sys.argv[1:]
    if arguments == ["--version"]:
        print("2.1.294 (Claude Code)")
        return 0
    if arguments == USAGE_READING:
        return usage_reading()
    if arguments == ["auth", "status"]:
        print(
            json.dumps(
                {
                    "loggedIn": True,
                    "authMethod": "claude.ai",
                    "apiProvider": "firstParty",
                    "email": "seedtest@example.invalid",
                }
            )
        )
        return 0
    if "--print" in arguments:
        record_declared_mcp(arguments)
        return session(arguments)
    print("unsupported fake Claude invocation", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
