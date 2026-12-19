"""Private authentication via the fixture account's owned credential: scenarios may request unlock
but never obtain credentials, send secret text, or pick auth steps. Admission does not reserve
physical input, so matching accepted completion is still required.
"""
from __future__ import annotations

from .authentication_types import (
    AuthenticationCondition, AuthenticationInput, AuthenticationPhase,
    AuthenticationResult, AuthenticationStep, _CredentialLease,
)
from .operation_executor import IncompleteOperation
from .ui_outcomes import evaluate


def _current(value):
    return AuthenticationCondition(value.target, value.phase, value.reset_sequence,
                                   value.attempt, value.prompt, value.masked)


class AuthenticationOperations:
    def __init__(self, executor):
        self.__executor = executor

    def ensure_unlocked(self, *, deadline) -> None:
        executor = self.__executor
        with executor._composite(deadline) as chain:
            deadline = chain.deadline
            initial, observed = executor._authentication(deadline, chain)
            if initial.phase is AuthenticationPhase.INACTIVE:
                checked = executor._evaluation(evaluate(_current(initial), observed))
                chain.evidence = checked.evidence
            else:
                target = initial.target
                sequence = initial.reset_sequence + 1
                reset = AuthenticationCondition(target, AuthenticationPhase.IDLE, sequence)
                executor._execute(AuthenticationInput(target, AuthenticationStep.RESET), reset,
                    deadline=deadline, ensure=False, requires=_current(initial), _reservation=chain)
                waiting = AuthenticationCondition(target, AuthenticationPhase.PROMPT, sequence, masked=True)
                begun = executor._execute(AuthenticationInput(target, AuthenticationStep.BEGIN), waiting,
                    deadline=deadline, ensure=False, requires=reset, _reservation=chain)
                if len(begun.evidence.authentications) != 1:
                    raise IncompleteOperation("authentication did not retain its exact masked prompt")
                prompt = begun.evidence.authentications[0]
                if prompt.attempt is None or prompt.prompt is None or prompt.masked is not True:
                    raise IncompleteOperation("authentication did not produce a masked input question")
                completed = AuthenticationCondition(target, AuthenticationPhase.INACTIVE, sequence,
                    prompt.attempt, prompt.prompt, result=AuthenticationResult.ACCEPTED)
                # The immutable action and evidence never carry this text.
                # This credential belongs only to the provisioned fixture.
                from .guest_recipes import selected_guest_recipe

                credential = _CredentialLease(target, executor.ledger, selected_guest_recipe().password)
                try:
                    result = executor._execute(
                        AuthenticationInput(target, AuthenticationStep.SUBMIT, credential), completed,
                        deadline=deadline, ensure=False, requires=_current(prompt), _reservation=chain)
                finally:
                    credential._retire()
                chain.evidence = result.evidence
