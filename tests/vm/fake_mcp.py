#!/usr/bin/env python3
"""What a provider does with the one MCP server SeedDesk declares to it.

The agent doubles are handed the same declaration in the shapes their real CLIs
take it in — Claude's `--mcp-config` JSON, Codex's `-c mcp_servers…` overrides,
and Gemini's ACP session field — and a check that only read those spellings
would prove they were configured, not that they arrive at the same tools. So
each double actually starts the declared server, speaks MCP to it, and records
what it found. The VM layer then compares the recordings.

Nothing here is SeedDesk-specific. It is an ordinary minimal MCP stdio client:
initialize, `tools/list`, and one `tools/call`.
"""

from __future__ import annotations

import base64
import json
import hashlib
import errno
import os
from pathlib import Path
import select
import subprocess
import sys
import time


PROTOCOL_VERSION = "2025-06-18"
# One provider's whole conversation with one server. A double is a fixture, not
# a shell: it asks its three questions and leaves.
PROBE_TIMEOUT_SECONDS = 30
# The VM portal admits one bounded 24 MiB screen-recording answer. A provider
# double must be able to inspect the same result a real provider can, with room
# for the JSON-RPC envelope around it.
MAX_RESPONSE_BYTES = 32 * 1024 * 1024
WINDOW_OPERATIONS = ("status", "snapshot", "input", "type_text", "release")
# How long a sequence keeps asking again while window control answers that it
# is busy. It says so without saying until when, and a loaded guest stretches
# the operation it is finishing; a number of attempts would measure how fast
# this asks rather than how long that operation needs.
BUSY_PATIENCE_SECONDS = 30.0
BUSY_PACE_SECONDS = (0.05, 0.5)


def _publish_whole(path, data, encoding="utf-8"):
    """Replace `path` in one step, as scripts/atomic_file.py does for the
    repository; the probe runs where that module is not installed. A reader polling for the file sees the old one or the
    whole new one, never part of it."""
    path = Path(path)
    staged = path.with_name(f".{path.name}.{os.urandom(6).hex()}.partial")
    with open(staged, "xb") as stream:
        stream.write(data.encode(encoding) if isinstance(data, str) else data)
    os.replace(staged, path)


# A copy of scripts/private_directories.py's helper: the probe runs where that module is not installed.
def private_directory(path: str | os.PathLike[str], mode: int = 0o700, *, exist_ok: bool = False) -> Path:
    """Make `path` and every missing parent, each missing level by `os.mkdir(level, mode)` alone, and return `path`.

    `Path.mkdir(parents=True, mode=mode)` gives `mode` only to the last directory: every parent it makes gets
    0777 masked by the caller's file mask, group-writable under a shell's 002, so a directory meant to be private
    is private only for some callers. Here each missing level gets `mode` masked by the caller's mask: the mask can
    only narrow a level, never widen it, so 0700 stays 0700 under every mask that leaves the owner's bits, and a mask
    that takes owner bits away narrows the owner as the caller asked. No mode is changed afterwards: nothing follows
    a link to change one, and a setgid bit a level inherits stays. A level that exists already is left as it is; an
    existing `path` raises FileExistsError unless `exist_ok`, and so does a file there. scripts/parents_mode_check.py
    refuses every other way of giving a mode together with its parents in test code and holds every copy of this
    function to this text.
    """
    target = Path(path)
    missing = []
    level = target
    while not os.path.lexists(level):
        missing.append(level)
        if level.parent == level:
            break
        level = level.parent
    if not missing and (not exist_ok or not target.is_dir()):
        raise FileExistsError(errno.EEXIST, os.strerror(errno.EEXIST), os.fspath(target))
    for level in reversed(missing):
        try:
            os.mkdir(level, mode)
        except FileExistsError:
            if level == target and not exist_ok:
                raise
    if not target.is_dir():
        raise FileExistsError(errno.EEXIST, os.strerror(errno.EEXIST), os.fspath(target))
    return target


def window_control_busy(call):
    """Only this exact refusal proves that no operation was dispatched."""
    structured = call.get("structured") or {}
    return (call.get("is_error") is True and structured.get("outcome") == "refused"
        and structured.get("delivery_unknown") is False and call.get("text", [])[:1] == [
            "Window control is busy. Wait for the current operation to finish."])


def window_sequence(invoke, steps, *, retry_busy=False):
    """Keep every attempt, including bounded retries of a pre-dispatch refusal."""
    if not isinstance(steps, list) or not 1 <= len(steps) <= 16:
        raise ValueError("fixture sequence must contain 1 through 16 calls")
    calls = []
    for step in steps:
        busy_until = None
        pace = BUSY_PACE_SECONDS[0]
        while True:
            result = invoke(step)
            operation = step.get("operation")
            result["requested_operation"] = operation if operation in WINDOW_OPERATIONS else "unknown"
            calls.append(result)
            if retry_busy and window_control_busy(result):
                now = time.monotonic()
                if busy_until is None:
                    busy_until = now + BUSY_PATIENCE_SECONDS
                if now < busy_until:
                    # sleep: exempt window control answers busy without saying when it will not be
                    time.sleep(pace)
                    pace = min(pace * 2, BUSY_PACE_SECONDS[1])
                    continue
            break
        if result["is_error"] or (result.get("structured") or {}).get("outcome") != "ok":
            break
    return calls


class McpProbeError(RuntimeError):
    """The declared server could not be spoken to at all."""


class Client:
    """One bounded serial connection, like a live provider's MCP connection."""
    def __init__(self, command, arguments, environment, timeout_seconds=PROBE_TIMEOUT_SECONDS):
        child_environment = dict(os.environ)
        child_environment.update(environment)
        self.timeout = timeout_seconds
        self.identifier = 0
        self.previous_consumed_ns = None
        self.buffer = bytearray()
        self.process = subprocess.Popen([command, *arguments], stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=child_environment)
        try:
            self.initialized = self.request("initialize", {
                "protocolVersion": PROTOCOL_VERSION, "capabilities": {},
                "clientInfo": {"name": "seeddesk-fake-provider", "version": "1"}})
            self.process.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
            self.process.stdin.flush()
            self.listed = self.request("tools/list")
        except BaseException:
            self.close()
            raise

    def request(self, method, params=None, *, request_id=None):
        self.identifier += 1
        expected_id = self.identifier if request_id is None else request_id
        message = {"jsonrpc": "2.0", "id": expected_id, "method": method}
        if params is not None:
            message["params"] = params
        self.process.stdin.write(json.dumps(message, separators=(",", ":")).encode() + b"\n")
        self.process.stdin.flush()
        # The answer itself, however long the server takes: its exit closes the
        # stream, which ends the wait at once below, in words.
        while b"\n" not in self.buffer:
            select.select([self.process.stdout], [], [])
            chunk = os.read(self.process.stdout.fileno(), 65536)
            if not chunk:
                raise McpProbeError(f"the declared MCP server answered nothing to {method}")
            self.buffer.extend(chunk)
            if len(self.buffer) > MAX_RESPONSE_BYTES:
                raise McpProbeError("the declared MCP server's answer is too large")
        line, _, tail = self.buffer.partition(b"\n")
        self.buffer = bytearray(tail)
        answer = json.loads(line)
        if answer.get("id") != expected_id or "error" in answer:
            raise McpProbeError(f"{method} failed or returned a mismatched identity")
        return answer.get("result", {})

    def call(self, call="vm_status", call_arguments=None, retain_image=None, *, request_id=None):
        started = time.monotonic_ns()
        params = {"name": call, "arguments": call_arguments or {}}
        called = (self.request("tools/call", params) if request_id is None else
                  self.request("tools/call", params, request_id=request_id))
        consumed = time.monotonic_ns()
        result = summarize(self.initialized, self.listed, called, call, retain_image)
        result["call"]["synthetic_provider_timing"] = {
            "request_started_ns": started, "result_consumed_ns": consumed,
            "previous_result_consumed_ns": self.previous_consumed_ns}
        self.previous_consumed_ns = consumed
        return result

    def sequence(self, steps, retain_image=None, *, retry_busy=False):
        return window_sequence(lambda step: self.call("window_control", step, retain_image)["call"],
            steps, retry_busy=retry_busy)

    def close(self):
        try:
            if self.process.stdin:
                self.process.stdin.close()
            self.process.wait(timeout=self.timeout)
        except Exception:
            self.process.kill()
            self.process.wait(timeout=PROBE_TIMEOUT_SECONDS)
        finally:
            if self.process.stdout:
                self.process.stdout.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def probe(command, arguments, environment, *, call="vm_status", call_arguments=None,
          timeout_seconds=PROBE_TIMEOUT_SECONDS, retain_image=None, request_id=None):
    with Client(command, arguments, environment, timeout_seconds) as client:
        return client.call(call, call_arguments, retain_image, request_id=request_id)


def summarize(initialized, listed, called, call, retain_image):
    if retain_image is not None:
        images = [block for block in called.get("content", []) if block.get("type") == "image"]
        if images:
            if len(images) != 1 or images[0].get("mimeType") != "image/png":
                raise McpProbeError("the retained snapshot did not contain one PNG image")
            _publish_whole(retain_image, base64.b64decode(images[0]["data"], validate=True))

    tools = listed.get("tools", [])
    return {
        "server": initialized.get("serverInfo", {}).get("name"),
        "protocol_version": initialized.get("protocolVersion"),
        "tools": sorted(tool.get("name", "") for tool in tools),
        "schemas": {
            tool.get("name", ""): tool.get("inputSchema", {}) for tool in tools
        },
        "call": {
            "tool": call,
            "bridge_timing": called.get("_meta", {}).get("seeddesk_window_timing"),
            "is_error": bool(called.get("isError")),
            "content_types": [block.get("type") for block in called.get("content", [])],
            "text": [
                block.get("text", "")
                for block in called.get("content", [])
                if block.get("type") == "text"
            ],
            "structured": called.get("structuredContent"),
            # The image a snapshot answers with, recorded only by its size and
            # kind: the bytes themselves are a picture of a guest screen and
            # belong in the artifacts a run retains, never in a record like
            # this one.
            "image_bytes": sum(
                len(block.get("data", ""))
                for block in called.get("content", [])
                if block.get("type") == "image"
            ),
            "image_digest": hashlib.sha256("".join(
                block.get("data", "") for block in called.get("content", [])
                if block.get("type") == "image").encode()).hexdigest(),
            "image_mime_types": [
                block.get("mimeType")
                for block in called.get("content", [])
                if block.get("type") == "image"
            ],
        },
    }


def record(state: Path, declaration: dict, *, call: str = "vm_status") -> None:
    """Probe the one declared server and write what it answered beside a chat.

    A double that was handed no server records that, rather than nothing at
    all: "SeedDesk declared none" and "the double never looked" have to be
    different readings.
    """

    state = Path(os.environ.get("SEEDDESK_FAKE_OBSERVATIONS", str(state)))
    private_directory(state, exist_ok=True)
    document: dict[str, object] = {"declared": declaration}
    servers = declaration.get("servers") or {}
    if len(servers) != 1:
        document["error"] = f"SeedDesk declared {len(servers)} MCP servers, not one"
    else:
        (name, server), = servers.items()
        document["name"] = name
        try:
            document["probe"] = probe(
                server["command"],
                list(server.get("args", [])),
                dict(server.get("env", {})),
                call=call,
            )
        except (McpProbeError, OSError, ValueError, KeyError) as error:
            document["error"] = f"{type(error).__name__}: {error}"
    _publish_whole(state / "seeddesk-fake-mcp.json",
        json.dumps(document, sort_keys=True, indent=1) + "\n", encoding="utf-8"
    )


def main(argv: list[str] | None = None) -> int:
    """Probe one server named on the command line, for hand debugging."""

    arguments = list(sys.argv[1:] if argv is None else argv)
    if not arguments:
        print("usage: fake_mcp.py COMMAND [ARGUMENT...]", file=sys.stderr)
        return 2
    print(json.dumps(probe(arguments[0], arguments[1:], {}), indent=1, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
