"""Ensure a body never runs twice in Bash (re-type only if consumed without starting; claim blocks
second sourcing; child execution refused); keep claims/sources until guest teardown so path reuse
cannot hijack queued calls.
"""
from __future__ import annotations

from dataclasses import dataclass
import re
import shlex


class TerminalCommandUncertain(RuntimeError):
    """A submitted body has no complete, matching receiver/business outcome."""


@dataclass(frozen=True)
class ShellIdentity:
    pid: int
    start_ticks: int
    tty: int

    @classmethod
    def receipt(cls, text: str, nonce: str) -> ShellIdentity | None:
        fields = text.split()
        if len(fields) != 4 or fields[0] != nonce:
            return None
        try:
            result = cls(*(int(value) for value in fields[1:]))
        except ValueError:
            return None
        return result if result.pid > 0 and result.start_ticks > 0 and result.tty != 0 else None

    def fields(self) -> str:
        return f"{self.pid} {self.start_ticks} {self.tty}"


def _source_function(nonce: str, work: str) -> str:
    if re.fullmatch(r"[0-9a-f]{32}", nonce) is None:
        raise ValueError("terminal command nonces must be fresh UUID hex values")
    # The body is an exact staged source, never interpolated into typed input.
    # Function locals belong only to the envelope; ordinary body cd/export/$$
    # have the same current-shell semantics as the former typed command.
    name = f"seeddesk_command_{nonce}"
    return f"""if test -z "${{BASH_VERSION-}}"; then return 125 2>/dev/null || exit 125; fi
if [[ "${{BASH_SOURCE[0]}}" == "$0" ]]; then exit 125; fi
if [[ "$BASHPID" != "$$" ]]; then return 125; fi
{name}() {{
    local seeddesk_stat_{nonce} seeddesk_fields_{nonce}
    IFS= read -r seeddesk_stat_{nonce} < /proc/$$/stat || return 125
    read -r -a seeddesk_fields_{nonce} <<< "${{seeddesk_stat_{nonce}##*) }}"
    [[ "${{seeddesk_fields_{nonce}[4]}}" != 0 ]] || return 125
{work}
}}
{name}
unset -f {name}
"""


def readiness_source(nonce: str, receipt: str) -> str:
    quoted = shlex.quote(receipt)
    return _source_function(nonce, f"""    printf '%s %s %s %s\\n' {shlex.quote(nonce)} "$$" "${{seeddesk_fields_{nonce}[19]}}" "${{seeddesk_fields_{nonce}[4]}}" > {quoted}.new || return 125
    mv -- {quoted}.new {quoted}
""")


def command_source(nonce: str, directory: str, identity: ShellIdentity, body: str,
                   *, prompt_nonce: str | None = None) -> str:
    quoted = shlex.quote(directory)
    receipt = shlex.quote(f"{nonce} {identity.fields()}")
    prompt_field = ""
    prompt_format = ""
    prompt_guard = ""
    if prompt_nonce is not None:
        if re.fullmatch(r"[0-9a-f]{32}", prompt_nonce) is None:
            raise ValueError("terminal completion requires its owned prompt allocation")
        counter = f"seeddesk_prompt_{prompt_nonce}_count"
        prompt_guard = f'    [[ "${{{counter}-}}" =~ ^[0-9]+$ ]] || return 125\n'
        prompt_field = f' "${{{counter}}}"'
        prompt_format = " %s"
    return _source_function(nonce, f"""    [[ "$$ ${{seeddesk_fields_{nonce}[19]}} ${{seeddesk_fields_{nonce}[4]}}" == {shlex.quote(identity.fields())} ]] || return 125
    mkdir -- {quoted}/claim 2>/dev/null || return 125
    printf '%s\\n' {receipt} > {quoted}/started.new || return 125
    mv -- {quoted}/started.new {quoted}/started || return 125
{body}
    local seeddesk_status_{nonce}=$?
{prompt_guard}    printf '%s %s{prompt_format}\\n' {receipt} "$seeddesk_status_{nonce}"{prompt_field} > {quoted}/completed.new || return 125
    mv -- {quoted}/completed.new {quoted}/completed
""")


@dataclass(frozen=True)
class CommandCompletion:
    """One atomic body-end record, including its actual prompt predecessor."""

    status: int
    prompt_ordinal: int

    @classmethod
    def parse(cls, text: str, nonce: str, identity: ShellIdentity) -> CommandCompletion | None:
        fields = text.split()
        if len(fields) != 6:
            return None
        status = completed_status(" ".join(fields[:5]), nonce, identity)
        if status is None or not fields[5].isdecimal():
            return None
        ordinal = int(fields[5])
        return cls(status, ordinal) if ordinal > 0 else None


def completed_status(text: str, nonce: str, identity: ShellIdentity) -> int | None:
    """Validate all fields (nonce, shell birth, tty, exit status) in one atomic end-of-body record;
    joining a separately sampled diagnostic started file cannot strengthen the proof.
    """
    fields = text.split()
    if len(fields) != 5 or ShellIdentity.receipt(" ".join(fields[:4]), nonce) != identity:
        return None
    try:
        status = int(fields[4])
    except ValueError:
        return None
    return status if 0 <= status <= 255 else None
