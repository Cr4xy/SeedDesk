"""Physical reload-and-VT steps kept outside the ordinary surface; each returns only on observed
outcome (journal, VT, cursor, terminal marker, or stream) and polls via sleep_for on a typed delay
lane, never a bare sleep.
"""
from dataclasses import dataclass

from .configuration import HOST_DESKTOP_SWITCH_KEY, HOST_DESKTOP_TTY, HOST_DESKTOP_VT
from .core import require
from .full_reload_fixtures import (
    BeginRemoteInput, BeginScreencast, CommitReload, ExternalVtRoundTrip, LeaveAndResumeVt, PositionPointer,
    RejectReload, ReloadPhase, ReloadVtExperiment, RejectTarget, TypeReloadMarker, VtRoundTrip,
)
from .journal import wait_for_journal
from .keyboard import press_key, switch_display_vt
from .operation import operation_scope
from .portals import grant_portal_picker, portal_picker_grant_lit
from .pointer import (
    absolute_axis, absolute_pointer_position, aim_pointer_at, desktop_point,
    guest_pointer_space, place_pointer_absolutely,
)
from .session_devices import verify_sound_render_access_while_inactive
from .screenshots import probe_inactive_pointer_then_reactivate
from .scheduling import DelayLane, sleep_for
from .visual import cursor_tip, ppm_image, settle_frame



@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def _await_active_vt(guest, deadline, target):
    while deadline.remaining > 0:
        if guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == target:
            return
        sleep_for(min(0.25, deadline.remaining), lane=DelayLane.OBSERVATION, deadline=deadline)


def draw_resumed_pointer(guest, name, deadline):
    # Preserve the previous helper's ten-second stall guard while removing
    # its second mutation after an uncertain first result.
    with operation_scope(deadline.cap(10), guest=guest) as bound:
        resumed = guest.work / (name + "-vt-resumed.ppm")
        guest.hmp(f"screendump {resumed}")
        outputs, bounds = guest_pointer_space(guest)
        _, _, width, height = outputs[0]["snapshot"]
        held = absolute_pointer_position(guest)
        left, top, extent_x, extent_y = bounds
        selected = None
        for pixel in ((width // 3, height - 60), (width * 2 // 3, height - 60),
                      (width // 2, height - 60)):
            target = desktop_point(outputs, 0, pixel)
            axes = (absolute_axis(target[0] - left, extent_x),
                    absolute_axis(target[1] - top, extent_y))
            area = (pixel[0] - 3, pixel[1] - 3, pixel[0] + 3, pixel[1] + 3)
            if axes != held and cursor_tip(resumed, area) is None:
                selected = target, pixel, area
                break
        if selected is None:
            raise RuntimeError("no distinct absolute pointer report can be selected")
        target, pixel, area = selected
        # No elapsed-time fallback or second dispatch: this report either reaches
        # its addressed cursor outcome or the original operation deadline fails.
        place_pointer_absolutely(guest, target, bounds, settle=0, clock=bound.clock)
        return settle_frame(
            guest, name + "-vt-fresh-frame",
            lambda frame: cursor_tip(frame, area) == pixel,
            deadline_seconds=bound.remaining)


def bind_reload_vt_experiments(guest, backend):
    def commit_reload(parameters, *, deadline):
        backend.require_session(parameters.session)
        if type(parameters.phase) is not ReloadPhase:
            raise TypeError("a reload commit names its declared generation phase")
        with operation_scope(deadline, guest=guest) as bound:
            attempt = backend.begin_reload(parameters.phase)
            # Physical transport is issued once. Its acknowledgment is not
            # the result: the original broker must complete this exact
            # canonical candidate from the retained worker.
            press_key(guest, "meta_l-w")
            log, observed = wait_for_journal(
                guest, attempt.before, lambda text: attempt.outcome(text) is not None,
                bound.remaining, clock=bound.clock)
            backend.require_original_broker()
            outcome = attempt.outcome(log)
            require(
                observed and outcome is not None,
                "Super+W did not commit the staged desktop generation",
                "inspect the exact canonical candidate's transaction",
                "journalctl -t seeddesk -o cat")
            require(
                outcome[0] == "activated",
                f"the broker gave up the reload Super+W started: {outcome[1]}",
                "inspect candidate handshake and migration diagnostics",
                "journalctl -t seeddesk -o cat")

    def reject_reload(parameters, *, deadline):
        backend.require_session(parameters.session)
        if type(parameters.target) is not RejectTarget:
            raise TypeError("a rejected reload names its declared tampered artifact")
        with operation_scope(deadline, guest=guest) as bound:
            attempt = backend.begin_reload(ReloadPhase.CANONICAL)
            press_key(guest, "meta_l-w")
            log, observed = wait_for_journal(
                guest, attempt.before, lambda text: attempt.outcome(text) is not None,
                bound.remaining, clock=bound.clock)
            backend.require_original_broker()
            outcome = attempt.outcome(log)
            require(
                observed and outcome is not None and outcome[0] == "rejected",
                "a mutated content-addressed application bundle was not rejected",
                "inspect the exact worker's completed canonical refusal",
                "journalctl -t seeddesk -o cat")

    def type_reload_marker(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest) as bound:
            backend.submit_terminal_marker(deadline=bound)

    def begin_remote_input(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest):
            uid = guest.ssh("id -u seedtest").stdout.strip()
            backend.begin_remote_input(uid, backend.terminal_bus(), lifetime_seconds=parameters.lifetime_seconds, deadline=deadline)
            # A click on Allow answers this exact input-only consent surface,
            # made once the card has settled and shows Allow lit. Wait for the
            # native endpoint before chvt, with no further physical input.
            card = settle_frame(guest, "remote-input-consent", portal_picker_grant_lit,
                                deadline_seconds=deadline.remaining)
            grant_portal_picker(guest, card)
            backend.remote_input_authorized(deadline=deadline)

    def begin_screencast(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest):
            # Register ownership before startup, then approve the picker through
            # this experiment's physical-input grant.
            uid = guest.ssh("id -u seedtest").stdout.strip()
            bus = backend.terminal_bus()
            backend.begin_screencast(uid, bus)

    def position_pointer(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest) as bound:
            width, height, _ = ppm_image(parameters.reference)
            outputs, bounds = guest_pointer_space(guest)
            target = (width // 3, height - 60)
            area = (target[0] - 10, target[1] - 10, target[0] + 10, target[1] + 10)
            # Keep the complete arrow on bare desktop. A cursor clipped at the
            # screen edge cannot identify its hotspot, and a whole screen crop
            # also reads the bar's changing warning badge as pointer motion.
            aim_pointer_at(guest, desktop_point(outputs, 0, target), bounds)
            active = settle_frame(
                guest, "active-pointer",
                lambda frame: cursor_tip(frame, area) is not None,
                deadline_seconds=bound.remaining)
            tip = cursor_tip(active, area)
            require(
                tip is not None,
                "the pointer was not drawn below the terminal before the VT round trip",
                "inspect the retained active-pointer screenshot and VM pointer delivery",
                f"open {active}")
            backend.record_active_pointer(tip, area)

    def await_resume(journal, log, bound):
        result, completed = wait_for_journal(
            guest, log, journal.resumed, bound.remaining, clock=bound.clock)
        backend.require_original_broker()
        if completed:
            _await_active_vt(guest, bound, "tty9")
        return (completed and journal.resumed(result)
                and guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty9")

    def leave_and_resume_vt(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest) as bound:
            journal = backend.begin_vt(require_quiesced=True)
            # The original broker must acknowledge libinput suspension before
            # the separate evdev reader witnesses the inactive packet.
            switch_display_vt(guest, HOST_DESKTOP_SWITCH_KEY)
            _await_active_vt(guest, bound, HOST_DESKTOP_TTY)
            log, paused = wait_for_journal(
                guest, journal.before, journal.paused,
                bound.remaining, clock=bound.clock)
            backend.require_original_broker()
            require(
                paused and journal.paused(log)
                and guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == HOST_DESKTOP_TTY,
                "the original compositor did not acknowledge pausing on the host VT",
                "wait for libseat to suspend SeedDesk's input devices before the inactive probe",
                "journalctl -t seeddesk -o cat")
            probe_inactive_pointer_then_reactivate(
                guest, 100, -70, deadline=bound, logind_session=backend.logind_session(),
                input_identity=backend.input_identity())
            require(
                await_resume(journal, log, bound),
                "the compositor did not acknowledge reactivating SeedDesk's exact session",
                "wait for libseat's completed input and graphics activation before reading the pointer",
                "journalctl -t seeddesk -o cat")
            tip, area = backend.active_pointer()
            resumed = settle_frame(
                guest, "resumed",
                lambda candidate: cursor_tip(candidate, area) == tip,
                deadline_seconds=bound.remaining)
            require(
                cursor_tip(resumed, area) == tip,
                "pointer input was consumed while SeedDesk was inactive",
                "inspect libinput pause/resume ordering and the retained cursor positions",
                "journalctl -t seeddesk")
            backend.complete_vt(journal)

    def external_vt_roundtrip(parameters, *, deadline):
        backend.require_session(parameters.session)
        if type(parameters.kind) is not VtRoundTrip:
            raise TypeError("a VT round trip names its declared kind")
        with operation_scope(deadline, guest=guest) as bound:
            journal = backend.begin_vt(require_quiesced=False)
            if parameters.kind is VtRoundTrip.EXTERNAL:
                guest.ssh(f"sudo chvt {HOST_DESKTOP_VT}")
                _await_active_vt(guest, bound, HOST_DESKTOP_TTY)
                log, paused = wait_for_journal(
                    guest, journal.before, journal.paused,
                    bound.remaining, clock=bound.clock)
                backend.require_original_broker()
                require(
                    paused and journal.paused(log)
                    and guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == HOST_DESKTOP_TTY,
                    "the original compositor did not acknowledge the external VT departure",
                    "observe libseat suspension while the foreign VT is active",
                    "journalctl -t seeddesk -o cat")
                backend.remote_input_closed(after_return=False, deadline=deadline)
                # An unused VT removes this UID's uaccess ACL, so a fresh
                # open here proves the lasting group route rather than a
                # same-account parallel desktop's active-session ACL.
                guest.ssh("sudo chvt 8")
                _await_active_vt(guest, bound, "tty8")
                verify_sound_render_access_while_inactive(guest)
                guest.ssh("sudo chvt 9")
            else:
                switched = guest.ssh(
                    f"sudo sh -c 'trap \"chvt 9\" EXIT; chvt {HOST_DESKTOP_VT}; "
                    f"grep -qx {HOST_DESKTOP_TTY} /sys/class/tty/tty0/active || exit 41; "
                    "echo observed-host-vt'",
                    check=False)
                require(
                    switched.returncode == 0 and switched.stdout.strip() == "observed-host-vt",
                    "the rapid VT experiment did not witness the foreign VT",
                    "require positive kernel departure before the return trap runs",
                    "cat /sys/class/tty/tty0/active")
            require(
                await_resume(journal, journal.before, bound),
                "the compositor did not complete the external VT round trip",
                "require a fresh ordered pause and reactivation from the original broker",
                "journalctl -t seeddesk -o cat")
            if parameters.kind is VtRoundTrip.EXTERNAL:
                backend.remote_input_closed(after_return=True, deadline=deadline)
            draw_resumed_pointer(guest, parameters.kind.value, bound)
            backend.complete_vt(journal)

    return {
        ReloadVtExperiment.COMMIT_RELOAD: ExperimentBinding(CommitReload, commit_reload),
        ReloadVtExperiment.REJECT_RELOAD: ExperimentBinding(RejectReload, reject_reload),
        ReloadVtExperiment.TYPE_RELOAD_MARKER: ExperimentBinding(TypeReloadMarker, type_reload_marker),
        ReloadVtExperiment.BEGIN_REMOTE_INPUT: ExperimentBinding(BeginRemoteInput, begin_remote_input),
        ReloadVtExperiment.BEGIN_SCREENCAST: ExperimentBinding(BeginScreencast, begin_screencast),
        ReloadVtExperiment.POSITION_POINTER: ExperimentBinding(PositionPointer, position_pointer),
        ReloadVtExperiment.LEAVE_AND_RESUME_VT: ExperimentBinding(LeaveAndResumeVt, leave_and_resume_vt),
        ReloadVtExperiment.EXTERNAL_VT_ROUNDTRIP: ExperimentBinding(ExternalVtRoundTrip, external_vt_roundtrip),
    }
