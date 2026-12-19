"""
Scoped clipboard paste consumed by an owned foreground PTY reader.
Uses the scoped transport for its setup line because physical submission would pause the active MCP
grant; the shared reader owns raw mode/retirement while the Bash envelope owns status and prompt.
"""
from __future__ import annotations

import base64
from dataclasses import asdict
import hashlib
import json
import shlex
import uuid

from .causal_wait import await_condition
from .operation import operation_scope
from .terminal_command import CommandCompletion, ShellIdentity, command_source
from .terminal_operations import PromptReceipt


def exact(value, expected):
    return json.dumps(value, sort_keys=True) == json.dumps(expected, sort_keys=True)


class ScopedPaste:
    """Register before staging or dispatch; retain uncertain allocations."""

    def __init__(self, guest, bridge, terminal, payload):
        encoded = payload.encode("ascii")
        if not 0 < len(encoded) <= 4096 or any(byte < 32 or byte > 126 for byte in encoded):
            raise ValueError("the private paste requires bounded printable fixture bytes")
        self.guest, self.bridge, self.terminal = guest, bridge, terminal
        self.payload, self.encoded = payload, encoded
        self.record = bridge.terminal_custody_record(terminal)
        self.shell = self.record.receipt.shell
        root = terminal.instance.client_process or terminal.instance.process
        if root is None:
            raise RuntimeError("the paste target has no retained terminal process")
        self.prompt_path = f"{self.record.directory}/{root.pid}"
        self.nonce = uuid.uuid4().hex
        self.path = "/home/seedtest/.window-paste-" + self.nonce
        self.command_path = self.path + "/shell"
        self.admitted = self.consumption = None
        self.staged = self.dispatched = self.released = self.finished = self.retired = False

    def _write(self, name, value):
        from .interactive_exchange import _exchange_write
        _exchange_write(self.guest, self.path + "/" + name, value)

    def _read(self, name):
        from .interactive_exchange import _exchange_read
        return _exchange_read(self.guest, self.path + "/" + name)

    def _receipt(self, name, deadline):
        return await_condition(lambda: self._read(name), lambda value: value is not None,
            boundary="the scoped paste " + name, seconds=deadline.remaining)

    def _text(self, path):
        result = self.guest.ssh("head -c 513 -- " + shlex.quote(path), check=False)
        if result.returncode:
            return None
        if len(result.stdout.encode()) > 512:
            raise RuntimeError("the scoped paste shell receipt exceeds its bound")
        return result.stdout

    def _prompt(self):
        raw = self._text(self.prompt_path)
        if raw is None:
            return None
        prompt = PromptReceipt.parse(raw, self.record.nonce)
        if prompt.shell != self.shell or prompt.ordinal < self.record.receipt.ordinal:
            raise RuntimeError("the scoped paste prompt changed its retained shell")
        return prompt

    def stage(self, *, deadline):
        from .interactive_exchange import TERMINAL_REPEAT_READER
        with operation_scope(deadline, guest=self.guest) as bound:
            if self.staged:
                raise RuntimeError("the scoped paste was already staged")
            self.bridge.require_native(self.terminal.instance, bound)
            self.baseline = await_condition(self._prompt, lambda prompt: prompt is not None,
                boundary="the original paste shell prompt", seconds=bound.remaining)
            # Executing the known literal after a successful exact-byte reader
            # preserves the old marker without interpreting observer output.
            body = f"python3 {self.path}/reader.py {self.path} {self.nonce} exact-ascii && {self.payload}"
            source = command_source(self.nonce, self.command_path, self.shell, body,
                                    prompt_nonce=self.record.nonce)
            files = {"reader.py": TERMINAL_REPEAT_READER.encode(), "shell/command": source.encode(),
                     "expected": self.encoded}
            self.staged = True
            self.guest.ssh("mkdir -m 700 -- " + shlex.quote(self.path) + " " + shlex.quote(self.command_path))
            for name, content in files.items():
                encoded = shlex.quote(base64.b64encode(content).decode())
                self.guest.ssh(f"printf %s {encoded} | base64 -d > {self.path}/{name}")  # atomic-write: exempt staged before start() dispatches the line that reads it

    def start(self, dispatch, *, deadline):
        with operation_scope(deadline, guest=self.guest) as bound:
            if not self.staged or self.dispatched:
                raise RuntimeError("the scoped paste setup line is not available")
            self.dispatched = True
            dispatch(f". {self.command_path}/command\n")
            started = await_condition(lambda: self._text(self.command_path + "/started"),
                lambda value: value is not None, boundary="the scoped paste Bash body starts",
                seconds=bound.remaining)
            if ShellIdentity.receipt(started, self.nonce) != self.shell:
                raise RuntimeError("the scoped paste started in another Bash incarnation")
            admitted = self._receipt("admitted", bound)
            process = admitted.get("process", {})
            if (admitted.get("allocation") != self.nonce
                    or not exact(admitted.get("shell"), asdict(self.shell))
                    or type(admitted.get("tty")) is not int or admitted["tty"] != self.shell.tty
                    or admitted.get("input_kind") != "exact_ascii"
                    or type(process.get("pid")) is not int or process["pid"] <= 0
                    or type(process.get("start_ticks")) is not int or process["start_ticks"] < 0):
                raise RuntimeError("the scoped paste reader belongs to another shell or allocation")
            self.admitted = admitted
            self.bridge.require_native(self.terminal.instance, bound)
            self._write("start", {"allocation": self.nonce, "process": process, "command": "start"})
            if not exact(self._receipt("ready", bound), admitted):
                raise RuntimeError("the scoped paste reader changed before raw readiness")

    def consumed(self, *, deadline):
        with operation_scope(deadline, guest=self.guest) as bound:
            if self.admitted is None or self.consumption is not None:
                raise RuntimeError("the scoped paste has no fresh ready receiver")
            value = self._receipt("consumed", bound)
            framing = value.get("framing")
            wanted = {**self.admitted, "count": len(self.encoded),
                      "sha256": hashlib.sha256(self.encoded).hexdigest(), "framing": framing}
            if framing not in ("plain", "bracketed") or not exact(value, wanted):
                raise RuntimeError("the terminal did not consume the exact private clipboard bytes")
            self.consumption = value

    def release(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            if self.consumption is None or self.released:
                raise RuntimeError("the scoped paste cannot release before exact consumption or twice")
            self.released = True
            self._write("released", {"allocation": self.nonce,
                "process": self.admitted["process"], "command": "released"})

    def finish(self, *, deadline):
        with operation_scope(deadline, guest=self.guest) as bound:
            if not self.released or self.finished:
                raise RuntimeError("the scoped paste has no released completion")
            self.finished = True
            if not exact(self._receipt("completed", bound), self.consumption):
                raise RuntimeError("the scoped paste completed with a different input receipt")
            if not exact(self._receipt("restored", bound), self.admitted):
                raise RuntimeError("the scoped paste did not restore its original terminal")
            raw = await_condition(lambda: self._text(self.command_path + "/completed"),
                lambda value: value is not None, boundary="the original Bash completes the paste body",
                seconds=bound.remaining)
            completion = CommandCompletion.parse(raw, self.nonce, self.shell)
            if (completion is None or completion.status != 0
                    or completion.prompt_ordinal < self.baseline.ordinal):
                raise RuntimeError("the scoped paste has no successful original Bash completion")
            prompt = await_condition(self._prompt,
                lambda value: value is not None and value.ordinal > completion.prompt_ordinal,
                boundary="the original Bash resumes after private paste", seconds=bound.remaining)
            if prompt.ordinal != completion.prompt_ordinal + 1:
                raise RuntimeError("the scoped paste skipped its exact resumed Bash prompt")
            self.bridge.require_native(self.terminal.instance, bound)

    def retire(self, *, deadline):
        if self.retired:
            return
        with operation_scope(deadline, guest=self.guest) as bound:
            if self.dispatched:
                result = self.guest.ssh(f"python3 {self.path}/reader.py retire {self.path} {self.nonce} "
                    + shlex.quote(json.dumps(asdict(self.shell))) + " " + str(bound.remaining)).stdout.strip()
                if result not in ("retired", "cancelled-before-admission"):
                    raise RuntimeError("the scoped paste reader gave no retirement receipt")
                if self.finished and result != "retired":
                    raise RuntimeError("the completed paste reader lost its admitted birth")
            # Keep the allocation/tombstone until guest teardown. A queued
            # setup line cannot acquire a new body at the same pathname.
            self.retired = True
