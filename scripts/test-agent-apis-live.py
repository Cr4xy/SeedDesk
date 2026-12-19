#!/usr/bin/python3
"""Opt-in live Codex and Claude connectivity probes for Mutator."""

from __future__ import annotations

import seeddesk_locations as locations

import argparse
from collections import deque
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import queue
import stat
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any, TextIO


ROOT = Path(__file__).resolve().parent.parent
BWRAP = Path("/usr/bin/bwrap")
RESOLV_CONF = Path("/etc/resolv.conf")
PRIVATE_RUNTIME = Path(locations.resolve("RUNTIME_DIRECTORY"))
DEFAULT_TIMEOUT_SECONDS = 120.0
MAX_DIAGNOSTIC_LINES = 12
MAX_DIAGNOSTIC_CHARACTERS = 2_000

# Where the probe's sandbox shows Claude its instructions, as a chat's does.
CLAUDE_INSTRUCTIONS = Path("/run/seeddesk-mutator-instructions")

CODEX_INITIALIZE_ID = 1
CODEX_THREAD_START_ID = 2
CODEX_TURN_START_ID = 3
CLAUDE_INITIALIZE_ID = "seeddesk-live-agent-probe-initialize"
LIVE_PROBE_INSTRUCTIONS = (
    "SeedDesk Mutator acceptance contract v1 live connectivity probe. "
    "Reply briefly to the user and do not use tools or modify files."
)

# The app-server protocol identifies these as network/stream failures rather
# than provider replies. Provider errors such as usageLimitExceeded are valid
# evidence that the request reached Codex and therefore pass this connectivity
# probe.
CODEX_TRANSPORT_ERROR_KEYS = {
    "httpConnectionFailed",
    "responseStreamConnectionFailed",
    "responseStreamDisconnected",
    "responseTooManyFailedAttempts",
}
CODEX_PROVIDER_ERROR_CODES = {
    "badRequest",
    "contextWindowExceeded",
    "cyberPolicy",
    "internalServerError",
    "serverOverloaded",
    "unauthorized",
    "usageLimitExceeded",
}
CODEX_LOCAL_ERROR_CODES = {
    "other",
    "sandboxError",
    "sessionBudgetExceeded",
    "threadRollbackFailed",
}
CLAUDE_PROVIDER_ERROR_CODES = {
    "api_error",
    "authentication_error",
    "billing_error",
    "invalid_request_error",
    "not_found_error",
    "overloaded_error",
    "permission_error",
    "rate_limit",
    "rate_limit_error",
    "request_too_large",
}
CLAUDE_HTTP_STATUS_KEYS = {
    "apiErrorStatus",
    "api_error_status",
    "httpStatus",
    "http_status",
    "httpStatusCode",
    "http_status_code",
    "statusCode",
    "status_code",
}
CLAUDE_LOCAL_RESULT_SUBTYPES = {
    "error_cancelled",
    "error_max_budget_usd",
    "error_max_structured_output_retries",
    "error_max_turns",
    "error_session_not_found",
    "interrupted",
}
PROVIDER_LIMIT_FRAGMENTS = (
    "credit balance",
    "hit your weekly limit",
    "hit your limit",
    "out of extra usage",
    "out of usage",
    "quota",
    "rate limit",
    "rate_limit",
    "rate limited",
    "usage allocation",
    "usage credits",
    "usage limit",
)
TRANSPORT_ERROR_FRAGMENTS = (
    "connection error",
    "connection refused",
    "connection reset",
    "dns",
    "eai_again",
    "enotfound",
    "error_network",
    "error_timeout",
    "failed to connect",
    "failed to lookup address",
    "getaddrinfo",
    "host unreachable",
    "name or service not known",
    "network error",
    "response stream disconnected",
    "socket hang up",
    "temporary failure in name resolution",
    "timed out",
    "timeout",
    "too many failed attempts",
    "unable to connect",
    "websocket",
)


class ProbeFailure(RuntimeError):
    """A live probe could not prove an API response."""


@dataclass(frozen=True)
class ResolverMount:
    source: Path
    destination: Path


@dataclass(frozen=True)
class ProbeResult:
    agent: str
    evidence: str


@dataclass(frozen=True)
class ErrorClassification:
    kind: str
    name: str


def path_is_within(path: Path, parent: Path) -> bool:
    try:
        path.relative_to(parent)
    except ValueError:
        return False
    return True


def resolver_mount(
    resolv_conf: Path = RESOLV_CONF,
    run_root: Path = Path("/run"),
    private_runtime: Path = PRIVATE_RUNTIME,
) -> ResolverMount | None:
    """Mutator's private `/run` tmpfs leaves `/etc/resolv.conf` dangling if its lexical chain or
    canonical target enters `/run`; mount the canonical backing file at that `/run` destination to
    preserve DNS while isolating `/run/seeddesk`.
    """

    try:
        link_mode = resolv_conf.lstat().st_mode
    except OSError as error:
        raise ProbeFailure(f"inspect {resolv_conf}: {error}") from error
    if not stat.S_ISLNK(link_mode):
        return None
    runtime_target = first_runtime_path_in_resolution(resolv_conf, run_root)

    try:
        source = resolv_conf.resolve(strict=True)
    except (OSError, RuntimeError) as error:
        raise ProbeFailure(f"resolve {resolv_conf}: {error}") from error
    try:
        mode = source.stat().st_mode
    except OSError as error:
        raise ProbeFailure(f"inspect resolver source {source}: {error}") from error
    if not stat.S_ISREG(mode):
        raise ProbeFailure(f"resolver source {source} is not a regular file")

    if runtime_target is not None:
        destination = runtime_target
    elif path_is_within(source, run_root):
        # This covers lexical spellings through /var/run and similar links.
        destination = source
    else:
        return None
    if path_is_within(source, private_runtime) or path_is_within(
        destination, private_runtime
    ):
        raise ProbeFailure(
            "refuse to expose resolver source through private SeedDesk runtime "
            f"path {destination}"
        )
    return ResolverMount(source=source, destination=destination)


def first_runtime_path_in_resolution(path: Path, run_root: Path) -> Path | None:
    path = Path(os.path.normpath(path))
    run_root = Path(os.path.normpath(run_root))
    if not path.is_absolute() or not run_root.is_absolute():
        raise ProbeFailure("resolver and runtime paths must be absolute")
    pending = deque(path.parts[1:])
    resolved = Path("/")
    expansions: set[Path] = set()
    expansion_count = 0
    while pending:
        resolved /= pending.popleft()
        try:
            mode = resolved.lstat().st_mode
        except OSError as error:
            raise ProbeFailure(f"inspect resolver path component {resolved}: {error}") from error
        if not stat.S_ISLNK(mode):
            continue
        try:
            link = Path(os.readlink(resolved))
        except OSError as error:
            raise ProbeFailure(f"read resolver symlink {resolved}: {error}") from error
        target = link if link.is_absolute() else resolved.parent / link
        expanded = Path(os.path.normpath(target.joinpath(*pending)))
        if path_is_within(expanded, run_root):
            return expanded
        expansion_count += 1
        if expansion_count > 40:
            raise ProbeFailure("resolver symlink chain exceeded 40 expansions")
        if expanded in expansions:
            raise ProbeFailure(f"resolver symlink chain contains a cycle at {resolved}")
        expansions.add(expanded)
        pending = deque(expanded.parts[1:])
        resolved = Path("/")
    return None


def required_executable(path: Path, label: str) -> Path:
    if not path.is_absolute():
        raise ProbeFailure(f"{label} path must be absolute: {path}")
    try:
        mode = path.stat().st_mode
    except OSError as error:
        raise ProbeFailure(f"inspect {label} at {path}: {error}") from error
    if not stat.S_ISREG(mode) or mode & 0o111 == 0:
        raise ProbeFailure(f"{label} is not a regular executable file: {path}")
    return path


def discover_agent_executable(home: Path, name: str, search_path: str, nvm: Path) -> Path:
    """Match Mutator's standard-location, PATH, then nvm discovery order."""
    candidates = [home / ".local/bin" / name]
    candidates.extend(Path(part) / name for part in search_path.split(os.pathsep) if Path(part).is_absolute())
    installed = []
    for directory in (nvm / "versions/node").glob("v*.*.*"):
        try:
            version = tuple(int(part) for part in directory.name[1:].split("."))
        except ValueError:
            continue
        if len(version) == 3:
            installed.append((version, directory / "bin" / name))
    installed.sort(reverse=True)
    try:
        default = tuple(int(part) for part in (nvm / "alias/default").read_text().strip().removeprefix("v").split("."))
    except (OSError, ValueError):
        default = ()
    if 1 <= len(default) <= 3:
        installed.sort(key=lambda item: item[0][:len(default)] != default)
    candidates.extend(path for _, path in installed)
    for path in candidates:
        try:
            required_executable(path, name)
        except ProbeFailure:
            continue
        return path
    return candidates[0]


def agent_executables() -> dict[str, Path]:
    home = Path(os.environ.get("HOME", ""))
    if not home.is_absolute():
        raise ProbeFailure("HOME must name an absolute directory")
    nvm = Path(os.environ.get("NVM_DIR", str(home / ".nvm")))
    if not nvm.is_absolute():
        nvm = home / ".nvm"
    search_path = os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin")
    return {label: required_executable(
        Path(os.environ[variable]) if variable in os.environ else discover_agent_executable(home, name, search_path, nvm),
        f"{label} CLI",
    ) for label, name, variable in (
        ("Codex", "codex", "SEEDDESK_CODEX_PATH"),
        ("Claude", "claude", "SEEDDESK_CLAUDE_PATH"),
    )}


def writable_agent_state_paths() -> list[Path]:
    home = Path(os.environ.get("HOME", ""))
    if not home.is_absolute():
        raise ProbeFailure("HOME must name an absolute directory")
    candidates = {
        home / relative
        for relative in (
            ".codex",
            ".claude",
            ".claude.json",
            ".cargo",
            ".rustup",
            ".cache",
            ".npm",
            ".local/state",
        )
    }
    for variable in ("CARGO_HOME", "RUSTUP_HOME"):
        value = os.environ.get(variable)
        if value is None:
            continue
        path = Path(value)
        if not path.is_absolute():
            raise ProbeFailure(f"{variable} must be absolute when set")
        candidates.add(path)
    return sorted(path for path in candidates if path.exists())


def sandbox_command(payload: list[str], instructions: Path | None = None) -> list[str]:
    required_executable(BWRAP, "Bubblewrap")
    command = [
        str(BWRAP),
        "--die-with-parent",
        "--unshare-pid",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/run",
        "--dir",
        str(PRIVATE_RUNTIME),
    ]
    mount = resolver_mount()
    if mount is not None:
        command.extend(
            [
                "--dir",
                str(mount.destination.parent),
                "--ro-bind",
                str(mount.source),
                str(mount.destination),
            ]
        )
    for path in writable_agent_state_paths():
        command.extend(["--bind", str(path), str(path)])
    if instructions is not None:
        command.extend(["--ro-bind", str(instructions), str(CLAUDE_INSTRUCTIONS)])
    command.extend(["--chdir", str(ROOT), "--", *payload])
    return command


def sandbox_preflight() -> None:
    checks = (
        (
            "resolver is unreadable",
            ["/usr/bin/test", "-s", str(RESOLV_CONF)],
        ),
        (
            "SeedDesk control endpoint is visible",
            ["/usr/bin/test", "!", "-e", str(PRIVATE_RUNTIME / "control")],
        ),
    )
    for failure, payload in checks:
        command = sandbox_command(payload)
        try:
            completed = subprocess.run(
                command,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=15,
                check=False,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise ProbeFailure(f"start Bubblewrap preflight: {error}") from error
        if completed.returncode != 0:
            detail = completed.stderr.strip()
            suffix = f": {detail}" if detail else ""
            raise ProbeFailure(f"{failure} in the Mutator-shaped sandbox{suffix}")


class JsonLineProcess:
    def __init__(self, label: str, command: list[str]):
        self.label = label
        try:
            self.process = subprocess.Popen(
                command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
            )
        except OSError as error:
            raise ProbeFailure(f"start {label}: {error}") from error
        if self.process.stdin is None or self.process.stdout is None or self.process.stderr is None:
            self.close()
            raise ProbeFailure(f"start {label}: required process pipes were not created")
        self.input = self.process.stdin
        self.output = self.process.stdout
        self.diagnostics = self.process.stderr
        self.events: queue.Queue[tuple[str, str | None]] = queue.Queue()
        self.stderr_tail: deque[str] = deque(maxlen=MAX_DIAGNOSTIC_LINES)
        self.stdout_eof = False
        self.readers = [
            self._start_reader("stdout", self.output),
            self._start_reader("stderr", self.diagnostics),
        ]

    def _start_reader(self, stream_name: str, stream: TextIO) -> threading.Thread:
        def read_lines() -> None:
            try:
                for line in stream:
                    self.events.put((stream_name, line))
            finally:
                self.events.put((stream_name, None))

        reader = threading.Thread(
            target=read_lines,
            name=f"seeddesk-{self.label.lower()}-{stream_name}",
            daemon=True,
        )
        reader.start()
        return reader

    def send(self, message: dict[str, Any]) -> None:
        try:
            self.input.write(json.dumps(message, separators=(",", ":")) + "\n")
            self.input.flush()
        except (OSError, BrokenPipeError) as error:
            raise ProbeFailure(
                f"write to {self.label}: {error}{self.diagnostic_suffix()}"
            ) from error

    def next_message(self, deadline: float, waiting_for: str) -> dict[str, Any]:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise ProbeFailure(
                    f"{self.label} timed out waiting for {waiting_for}"
                    f"{self.diagnostic_suffix()}"
                )
            try:
                stream_name, line = self.events.get(timeout=remaining)
            except queue.Empty as error:
                raise ProbeFailure(
                    f"{self.label} timed out waiting for {waiting_for}"
                    f"{self.diagnostic_suffix()}"
                ) from error
            if line is None:
                if stream_name == "stdout":
                    self.stdout_eof = True
                if self.stdout_eof:
                    returncode = self.process.poll()
                    raise ProbeFailure(
                        f"{self.label} exited before {waiting_for}"
                        f" (status {returncode}){self.diagnostic_suffix()}"
                    )
                continue
            line = line.strip()
            if stream_name == "stderr":
                if line:
                    self.stderr_tail.append(line)
                continue
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError as error:
                raise ProbeFailure(
                    f"{self.label} wrote non-JSON protocol output: {line[:200]!r}"
                    f"{self.diagnostic_suffix()}"
                ) from error
            if not isinstance(message, dict):
                raise ProbeFailure(
                    f"{self.label} wrote a non-object protocol message"
                    f"{self.diagnostic_suffix()}"
                )
            return message

    def diagnostic_suffix(self) -> str:
        if not self.stderr_tail:
            return ""
        detail = " | ".join(self.stderr_tail)
        if len(detail) > MAX_DIAGNOSTIC_CHARACTERS:
            detail = detail[-MAX_DIAGNOSTIC_CHARACTERS:]
        return f"; recent stderr: {detail}"

    def close(self) -> None:
        process = getattr(self, "process", None)
        if process is None:
            return
        input_stream = getattr(self, "input", None)
        if input_stream is not None:
            try:
                input_stream.close()
            except OSError:
                pass
        if process.poll() is None:
            try:
                process.terminate()
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                try:
                    process.kill()
                except ProcessLookupError:
                    pass
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
        for stream_name in ("output", "diagnostics"):
            stream = getattr(self, stream_name, None)
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass
        for reader in getattr(self, "readers", []):
            reader.join(timeout=1)

    def __enter__(self) -> JsonLineProcess:
        return self

    def __exit__(self, _kind: object, _value: object, _traceback: object) -> None:
        self.close()


def response_error(message: dict[str, Any]) -> str | None:
    error = message.get("error")
    if error is None:
        return None
    if isinstance(error, dict) and isinstance(error.get("message"), str):
        return error["message"]
    return json.dumps(error, separators=(",", ":"))[:300]


def value_contains_fragment(value: Any, fragments: tuple[str, ...]) -> bool:
    if isinstance(value, dict):
        return any(value_contains_fragment(item, fragments) for item in value.values())
    if isinstance(value, list):
        return any(value_contains_fragment(item, fragments) for item in value)
    if isinstance(value, str):
        lowered = value.lower()
        return any(fragment in lowered for fragment in fragments)
    return False


def structured_error_codes(value: Any) -> set[str]:
    codes: set[str] = set()
    if isinstance(value, dict):
        for key, item in value.items():
            if key in {"code", "error", "error_type", "type"} and isinstance(
                item, str
            ):
                codes.add(item)
            codes.update(structured_error_codes(item))
    elif isinstance(value, list):
        for item in value:
            codes.update(structured_error_codes(item))
    return codes


def structured_http_statuses(value: Any) -> set[int]:
    statuses: set[int] = set()
    if isinstance(value, dict):
        for key, item in value.items():
            if (
                key in CLAUDE_HTTP_STATUS_KEYS
                and isinstance(item, int)
                and not isinstance(item, bool)
            ):
                statuses.add(item)
            statuses.update(structured_http_statuses(item))
    elif isinstance(value, list):
        for item in value:
            statuses.update(structured_http_statuses(item))
    return statuses


def classify_codex_error(error: Any) -> ErrorClassification:
    if not isinstance(error, dict):
        return ErrorClassification("malformed", "missing structured Codex error")
    info = error.get("codexErrorInfo")
    if isinstance(info, str):
        if info in CODEX_PROVIDER_ERROR_CODES:
            return ErrorClassification("provider", info)
        if info in CODEX_LOCAL_ERROR_CODES:
            return ErrorClassification("local", info)
        return ErrorClassification("malformed", f"unknown Codex error code {info}")
    if isinstance(info, dict):
        transport = CODEX_TRANSPORT_ERROR_KEYS.intersection(info)
        if transport:
            return ErrorClassification("transport", sorted(transport)[0])
        return ErrorClassification("local", "non-provider Codex error")
    return ErrorClassification("malformed", "Codex error has no codexErrorInfo")


def classify_claude_terminal_error(message: dict[str, Any]) -> ErrorClassification:
    payload = {
        key: message[key]
        for key in (
            "error",
            "errors",
            "result",
            *sorted(CLAUDE_HTTP_STATUS_KEYS),
        )
        if key in message
    }
    if not payload:
        return ErrorClassification("malformed", "Claude error result has no detail")
    provider_codes = structured_error_codes(payload).intersection(
        CLAUDE_PROVIDER_ERROR_CODES
    )
    if provider_codes:
        return ErrorClassification("provider", sorted(provider_codes)[0])
    if 429 in structured_http_statuses(payload):
        return ErrorClassification("provider", "HTTP 429 rate limit")
    if value_contains_fragment(payload, PROVIDER_LIMIT_FRAGMENTS):
        return ErrorClassification("provider", "usage or rate limit")
    if value_contains_fragment(payload, TRANSPORT_ERROR_FRAGMENTS):
        return ErrorClassification("transport", "network or stream failure")
    return ErrorClassification("local", "unclassified Claude error")


def classification_failure(agent: str, classification: ErrorClassification) -> ProbeFailure:
    return ProbeFailure(
        f"{agent} ended with a {classification.kind} failure ({classification.name})"
    )


def codex_thread_start_request(project_root: Path) -> dict[str, Any]:
    return {
        "method": "thread/start",
        "id": CODEX_THREAD_START_ID,
        "params": {
            "cwd": str(project_root),
            "sandbox": "danger-full-access",
            "approvalPolicy": "never",
            "ephemeral": True,
            "developerInstructions": LIVE_PROBE_INSTRUCTIONS,
        },
    }


def claude_command_arguments(executable: Path) -> list[str]:
    return [
        str(executable),
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--permission-mode",
        "bypassPermissions",
        "--append-system-prompt-file",
        str(CLAUDE_INSTRUCTIONS),
    ]


@dataclass
class CodexTurnState:
    response_seen: bool = False
    terminal_error: dict[str, Any] | None = None
    # Codex reports token counts (never price) that Mutator turns into chat cost; missing or
    # reshaped usage reports would silently freeze every Codex chat's cost figure.
    usage_seen: bool = False

    def apply(self, message: dict[str, Any]) -> ProbeResult | None:
        if message.get("id") == CODEX_TURN_START_ID:
            error = response_error(message)
            if error is not None:
                raise ProbeFailure(f"Codex rejected turn/start locally: {error}")
            if not isinstance(message.get("result"), dict):
                raise ProbeFailure("Codex turn/start returned a malformed result")
            return None

        method = message.get("method")
        params = message.get("params")
        if method in {
            "item/agentMessage/delta",
            "item/completed",
            "thread/tokenUsage/updated",
            "error",
            "turn/completed",
        }:
            if not isinstance(params, dict):
                raise ProbeFailure(f"Codex {method} omitted object params")
        else:
            return None

        if method == "thread/tokenUsage/updated":
            usage = params.get("tokenUsage")
            total = usage.get("total") if isinstance(usage, dict) else None
            if not isinstance(total, dict) or any(
                not isinstance(total.get(name), int) or isinstance(total.get(name), bool)
                for name in ("inputTokens", "cachedInputTokens", "outputTokens")
            ):
                raise ProbeFailure(
                    "Codex token usage omitted the cumulative counts a chat's cost is priced from"
                )
            self.usage_seen = True
            return None

        if method == "item/agentMessage/delta":
            if not isinstance(params.get("delta"), str):
                raise ProbeFailure("Codex assistant delta omitted text")
            self.response_seen = True
            return None

        if method == "item/completed":
            item = params.get("item")
            if not isinstance(item, dict):
                raise ProbeFailure("Codex item/completed omitted its item")
            if item.get("type") == "agentMessage":
                if not isinstance(item.get("text"), str):
                    raise ProbeFailure("Codex completed assistant item omitted text")
                self.response_seen = True
            return None

        if method == "error":
            will_retry = params.get("willRetry")
            error = params.get("error")
            if not isinstance(will_retry, bool) or not isinstance(error, dict):
                raise ProbeFailure("Codex error notification is malformed")
            classification = classify_codex_error(error)
            if classification.kind == "malformed":
                raise classification_failure("Codex", classification)
            if not will_retry:
                self.terminal_error = error
            return None

        turn = params.get("turn")
        if not isinstance(turn, dict):
            raise ProbeFailure("Codex turn/completed omitted its turn")
        status = turn.get("status")
        items = turn.get("items")
        if not isinstance(status, str) or not isinstance(items, list):
            raise ProbeFailure("Codex turn/completed is malformed")
        for item in items:
            if not isinstance(item, dict):
                raise ProbeFailure("Codex completed turn contains a malformed item")
            if item.get("type") == "agentMessage":
                if not isinstance(item.get("text"), str):
                    raise ProbeFailure("Codex completed turn has an invalid assistant item")
                self.response_seen = True

        turn_error = turn.get("error")
        effective_error = turn_error if turn_error is not None else self.terminal_error
        if self.terminal_error is not None:
            earlier = classify_codex_error(self.terminal_error)
            if earlier.kind != "provider":
                raise classification_failure("Codex", earlier)
        if status == "completed":
            if effective_error is not None:
                raise ProbeFailure("Codex completed successfully after a terminal error")
            if not self.response_seen:
                raise ProbeFailure("Codex completed without returning an assistant response")
            if not self.usage_seen:
                raise ProbeFailure(
                    "Codex completed without reporting what the thread used, "
                    "which is what a chat's cost is priced from"
                )
            return ProbeResult("Codex", "received a completed provider response")
        if status == "interrupted":
            raise ProbeFailure("Codex turn was interrupted locally")
        if status != "failed":
            raise ProbeFailure(f"Codex returned unknown terminal status {status!r}")
        classification = classify_codex_error(effective_error)
        if classification.kind == "provider":
            return ProbeResult(
                "Codex", f"received a terminal provider error ({classification.name})"
            )
        raise classification_failure("Codex", classification)

    def incomplete_failure(self, detail: str) -> ProbeFailure:
        if self.terminal_error is not None:
            classification = classify_codex_error(self.terminal_error)
            if classification.kind != "provider":
                return classification_failure("Codex", classification)
        phase = "after partial output" if self.response_seen else "before any response"
        return ProbeFailure(f"Codex ended {phase} without terminal completion: {detail}")


@dataclass
class ClaudeTurnState:
    response_seen: bool = False

    def apply(self, message: dict[str, Any]) -> ProbeResult | None:
        kind = message.get("type")
        if kind == "assistant":
            assistant = message.get("message")
            if not isinstance(assistant, dict) or not isinstance(
                assistant.get("content"), list
            ):
                raise ProbeFailure("Claude assistant message is malformed")
            for block in assistant["content"]:
                if not isinstance(block, dict):
                    raise ProbeFailure("Claude assistant content block is malformed")
                if block.get("type") == "text":
                    if not isinstance(block.get("text"), str):
                        raise ProbeFailure("Claude assistant text block omitted text")
                    self.response_seen = True
            return None

        if kind == "stream_event":
            event = message.get("event")
            if not isinstance(event, dict) or not isinstance(event.get("type"), str):
                raise ProbeFailure("Claude stream_event is malformed")
            event_type = event["type"]
            if event_type == "message_start":
                announced = event.get("message")
                if not isinstance(announced, dict) or not isinstance(
                    announced.get("id"), str
                ):
                    raise ProbeFailure("Claude message_start omitted its message id")
                self.response_seen = True
            elif event_type == "content_block_start":
                block = event.get("content_block")
                if not isinstance(block, dict):
                    raise ProbeFailure("Claude content_block_start omitted its block")
                if block.get("type") == "text":
                    self.response_seen = True
            elif event_type == "content_block_delta":
                delta = event.get("delta")
                if not isinstance(delta, dict):
                    raise ProbeFailure("Claude content_block_delta omitted its delta")
                if delta.get("type") == "text_delta":
                    if not isinstance(delta.get("text"), str):
                        raise ProbeFailure("Claude text delta omitted text")
                    self.response_seen = True
            return None

        if kind == "rate_limit_event":
            # Provider activity is not a terminal answer. The following result
            # still decides whether this turn passed or failed.
            return None

        if kind != "result":
            return None
        subtype = message.get("subtype")
        is_error = message.get("is_error")
        if not isinstance(subtype, str) or not isinstance(is_error, bool):
            raise ProbeFailure("Claude terminal result is malformed")
        # Claude 2.1.220 can report an upstream usage-limit reply with the
        # nominal `success` subtype while setting `is_error` and placing the
        # provider detail in `result`.  Treat `is_error` as authoritative and
        # classify that terminal payload before interpreting the subtype.
        if is_error:
            if subtype in CLAUDE_LOCAL_RESULT_SUBTYPES:
                raise ProbeFailure(f"Claude ended with local status {subtype}")
            classification = classify_claude_terminal_error(message)
            if classification.kind == "provider":
                return ProbeResult(
                    "Claude",
                    f"received a terminal provider error ({classification.name})",
                )
            raise classification_failure("Claude", classification)
        if subtype == "success":
            if not isinstance(message.get("result"), str):
                raise ProbeFailure("Claude success result omitted its response")
            # Claude reports a running `total_cost_usd` whose delta Mutator uses for chat cost;
            # omitting it would silently freeze every Claude chat's cost figure.
            cost = message.get("total_cost_usd")
            if (
                isinstance(cost, bool)
                or not isinstance(cost, (int, float))
                or not math.isfinite(cost)
                or cost < 0
            ):
                raise ProbeFailure(
                    "Claude success result omitted the running cost a chat's figure is added up from"
                )
            # The result field's presence is response evidence, but its text is
            # deliberately never inspected or classified.
            return ProbeResult("Claude", "received a completed provider response")
        raise ProbeFailure("Claude non-success result is not marked as an error")

    def incomplete_failure(self, detail: str) -> ProbeFailure:
        phase = "after partial output" if self.response_seen else "before any response"
        return ProbeFailure(f"Claude ended {phase} without terminal completion: {detail}")


def probe_codex(executable: Path, timeout_seconds: float) -> ProbeResult:
    command = sandbox_command([str(executable), "app-server"])
    deadline = time.monotonic() + timeout_seconds
    with JsonLineProcess("Codex", command) as process:
        process.send(
            {
                "method": "initialize",
                "id": CODEX_INITIALIZE_ID,
                "params": {
                    "clientInfo": {
                        "name": "seeddesk_live_agent_probe",
                        "title": "SeedDesk live agent probe",
                        "version": "1",
                    }
                },
            }
        )
        while True:
            message = process.next_message(deadline, "initialize response")
            if message.get("id") != CODEX_INITIALIZE_ID:
                continue
            error = response_error(message)
            if error is not None:
                raise ProbeFailure(f"Codex initialize failed: {error}")
            break

        process.send({"method": "initialized", "params": {}})
        process.send(codex_thread_start_request(ROOT))
        thread_id: str | None = None
        while thread_id is None:
            message = process.next_message(deadline, "thread/start response")
            if message.get("id") != CODEX_THREAD_START_ID:
                continue
            error = response_error(message)
            if error is not None:
                raise ProbeFailure(f"Codex thread/start failed: {error}")
            result = message.get("result")
            if not isinstance(result, dict):
                raise ProbeFailure("Codex thread/start returned a malformed result")
            thread = result.get("thread")
            if not isinstance(thread, dict):
                raise ProbeFailure("Codex thread/start omitted its thread")
            candidate = thread.get("id")
            if not isinstance(candidate, str) or not candidate:
                raise ProbeFailure("Codex thread/start omitted its thread id")
            thread_id = candidate

        process.send(
            {
                "method": "turn/start",
                "id": CODEX_TURN_START_ID,
                "params": {
                    "threadId": thread_id,
                    "input": [{"type": "text", "text": "Hi"}],
                },
            }
        )
        state = CodexTurnState()
        while True:
            try:
                message = process.next_message(deadline, "terminal turn completion")
            except ProbeFailure as error:
                raise state.incomplete_failure(str(error)) from error
            result = state.apply(message)
            if result is not None:
                return result


def probe_claude(executable: Path, timeout_seconds: float) -> ProbeResult:
    with tempfile.NamedTemporaryFile("w", encoding="utf-8") as instructions:
        instructions.write(LIVE_PROBE_INSTRUCTIONS)
        instructions.flush()
        command = sandbox_command(
            claude_command_arguments(executable), Path(instructions.name)
        )
        return converse_with_claude(command, timeout_seconds)


def converse_with_claude(command: list[str], timeout_seconds: float) -> ProbeResult:
    deadline = time.monotonic() + timeout_seconds
    with JsonLineProcess("Claude", command) as process:
        process.send(
            {
                "type": "control_request",
                "request_id": CLAUDE_INITIALIZE_ID,
                "request": {"subtype": "initialize"},
            }
        )
        while True:
            message = process.next_message(deadline, "initialize response")
            if message.get("type") != "control_response":
                continue
            response = message.get("response")
            if not isinstance(response, dict):
                continue
            if response.get("request_id") != CLAUDE_INITIALIZE_ID:
                continue
            if response.get("subtype") != "success":
                raise ProbeFailure(
                    f"Claude initialize failed: {str(response.get('error'))[:300]}"
                )
            break

        process.send(
            {
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": "Hi"}],
                },
            }
        )
        state = ClaudeTurnState()
        while True:
            try:
                message = process.next_message(deadline, "terminal turn completion")
            except ProbeFailure as error:
                raise state.incomplete_failure(str(error)) from error
            result = state.apply(message)
            if result is not None:
                return result


def positive_timeout(value: str) -> float:
    try:
        parsed = float(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be a number of seconds") from error
    if not 1.0 <= parsed <= 900.0:
        raise argparse.ArgumentTypeError("must be between 1 and 900 seconds")
    return parsed


def arguments(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Send one real 'Hi' turn to Codex and Claude through the "
            "Mutator-shaped Bubblewrap sandbox."
        )
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="validate executables and the sandbox resolver without contacting an API",
    )
    parser.add_argument(
        "--timeout",
        type=positive_timeout,
        default=os.environ.get(
            "SEEDDESK_LIVE_AGENT_TIMEOUT_SECONDS", str(DEFAULT_TIMEOUT_SECONDS)
        ),
        metavar="SECONDS",
        help=(
            "per-agent deadline including startup (default: 120; environment: "
            "SEEDDESK_LIVE_AGENT_TIMEOUT_SECONDS)"
        ),
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    options = arguments(argv)
    if os.geteuid() == 0:
        print(
            "The live agent probe must run as the signed-in desktop user, never as root.",
            file=sys.stderr,
        )
        return 2
    try:
        executables = agent_executables()
        sandbox_preflight()
    except ProbeFailure as error:
        print(f"Live agent probe preflight failed: {error}", file=sys.stderr)
        return 1

    if options.check:
        mount = resolver_mount()
        resolver = (
            "the read-only root mount"
            if mount is None
            else f"exact resolver bind {mount.source} -> {mount.destination}"
        )
        print(f"Offline live-agent preflight passed using {resolver}.")
        print(f"Codex: {executables['Codex']}")
        print(f"Claude: {executables['Claude']}")
        print("No API request was made.")
        return 0

    print(
        "Sending one real 'Hi' turn to Codex and Claude in parallel; "
        "provider usage-limit replies count as connectivity.",
        flush=True,
    )
    probes = {
        "Codex": probe_codex,
        "Claude": probe_claude,
    }
    results: dict[str, ProbeResult] = {}
    failures: dict[str, str] = {}
    with ThreadPoolExecutor(max_workers=2, thread_name_prefix="seeddesk-live-probe") as pool:
        futures = {
            pool.submit(probe, executables[agent], options.timeout): agent
            for agent, probe in probes.items()
        }
        for future in as_completed(futures):
            agent = futures[future]
            try:
                results[agent] = future.result()
            except ProbeFailure as error:
                failures[agent] = str(error)
            except Exception as error:
                failures[agent] = f"unexpected probe failure: {error}"

    for agent in ("Codex", "Claude"):
        if agent in results:
            print(f"PASS {agent}: {results[agent].evidence}.")
        else:
            print(f"FAIL {agent}: {failures.get(agent, 'no result')}.", file=sys.stderr)
    if failures:
        return 1
    print("All live Mutator agent API connectivity probes passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
