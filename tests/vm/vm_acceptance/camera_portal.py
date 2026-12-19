"""Approved real guest PW/WP Camera boundary; policy lives in HeadlessSession."""
from __future__ import annotations

from .operation_executor import Press, ScenarioContext
from .ui_outcomes import ReceiverState, ResourceIdentity


def camera_portal_phase(context: ScenarioContext) -> None:
    # These dilated operation bounds catch deadlocks; they judge no timing.
    context.fixtures.prepare(deadline=context.deadline(150))
    deadline = context.deadline(300)
    client = context.fixtures.launch_client(deadline=deadline)
    context.observations.wait(ReceiverState(client.receiver, (("phase", "picker"),), fresh=False),
                              deadline=deadline)
    consent = context.fixtures.consent(client, deadline=deadline)
    context.ui.perform(Press(consent.deny),
        ReceiverState(client.receiver, (("phase", "denied"),), fresh=False), deadline=deadline)
    context.fixtures.request_again(client, deadline=deadline)
    context.observations.wait(ReceiverState(client.receiver, (("phase", "picker"),), fresh=False),
                              deadline=deadline)
    consent = context.fixtures.consent(client, deadline=deadline)
    context.ui.perform(Press(consent.allow),
        ReceiverState(client.receiver, (("phase", "streaming"),), fresh=False), deadline=deadline)
    context.fixtures.verify_frame(client, deadline=deadline)
    context.fixtures.verify_plate(client, deadline=deadline)
    stop = context.fixtures.stop_control(client, deadline=deadline)
    context.ui.perform(Press(stop.control),
        ReceiverState(client.receiver, (("phase", "closed"),), fresh=False), deadline=deadline,
        requires=ResourceIdentity(stop.row, stop.key))
    context.fixtures.verify_closure(client, deadline=deadline)
