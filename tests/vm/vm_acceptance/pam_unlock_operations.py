from .authentication_operations import _current
from .authentication_touch import submit_touchscreen_authentication
from .authentication_types import (
    AuthenticationCondition, AuthenticationInput, AuthenticationPhase, AuthenticationStep,
)
from .operation_executor import IncompleteOperation, KeyChord
from .ui_outcomes import ControlIntent, ControlPresent, ShellRef


def unlock_with_touchscreen(executor, *, deadline):
    with executor._composite(deadline) as chain:
        deadline = chain.deadline
        initial, _ = executor._authentication(deadline, chain)
        if initial.phase is AuthenticationPhase.INACTIVE:
            shell = ShellRef(initial.target.token, initial.target.session)
            executor._execute(KeyChord(shell, ("meta_l", "l")),
                ControlPresent(ControlIntent(shell, "overlay", "Lock screen")),
                deadline=deadline, ensure=False, requires=None, _reservation=chain)
            # Locking deliberately replaces the curtain scope. Acquire that
            # new owner once; no later reset or prompt may replace it.
            initial, _ = executor._authentication(deadline, chain)
        if initial.phase is AuthenticationPhase.INACTIVE:
            raise IncompleteOperation("the touchscreen fixture did not establish its lock curtain")
        target = initial.target
        sequence = initial.reset_sequence + 1
        reset = AuthenticationCondition(target, AuthenticationPhase.IDLE, sequence)
        executor._execute(AuthenticationInput(target, AuthenticationStep.RESET), reset,
            deadline=deadline, ensure=False, requires=_current(initial), _reservation=chain)
        waiting = AuthenticationCondition(target, AuthenticationPhase.PROMPT, sequence, masked=True)
        begun = executor._execute(AuthenticationInput(target, AuthenticationStep.BEGIN), waiting,
            deadline=deadline, ensure=False, requires=reset, _reservation=chain)
        if len(begun.evidence.authentications) != 1:
            raise IncompleteOperation("the touchscreen fixture did not retain one fresh masked prompt")
        prompt = begun.evidence.authentications[0]
        result = submit_touchscreen_authentication(executor, deadline=deadline, prompt=prompt, _reservation=chain)
        chain.evidence = result.evidence
