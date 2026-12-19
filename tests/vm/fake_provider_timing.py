"""The explicit timing boundary used by the VM's provider doubles.

Installed VM doubles keep their real streaming pauses.  Process-level unit
tests may opt into immediate delivery, but only while writing provider state
below their own disposable HOME.  That makes the fast clock an explicit test
double instead of a production constant or a process-wide monkeypatch.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
import errno
import os
from pathlib import Path
import json
import re
import time
import uuid


TIMING_ENVIRONMENT = "SEEDDESK_FAKE_PROVIDER_TIMING"
INPUT_LOG_ENVIRONMENT = "SEEDDESK_FAKE_INPUT_LOG"
UNIT_IMMEDIATE = "unit-immediate-v1"
STREAM_BOUNDARIES = ("turn-accepted", "first-chunk", "completion-pending")


@dataclass(frozen=True)
class ProviderTiming:
    """One provider double's streaming clock."""

    sleeper: Callable[[float], None]
    immediate: bool = False

    @classmethod
    def from_environment(
        cls,
        environment: Mapping[str, str] | None = None,
        *,
        sleeper: Callable[[float], None] = time.sleep,
    ) -> "ProviderTiming":
        values = os.environ if environment is None else environment
        mode = values.get(TIMING_ENVIRONMENT)
        if mode is None:
            return cls(sleeper)
        if mode != UNIT_IMMEDIATE:
            raise ValueError(f"unsupported fake-provider timing mode {mode!r}")

        home = values.get("HOME")
        log = values.get(INPUT_LOG_ENVIRONMENT)
        if not home or not log:
            raise ValueError(
                f"{UNIT_IMMEDIATE} requires an isolated HOME and "
                f"{INPUT_LOG_ENVIRONMENT}"
            )
        raw_home = Path(home)
        raw_log = Path(log)
        if not raw_home.is_absolute() or not raw_log.is_absolute():
            raise ValueError(f"{UNIT_IMMEDIATE} requires absolute isolated paths")
        home_path = raw_home.resolve()
        log_path = raw_log.resolve()
        try:
            log_path.relative_to(home_path)
        except ValueError as error:
            raise ValueError(
                f"{UNIT_IMMEDIATE} requires {INPUT_LOG_ENVIRONMENT} below HOME"
            ) from error
        return cls(sleeper, immediate=True)

    def pause(self, seconds: float) -> None:
        """Wait between streamed chunks unless an isolated unit test opted out."""
        if seconds < 0:
            raise ValueError("a fake-provider pause cannot be negative")
        if not self.immediate:
            self.sleeper(seconds)

    def hold_until_released(
        self,
        held: Path,
        release: Path,
        *,
        poll_seconds: float = 0.05,
    ) -> None:
        """Keep one VM stream interval open until its observer releases it.

        A loaded guest can leave several already-separated provider frames in
        the pipe before it schedules the consumer.  The VM's streaming proof
        uses this explicit fixture fence to keep completion out of that pipe
        until the first delta has reached the journal and the screen.  Unit
        doubles remain immediate and never publish or wait on the fence.

        The fence never lets itself go.  It once did after 45 seconds of real
        time, and a starved guest that took longer to draw the first chunk
        then found the answer already complete: the interval the check was
        there to observe had closed on its own.  Only the observer's release
        ends it; an observer that never releases it is a hang the harness's
        own deadline on the streamed turn reports, and the provider goes with
        its sandbox when the chat or the session does.
        """
        if poll_seconds <= 0:
            raise ValueError("a fake-provider stream fence needs a positive poll")
        if self.immediate:
            return

        # Create the release endpoint as the provider itself.  The graphical
        # harness can read through this process's /proc/<pid>/root, but guest
        # root is outside the provider's user mapping and cannot create a new
        # entry in its private /tmp.  The ordinary desktop user owns both this
        # process and the empty endpoint and can fill it through that path.
        release.unlink(missing_ok=True)
        release.write_bytes(b"")  # atomic-write: exempt an empty release endpoint the harness fills in place by design
        publish_whole(held, "held\n", encoding="utf-8")
        try:
            while release.stat().st_size == 0:
                self.sleeper(poll_seconds)
        finally:
            held.unlink(missing_ok=True)
            release.unlink(missing_ok=True)


TIMING = ProviderTiming.from_environment()


def _read_control(path: Path) -> dict | None:
    try:
        with path.open("rb") as source:
            data = source.read(4097)
    except FileNotFoundError:
        return None
    if len(data) > 4096:
        raise ValueError("a hosted stream control exceeded its bound")
    value = json.loads(data)
    if not isinstance(value, dict):
        raise ValueError("a hosted stream control is not an object")
    return value


def publish_whole(path: Path, data: str | bytes, encoding: str = "utf-8") -> None:
    """Replace `path` in one step, as scripts/atomic_file.py does for the
    repository; the doubles run where that module is not installed. A reader
    polling for the file sees the old one or the whole new one."""
    staged = path.with_name(f".{path.name}.{uuid.uuid4().hex}.partial")
    with open(staged, "xb") as stream:
        stream.write(data.encode(encoding) if isinstance(data, str) else data)
    os.replace(staged, path)


def _publish_control(path: Path, value: dict) -> None:
    publish_whole(path, json.dumps(value, separators=(",", ":")))


def _same_identity(value: object, expected: dict) -> bool:
    """Match the exact primitive fields, including their JSON value types."""
    return (
        isinstance(value, dict)
        and value.keys() == expected.keys()
        and all(
            type(value[field]) is type(wanted) and value[field] == wanted
            for field, wanted in expected.items()
        )
    )


@dataclass
class ProviderTurnControl:
    """An explicitly armed hosted turn; no timeout can release its boundaries.

    These files live in the disposable provider state the real agent sandbox
    binds. They contain fixture identities only, never messages or credentials.
    The owner publishes the request before sending the turn. Every receipt
    names the actual protocol request/thread/turn and this app-server instance,
    plus an unpredictable boundary nonce. A delayed release from any other
    turn, process, chat or observation cannot advance the provider.
    """

    directory: Path
    request: dict
    provider: str
    request_id: int
    thread: str
    turn_id: str
    sleeper: Callable[[float], None] = time.sleep
    next_boundary: int = 0
    last_command: str | None = None

    @classmethod
    def armed(
        cls,
        provider: str,
        request_id: int,
        thread: str,
        turn_number: int,
        *,
        environment: Mapping[str, str] | None = None,
        timing: ProviderTiming | None = None,
    ) -> "ProviderTurnControl | None":
        values = os.environ if environment is None else environment
        clock = TIMING if timing is None else timing
        # Installed VM doubles retain their own physical-stream fence.
        if not clock.immediate:
            return None
        branch = re.fullmatch(
            r"mutator/([0-9a-f]{32})/chat-[0-9]+",
            values.get("SEEDDESK_MUTATOR_BRANCH", ""),
        )
        if branch is None:
            return None
        chat = branch[1]
        directory = (
            Path(values.get("SEEDDESK_FAKE_OBSERVATIONS", str(Path(values["HOME"]) / ".codex"))) / "seeddesk-stream-holds"
            / chat / f"turn-{turn_number}"
        )
        request = _read_control(directory / "request.json")
        if request is None:
            return None
        if (
            set(request) != {"version", "owner", "chat", "turn"}
            or type(request["version"]) is not int
            or request["version"] != 1
            or request["chat"] != chat
            or type(request["turn"]) is not int
            or request["turn"] != turn_number
            or not isinstance(request["owner"], str)
            or re.fullmatch(r"[0-9a-f]{32}", request["owner"]) is None
        ):
            raise ValueError("invalid hosted stream allocation")
        if _read_control(directory / "cancelled.json") == {"owner": request["owner"]}:
            raise RuntimeError("the hosted stream owner cancelled its turn")
        return cls(
            directory, request, provider, request_id, thread,
            f"turn-{turn_number}", clock.sleeper,
        )

    def hold(self, boundary: str) -> None:
        if boundary != STREAM_BOUNDARIES[self.next_boundary]:
            raise ValueError("a hosted stream crossed its boundaries out of order")
        receipt = {
            **self.request,
            "provider": self.provider,
            "request_id": self.request_id,
            "thread": self.thread,
            "turn_id": self.turn_id,
            "boundary": boundary,
            "nonce": uuid.uuid4().hex,
        }
        _publish_control(self.directory / "held.json", receipt)
        while True:
            if (
                not _same_identity(_read_control(self.directory / "request.json"), self.request)
                or _read_control(self.directory / "cancelled.json")
                == {"owner": self.request["owner"]}
            ):
                raise RuntimeError("the hosted stream owner cancelled its turn")
            command = _read_control(self.directory / "command.json")
            if command is not None and command.get("id") != self.last_command:
                seen = command.get("id")
                self.last_command = seen
                accepted = (
                    set(command) == {"id", "operation", "receipt"}
                    and isinstance(seen, str)
                    and re.fullmatch(r"[0-9a-f]{32}", seen) is not None
                    and command["operation"] in ("observe", "release")
                    and _same_identity(command["receipt"], receipt)
                )
                _publish_control(self.directory / "reply.json", {
                    "id": seen,
                    "accepted": accepted,
                    "receipt": receipt,
                })
                if accepted and command["operation"] == "release":
                    self.next_boundary += 1
                    return
            # Polling transports explicit commands; elapsed time is never a
            # verdict, a release, or a helper lifetime.
            self.sleeper(0.01)


def pause(seconds: float) -> None:
    """Pause one installed double on its selected clock."""
    TIMING.pause(seconds)


# A copy of scripts/private_directories.py's helper: the doubles run where that module is not installed.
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
