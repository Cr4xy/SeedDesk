"""Run staged commands in the owned interactive Bash using a producer startup barrier and single-use
claim; never declare success without a matching receipt or resubmit the business command after
incomplete delivery.
"""
from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass, replace
from enum import Enum
import re
import shlex
import uuid

from .causal_wait import await_condition
from .guest_publication import publish_copy, retire_copy
from .operation import Deadline, StaleObservation, operation_scope, suspend_operation
from .operation_executor import IncompleteOperation, Observed, SubmitLine
from .scenario_transport import AccessPurpose, check_transport, transport_access
from .terminal_command import CommandCompletion, ShellIdentity, command_source
from .ui_outcomes import (LINES_WITHOUT_EFFECT, AllOf, EvaluationStatus, NewApplication, ReceiverKind,
                          ReceiverObservation, ReceiverRef, ReceiverState, WindowRef, WindowState, evaluate)


class TerminalStartup(Enum):
    LOGIN_INITIALIZER = "SeedTerm login shell and queued initializer"
    DIRECT_BASH = "explicit terminal-command Bash rc file"


def startup_observer_source(nonce: str, directory: str,
                            kind: TerminalStartup = TerminalStartup.LOGIN_INITIALIZER) -> str:
    """Login profile runs before the initializer, so ignore a login shell's first prompt (even if an
    older hook mutates PATH) and detect readiness via PATH ending in the private dir; direct-command
    Bash uses its complete rc first prompt.
    """
    if re.fullmatch(r"[0-9a-f]{32}", nonce) is None:
        raise ValueError("terminal startup requires a fresh allocation nonce")
    if type(kind) is not TerminalStartup:
        raise TypeError("terminal startup must name its actual shell launch path")
    login = kind is TerminalStartup.LOGIN_INITIALIZER
    admission = ('[[ -n "${SEEDTERM_APPLICATION_COMMANDS-}" && '
                 '"$PATH" != "$SEEDTERM_APPLICATION_COMMANDS" && '
                 '"$PATH" != *:"$SEEDTERM_APPLICATION_COMMANDS" ]]') if login else "true"
    appended = '''                case "$PATH" in
                    "$SEEDTERM_APPLICATION_COMMANDS"|*:"$SEEDTERM_APPLICATION_COMMANDS") ;;
                    *) return "$saved_status" ;;
                esac
''' if login else ""
    name = "seeddesk_prompt_" + nonce
    return f'''if [[ "$BASHPID" == "$$" && $- == *i* && "${{TERM_PROGRAM-}}" == SeedTerm ]]; then
    # Only the initializer may append the private command directory. A
    # profile that already appended it cannot establish this startup transition.
    # The explicit direct-command rc file has no queued initializer instead.
    if {admission}; then
            {name}_count=0
            {name}_first={int(login)}
            {name}() {{
                local saved_status=$? stat fields
                [[ "$BASHPID" == "$$" ]] || return "$saved_status"
                if (( {name}_first )); then
                    {name}_first=0
                    return "$saved_status"
                fi
{appended}                IFS= read -r stat < /proc/$$/stat || return "$saved_status"
                read -r -a fields <<< "${{stat##*) }}"
                [[ "${{fields[4]}}" != 0 ]] || return "$saved_status"
                (( {name}_count += 1 ))
                printf '%s %s %s %s %s\\n' {shlex.quote(nonce)} "$$" "${{fields[19]}}" \\
                    "${{fields[4]}}" "${{{name}_count}}" > {shlex.quote(directory)}/"$PPID.new" || return "$saved_status"
                command mv -- {shlex.quote(directory)}/"$PPID.new" {shlex.quote(directory)}/"$PPID"
                return "$saved_status"
            }}
            # Bash converts a scalar to element zero and preserves every
            # existing indexed-array element when appending. A readonly or
            # associative hook refuses the observer rather than replacing it.
            if [[ ! "$(declare -p PROMPT_COMMAND 2>/dev/null)" =~ ^declare[[:space:]]+-[^[:space:]]*[Ar] ]]; then
                PROMPT_COMMAND+=({shlex.quote(name)})
            fi
    fi
fi
'''


@dataclass(frozen=True)
class PromptReceipt:
    shell: ShellIdentity
    ordinal: int

    @classmethod
    def parse(cls, text: str, nonce: str):
        fields = text.split()
        if len(fields) != 5 or not fields[-1].isdecimal():
            raise RuntimeError("terminal prompt has a malformed producer receipt")
        shell = ShellIdentity.receipt(" ".join(fields[:4]), nonce)
        if shell is None or int(fields[-1]) <= 0:
            raise RuntimeError("terminal prompt has the wrong allocation or process identity")
        return cls(shell, int(fields[-1]))


@dataclass
class _OwnedShell:
    nonce: str
    directory: str
    receipt: PromptReceipt
    kind: TerminalStartup
    profile_pending: bool


@dataclass(frozen=True)
class TerminalResult:

    terminal: WindowRef
    nonce: str
    completion: CommandCompletion
    prompt: PromptReceipt


_SUBMISSION_KEY = object()


class TerminalSubmission:
    """One fixture-owned command; completion never grants process authority."""

    __slots__ = ("__owner",)

    def __init__(self, owner, *, _key=None):
        if _key is not _SUBMISSION_KEY:
            raise TypeError("terminal submissions are issued by their retained shell owner")
        self.__owner = owner

    def await_started(self, *, deadline: Deadline) -> Observed:
        return self.__owner.await_started(self, deadline=deadline)

    def finish(self, *, deadline: Deadline) -> TerminalResult:
        return self.__owner.finish(self, deadline=deadline)

    def retire(self, *, deadline: Deadline) -> TerminalResult:
        """Join this issued command's result only under runner cleanup authority."""
        return self.__owner.retire_submission(self, deadline=deadline)


@dataclass
class _PendingCommand:
    terminal: WindowRef
    owned: _OwnedShell
    nonce: str
    directory: str
    baseline: PromptReceipt
    receiver: ReceiverRef
    started: Observed | None = None
    result: TerminalResult | None = None
    finishing: bool = False
    failed: bool = False


@dataclass(frozen=True)
class TerminalTransferRecord:
    """Attached producer evidence, without an old driver or case authority."""

    terminal: WindowRef
    nonce: str
    directory: str
    receipt: PromptReceipt
    kind: TerminalStartup
    profile_pending: bool


class TerminalLaunch:
    def __init__(self, owner, nonce, directory, kind):
        self.owner = owner
        self.nonce = nonce
        self.directory = directory
        self.kind = kind
        self.active = False
        self.attached = False
        self.retired = False
        self.install_attempted = False
        self.transferred = False

    @property
    def argv(self) -> tuple[str, ...]:
        self.owner._require_launch(self)
        if self.kind is not TerminalStartup.DIRECT_BASH:
            raise RuntimeError("only a live direct-command Bash allocation has startup argv")
        return ("/bin/bash", "--rcfile", self.directory + "/rc", "-i")

    def attach(self, terminal: WindowRef, *, deadline: Deadline) -> None:
        self.owner._require_launch(self)
        if self.attached:
            raise RuntimeError("terminal startup allocation was already attached")
        self.owner._attach(self, terminal, deadline)
        self.attached = True

    def retire(self, *, deadline: Deadline) -> None:
        self.owner.retire_launch(self, deadline=deadline)


class TerminalOperations:
    """Private fixture driver; ordinary scenarios have no command-string API."""

    def __init__(self, guest, executor, receivers):
        self.__guest = guest
        self.__executor = executor
        self.__receivers = receivers
        self.__token = guest.observation_authority.capture()
        self.__shells = {}
        self.__allocations = {}
        self.__borrowed = set()
        self.__submissions = {}
        self.__finished = set()

    @staticmethod
    def _key(terminal):
        if type(terminal) is not WindowRef or terminal.instance.application != "seedterm":
            raise TypeError("terminal submission requires its exact SeedTerm window")
        instance = terminal.instance
        return (instance.observation, instance.session, instance.launch_serial, instance.window,
                instance.process, instance.client_process)

    def _admit(self, *, cleanup=False):
        if cleanup:
            self.__token.check()
            self.__executor.ledger._admit()
        else:
            try:
                self.__token.check()
                self.__executor._admit()
            except BaseException as error:
                self.__executor.ledger._reject(error)
                raise

    def _require_launch(self, launch, *, cleanup=False):
        self._admit(cleanup=cleanup)
        if (type(launch) is not TerminalLaunch or launch.owner is not self
                or self.__allocations.get(launch.nonce) is not launch or launch.retired):
            raise StaleObservation("terminal startup allocation was retired or belongs to another owner")
        if not cleanup and not launch.active:
            raise RuntimeError("terminal startup allocation is incomplete or being retired")

    def allocate_launch(self, *, deadline: Deadline,
                        kind: TerminalStartup = TerminalStartup.LOGIN_INITIALIZER) -> TerminalLaunch:
        """Arm startup completely; leave no operation scope active on return."""
        self._admit()
        if type(kind) is not TerminalStartup:
            raise TypeError("terminal readiness requires its declared startup kind")
        nonce = uuid.uuid4().hex
        directory = f"/home/seedtest/.st{nonce}"
        launch = TerminalLaunch(self, nonce, directory, kind)
        if nonce in self.__allocations:
            raise RuntimeError("terminal startup allocation identity collided")
        # Register before even mkdir: every partially completed or lost-reply
        # acquisition belongs to this owner's later dependent-resource stage.
        self.__allocations[nonce] = launch
        try:
            with operation_scope(deadline, guest=self.__guest):
                self.__guest.ssh(f"mkdir -m 700 -- {shlex.quote(directory)}")
                self._stage(directory + "/observer", startup_observer_source(nonce, directory, kind))
                expected = directory + "/profile"
                # A complete immutable dispatcher is published only after both
                # sources exist. Other shells never interpret the Bash source.
                self._stage(expected, 'if [ "${TERM_PROGRAM-}" = SeedTerm ] && '
                            '[ -n "${BASH_VERSION-}" ]; then\n'
                            f'    . {shlex.quote(directory + "/observer")}\nfi\n')
                if kind is TerminalStartup.LOGIN_INITIALIZER:
                    launch.install_attempted = True  # the successful reply may be lost
                    profile = f"/etc/profile.d/seeddesk-terminal-{nonce}.sh"
                    self.__guest.ssh("sudo sh -c " + shlex.quote(publish_copy(expected, profile)))
                else:
                    self._stage(directory + "/rc", 'if test -r "$HOME/.bashrc"; then\n'
                                '    . "$HOME/.bashrc"\nfi\n'
                                f'. {shlex.quote(directory + "/observer")}\n')
            launch.active = True
            return launch
        except BaseException as failure:
            try:
                self.retire_launch(launch, deadline=Deadline.after(5))
            except BaseException as error:
                failure.add_note(f"terminal startup allocation cleanup also failed: {error}")
            raise

    def retire_launch(self, launch: TerminalLaunch, *, deadline: Deadline) -> None:
        """Remove only the global profile dispatcher (including interrupted installs); keep private
        nonce directories for the Guest lifetime because a live Bash may still source its rc and
        emit prompt receipts.
        """
        self._require_launch(launch, cleanup=True)
        launch.active = False
        with suspend_operation(), operation_scope(deadline.cap(5), guest=self.__guest), \
                transport_access(self.__guest, AccessPurpose.CLEANUP,
                                 owner=self.__executor.ledger):
            if launch.install_attempted:
                profile = f"/etc/profile.d/seeddesk-terminal-{launch.nonce}.sh"
                expected = launch.directory + "/profile"
                self.__guest.ssh("sudo sh -c " + shlex.quote(retire_copy(expected, profile)))
        launch.retired = True
        for shell in self.__shells.values():
            if shell.nonce == launch.nonce:
                shell.profile_pending = False
        del self.__allocations[launch.nonce]

    def retire_allocations(self, deadline: Deadline) -> None:
        self._admit(cleanup=True)
        failures = []
        if self.__submissions:
            # If input stops at STARTED with unfinished business work, fail and preserve the
            # obligation across caught errors or missing finish(); child custody belongs to its
            # separate process fixture, never this shell receipt.
            failure = IncompleteOperation("terminal commands ended without their completed prompt")
            self.__executor.ledger._reject(failure)
            failures.append(failure)
        for launch in tuple(self.__allocations.values()):
            if launch.nonce in self.__borrowed:
                continue
            try:
                self.retire_launch(launch, deadline=deadline)
            except BaseException as error:
                failures.append(error)
        if failures:
            error = RuntimeError("terminal startup allocations could not all be retired")
            for failure in failures:
                error.add_note(str(failure))
            raise error

    @contextmanager
    def launch_readiness(self, *, deadline: Deadline,
                         kind: TerminalStartup = TerminalStartup.LOGIN_INITIALIZER):
        launch = self.allocate_launch(deadline=deadline, kind=kind)
        failure = None
        try:
            yield launch
            if not launch.attached:
                raise RuntimeError("terminal launch ended without its owned startup receipt")
        except BaseException as error:
            failure = error
            raise
        finally:
            if not launch.retired and not launch.transferred:
                try:
                    launch.retire(deadline=Deadline.after(5))
                except BaseException as error:
                    if failure is None:
                        raise
                    failure.add_note(f"terminal startup profile cleanup also failed: {error}")

    def _prompt(self, terminal, nonce, directory):
        root = terminal.instance.client_process or terminal.instance.process
        if root is None:
            raise RuntimeError("the terminal has no retained process birth identity")
        text = self._read(f"{directory}/{root.pid}")
        return None if text is None else PromptReceipt.parse(text, nonce)

    def _attach(self, launch, terminal, deadline):
        key = self._key(terminal)
        if key in self.__shells:
            raise RuntimeError("the terminal already owns its startup allocation")
        identity = None

        def observe():
            nonlocal identity
            terminal.instance.check(self.__guest)
            receipt = self._prompt(terminal, launch.nonce, launch.directory)
            if receipt is None:
                return None
            if identity is not None and receipt.shell != identity:
                raise RuntimeError("terminal startup changed its shell process identity")
            identity = receipt.shell
            return receipt if self._owned_shell(terminal, receipt.shell) else None

        with operation_scope(deadline, guest=self.__guest):
            deadline.check("terminal startup observation")
            receipt = await_condition(observe, lambda value: value is not None,
                boundary="the terminal's post-initializer prompt", seconds=deadline.remaining)
        self.__shells[key] = _OwnedShell(launch.nonce, launch.directory, receipt,
                                       launch.kind, launch.install_attempted)

    def transfer_record(self, terminal):
        self._admit(cleanup=True)
        key = self._key(terminal)
        terminal.instance.check(self.__guest)
        shell = self.__shells.get(key)
        if shell is None or shell.nonce in self.__borrowed:
            raise StaleObservation("terminal transfer needs a local attached startup allocation")
        return self.custody_record(terminal)

    def custody_record(self, terminal):
        self._admit(cleanup=True)
        terminal.instance.check(self.__guest)
        self._no_pending(terminal)
        shell = self.__shells.get(self._key(terminal))
        if shell is None:
            raise StaleObservation("terminal custody has no attached producer")
        if shell.profile_pending:
            launch = self.__allocations.get(shell.nonce)
            if launch is None or not launch.attached or not launch.active or launch.retired:
                raise StaleObservation("terminal startup ownership is incomplete")
        return TerminalTransferRecord(terminal, shell.nonce, shell.directory,
                                      shell.receipt, shell.kind, shell.profile_pending)

    def detach_records(self, records):
        """Commit only validated records; no shell or profile is re-created."""
        self._admit(cleanup=True)
        if (len({record.nonce for record in records}) != len(records)
                or any(type(record) is not TerminalTransferRecord
                       or self.transfer_record(record.terminal) != record for record in records)):
            raise StaleObservation("terminal allocation changed before its atomic seal")
        for record in records:
            del self.__shells[self._key(record.terminal)]
            launch = self.__allocations.pop(record.nonce, None)
            if launch is not None:
                launch.transferred = True
                launch.active = False

    def bind_record(self, record, *, borrowed):
        self._admit(cleanup=True)
        if type(record) is not TerminalTransferRecord or type(borrowed) is not bool:
            raise TypeError("terminal binding needs a sealed record and explicit custody")
        record.terminal.instance.check(self.__guest)
        key = self._key(record.terminal)
        if record.terminal.instance.observation != self.__token:
            raise StaleObservation("terminal allocation belongs to another Guest epoch")
        if record.nonce in self.__finished:
            raise StaleObservation("the original terminal allocation has finished")
        current = self.__shells.get(key)
        if current is not None:
            if (current.nonce != record.nonce or current.directory != record.directory
                    or current.receipt.shell != record.receipt.shell
                    or current.receipt.ordinal < record.receipt.ordinal
                    or current.kind is not record.kind):
                raise StaleObservation("terminal binding would replace a different producer")
            if not borrowed:
                self.__borrowed.discard(record.nonce)
            return
        if record.nonce in self.__allocations:
            raise StaleObservation("terminal allocation already owns another shell")
        self.__shells[key] = _OwnedShell(record.nonce, record.directory, record.receipt,
                                       record.kind, record.profile_pending)
        if record.profile_pending:
            launch = TerminalLaunch(self, record.nonce, record.directory, record.kind)
            launch.active = launch.attached = launch.install_attempted = True
            self.__allocations[record.nonce] = launch
        if borrowed:
            self.__borrowed.add(record.nonce)

    def retire_record(self, record, deadline):
        """Retire only a due record's profile; its shell receipt remains data."""
        self.bind_record(record, borrowed=False)
        shell = self.__shells[self._key(record.terminal)]
        if shell.profile_pending:
            launch = self.__allocations.get(shell.nonce)
            if launch is None:
                raise StaleObservation("due terminal profile has no retained allocation")
            self.retire_launch(launch, deadline=deadline)

    def finish_record(self, record, deadline):
        if self.custody_record(record.terminal) != record:
            raise StaleObservation("terminal completion changed its retained custody")
        self.retire_record(record, deadline)
        retired = self.custody_record(record.terminal)
        if retired.profile_pending:
            raise RuntimeError("the original terminal profile remains unretired")
        self.__finished.add(record.nonce)
        del self.__shells[self._key(record.terminal)]
        self.__borrowed.discard(record.nonce)
        return retired

    def assert_restartable(self):
        self._admit()
        if self.__submissions:
            error = IncompleteOperation("a desktop restart cannot complete a pending terminal command")
            self.__executor.ledger._reject(error)
            raise error

    def _read(self, path: str) -> str | None:
        result = self.__guest.ssh("head -c 513 -- " + shlex.quote(path), check=False)
        if result.returncode != 0:
            return None
        if len(result.stdout.encode("utf-8")) > 512:
            raise RuntimeError("the terminal receiver exceeded its bounded receipt")
        return result.stdout

    def _stage(self, path: str, text: str) -> None:
        quoted = shlex.quote(path)
        self.__guest.ssh(f"test ! -e {quoted} && printf %s {shlex.quote(text)} > {quoted} && "  # atomic-write: exempt sourced by a line typed only after this ssh returned
                         f"chown seedtest:seedtest {quoted} && chmod 400 {quoted}")

    def _owned_shell(self, terminal: WindowRef, shell: ShellIdentity) -> bool:
        instance = terminal.instance
        instance.check(self.__guest)
        root = instance.client_process or instance.process
        if root is None:
            raise RuntimeError("the terminal has no retained process birth identity")
        # Verify the receipt's shell still belongs to that terminal process and
        # owns the foreground process group of its actual tty. Numeric PIDs
        # alone cannot authorize the subsequent sourced business command.
        script = f"""from pathlib import Path
def fields(pid):
    return Path(f'/proc/{{pid}}/stat').read_text().rsplit(')', 1)[1].split()
root = fields({root.pid})
assert int(root[19]) == {root.start_ticks} and root[0] not in ('Z', 'X', 'x')
current = fields({shell.pid})
assert int(current[19]) == {shell.start_ticks} and int(current[4]) == {shell.tty}
assert current[0] not in ('Z', 'X', 'x')
foreground = current[2] == current[5]
pid = {shell.pid}
seen = set()
for _ in range(128):
    if pid == {root.pid}:
        break
    assert pid > 1 and pid not in seen
    seen.add(pid)
    pid = int(fields(pid)[1])
else:
    raise RuntimeError('terminal shell ancestry exceeded its bound')
root = fields({root.pid})
assert int(root[19]) == {root.start_ticks} and root[0] not in ('Z', 'X', 'x')
current = fields({shell.pid})
assert int(current[19]) == {shell.start_ticks} and int(current[4]) == {shell.tty}
assert current[0] not in ('Z', 'X', 'x')
print('ready' if foreground and current[2] == current[5] else 'pending')
"""
        result = self.__guest.ssh("python3 -c " + shlex.quote(script))
        if result.stdout.strip() not in {"ready", "pending"}:
            raise RuntimeError("terminal foreground observation was malformed")
        return result.stdout.strip() == "ready"

    @staticmethod
    def _state(reference, phase, shell=None, **fields):
        value = {"phase": phase, "nonce": reference.nonce, **fields}
        if shell is not None:
            value.update(shell_pid=shell.pid, shell_start_ticks=shell.start_ticks, tty=shell.tty)
        return ReceiverObservation(reference, 0 if phase == "pending" else 1, value)

    def _no_pending(self, terminal):
        key = self._key(terminal)
        if any(self._key(state.terminal) == key for state in self.__submissions.values()):
            error = IncompleteOperation("the terminal still owns an unfinished command")
            self.__executor.ledger._reject(error)
            raise error

    def _pending(self, submission, *, cleanup=False):
        self._admit(cleanup=cleanup)
        state = self.__submissions.get(submission)
        if type(submission) is not TerminalSubmission or state is None:
            raise StaleObservation("terminal submission is foreign, completed or retired")
        state.terminal.instance.check(self.__guest)
        if state.failed or state.finishing:
            raise StaleObservation("the terminal submission already consumed its completion attempt")
        return state

    def _prepare(self, terminal, command, deadline):
        self._admit()
        self._no_pending(terminal)
        owned = self.__shells.get(self._key(terminal))
        if owned is None:
            raise RuntimeError("terminal input has no owned post-initializer readiness")
        terminal.instance.check(self.__guest)
        identity = owned.receipt.shell
        deadline.check("terminal foreground readiness")
        await_condition(lambda: self._owned_shell(terminal, identity), bool,
            boundary="the owned shell foreground", seconds=deadline.remaining)

        def current_prompt():
            prompt = self._prompt(terminal, owned.nonce, owned.directory)
            if prompt is None:
                return None
            if prompt.shell != identity or prompt.ordinal < owned.receipt.ordinal:
                raise RuntimeError("terminal prompt regressed or changed its retained shell")
            return prompt if self._owned_shell(terminal, identity) else None

        deadline.check("terminal command prompt baseline")
        baseline = await_condition(current_prompt, lambda value: value is not None,
            boundary="the current owned terminal prompt", seconds=deadline.remaining)
        nonce = uuid.uuid4().hex
        directory = f"/home/seedtest/.sd{nonce}"
        receiver = ReceiverRef("terminal", nonce, nonce, "bash-receipt-v2",
                               terminal.instance.observation, terminal, ReceiverKind.TERMINAL_COMMAND)
        submission = TerminalSubmission(self, _key=_SUBMISSION_KEY)
        state = _PendingCommand(terminal, owned, nonce, directory, baseline, receiver)
        # Register before staging or dispatch: a lost reply cannot erase the
        # one-use obligation or permit another body to use this shell.
        self.__submissions[submission] = state
        try:
            self.__guest.ssh(f"mkdir -m 700 -- {shlex.quote(directory)} && "
                             f"chown seedtest:seedtest {shlex.quote(directory)}")
            self._stage(directory + "/command", command_source(nonce, directory, identity, command,
                                                                prompt_nonce=owned.nonce))
        except BaseException as error:
            state.failed = True
            self.__executor.ledger._reject(error)
            raise
        return submission, state

    def _waiting(self, state):
        """Read prompt before checking for missing start receipt: a started command writes its
        receipt before any later prompt, so a later baseline-matching prompt without start receipt
        means the shell mis-consumed the line and needs retyping.
        """
        prompt = self._prompt(state.terminal, state.owned.nonce, state.owned.directory)
        lines = 0
        if prompt is not None:
            if prompt.shell != state.baseline.shell or prompt.ordinal < state.baseline.ordinal:
                raise RuntimeError("terminal prompt regressed or changed its retained shell")
            if prompt.ordinal > state.baseline.ordinal and self._read(state.directory + "/started") is None:
                lines = prompt.ordinal - state.baseline.ordinal
        return self._state(state.receiver, "pending", **({LINES_WITHOUT_EFFECT: lines} if lines else {}))

    def _completion(self, state):
        text = self._read(state.directory + "/completed")
        if text is None:
            return None
        identity = state.baseline.shell
        completion = CommandCompletion.parse(text, state.nonce, identity)
        if completion is None:
            raise RuntimeError("terminal completion has the wrong nonce or shell identity")
        if completion.prompt_ordinal < state.baseline.ordinal:
            raise RuntimeError("terminal completion precedes its observed prompt baseline")
        prompt = self._prompt(state.terminal, state.owned.nonce, state.owned.directory)
        if prompt is not None and (prompt.shell != identity or prompt.ordinal < state.baseline.ordinal):
            raise RuntimeError("terminal prompt regressed or changed its retained shell")
        if (prompt is None or prompt.ordinal <= completion.prompt_ordinal
                or not self._owned_shell(state.terminal, identity)):
            return None
        if prompt.ordinal != completion.prompt_ordinal + 1:
            raise RuntimeError("terminal completion skipped its exact resumed prompt")
        return TerminalResult(state.terminal, state.nonce, completion, prompt)

    def _finish(self, submission, state, result):
        state.result = result
        state.owned.receipt = result.prompt
        del self.__submissions[submission]

    def submit_pending(self, terminal: WindowRef, command: str, *, deadline: Deadline) -> TerminalSubmission:
        """Dispatch once and return on shell admission without asserting child init, input, or exit;
        process-launching callers must register the held process owner beforehand and admit/release
        that exact child before interacting.
        """
        with operation_scope(deadline, guest=self.__guest) as deadline:
            submission, state = self._prepare(terminal, command, deadline)
            state.receiver = replace(state.receiver, kind=ReceiverKind.TERMINAL_STARTED)

            def read_started(budget):
                text = self._read(state.directory + "/started")
                if text is None:
                    return self._waiting(state)
                if ShellIdentity.receipt(text, state.nonce) != state.baseline.shell:
                    raise RuntimeError("terminal startup has the wrong nonce or shell identity")
                return self._state(state.receiver, "started", state.baseline.shell)

            self.__receivers.register(state.receiver, read_started)
            try:
                state.started = self.__executor.perform(
                    SubmitLine(terminal, f". {state.directory}/command"),
                    ReceiverState(state.receiver, (("phase", "started"), ("nonce", state.nonce))),
                    deadline=deadline)
                return submission
            except BaseException:
                state.failed = True
                raise
            finally:
                self.__receivers.retire(state.receiver)

    def await_started(self, submission: TerminalSubmission, *, deadline: Deadline) -> Observed:
        state = self._pending(submission)
        deadline.check("accepting the original terminal command's admission")
        if state.started is None:
            raise IncompleteOperation("the terminal has no issued startup receipt")
        return state.started

    def retire_submission(self, submission: TerminalSubmission, *, deadline: Deadline) -> TerminalResult:
        """Consume existing receipts during cleanup without dispatching or accepting business work;
        the fixture retires its child first so cleanup can join the live Bash without mutating a
        failed operation ledger.
        """
        self._admit(cleanup=True)
        if check_transport(self.__guest) is not AccessPurpose.CLEANUP:
            error = IncompleteOperation("terminal result retirement requires the active cleanup grant")
            self.__executor.ledger._reject(error)
            raise error
        state = self._pending(submission, cleanup=True)
        if state.started is None:
            raise IncompleteOperation("terminal retirement has no issued startup receipt")
        state.finishing = True
        try:
            with operation_scope(deadline, guest=self.__guest) as deadline:
                deadline.check("retiring the original terminal command")
                # _completion verifies the nonce, original shell birth/TTY,
                # terminal-root ancestry and its exact next foreground prompt.
                # It performs no input and yields no current UI authority.
                result = await_condition(lambda: self._completion(state), lambda value: value is not None,
                    boundary="the retired command's original status and prompt", seconds=deadline.remaining)
            self._finish(submission, state, result)
            return result
        except BaseException as error:
            state.failed = True
            self.__executor.ledger._reject(error)
            raise

    def finish(self, submission: TerminalSubmission, *, deadline: Deadline) -> TerminalResult:
        """Consume one completion attempt; every actual shell status is data."""
        state = self._pending(submission)
        state.finishing = True
        identity = self.__executor._begin()
        try:
            with transport_access(self.__guest, AccessPurpose.OBSERVATION,
                                  owner=self.__executor.ledger), \
                    operation_scope(deadline, guest=self.__guest) as deadline:
                deadline.check("terminal command completion")
                target = WindowState(state.terminal, mapped=True)

                def observe():
                    # Split completion has no second physical operation to
                    # validate its canonical session/window for it. Use the
                    # same complete provider and closed identity evaluator.
                    current = evaluate(target, self.__executor._observe(deadline, (target,)))
                    if current.status is EvaluationStatus.INVALID:
                        raise StaleObservation("terminal completion lost its canonical window identity")
                    if current.status is not EvaluationStatus.SATISFIED:
                        return None
                    return self._completion(state)

                result = await_condition(observe, lambda value: value is not None,
                    boundary="the command's atomic status and resumed prompt", seconds=deadline.remaining)
            self.__executor.ledger._complete(identity)
            self._finish(submission, state, result)
            return result
        except BaseException as error:
            state.failed = True
            self.__executor.ledger._fail(identity, error)
            raise

    def submit(self, terminal: WindowRef, command: str, marker: str, *, deadline: Deadline,
               launch: NewApplication | None = None) -> Observed:
        self._admit()
        if launch is not None and type(launch) is not NewApplication:
            raise TypeError("terminal launch completion requires a closed native application expectation")
        with operation_scope(deadline, guest=self.__guest) as deadline:
            if self.__guest.ssh("test -e " + shlex.quote(marker), check=False).returncode == 0:
                raise ValueError("terminal business evidence must be absent before submission")
            submission, state = self._prepare(terminal, command, deadline)
            completed = None

            def read_completed(budget):
                nonlocal completed
                result = self._completion(state)
                if result is None:
                    return self._waiting(state)
                if result.completion.status != 0:
                    raise RuntimeError(f"terminal command completed with shell status {result.completion.status}")
                present = self.__guest.ssh("test -e " + shlex.quote(marker), check=False).returncode == 0
                if present:
                    completed = result
                return self._state(state.receiver, "completed", state.baseline.shell,
                                   status=result.completion.status, business_present=present)

            self.__receivers.register(state.receiver, read_completed)
            try:
                outcome = ReceiverState(state.receiver, (("phase", "completed"), ("nonce", state.nonce),
                                                         ("status", 0), ("business_present", True)))
                # Preserve the original single executor dispatch baseline for
                # native launch acquisition. A split started observation must
                # not re-arm a new launch selector after the process appeared.
                if launch is not None:
                    outcome = AllOf((outcome, launch))
                result = self.__executor.perform(
                    SubmitLine(terminal, f". {state.directory}/command"), outcome, deadline=deadline)
                assert completed is not None
                self._finish(submission, state, completed)
                return result
            except BaseException:
                state.failed = True
                raise
            finally:
                self.__receivers.retire(state.receiver)
