from __future__ import annotations
from . import account_locations as locations
import json
import shlex
import uuid
from .application_operations import ApplicationObserver, ProcessIdentity, new_journal_lines
from .causal_wait import await_condition
from .core import require
from .desktop_process import desktop_worker_pid
from .interactive import semantic_ui_inventory
from .journal import journal_event_count, journal_snapshot, wait_for_journal
from .keyboard import press_key
from .launch import generation_application_arguments, sibling_generation_artifact
from .operation import StaleObservation, operation_scope
from .owned_process import OwnedProcessSource, launch_source
from .portals import (
    await_portal_client, arm_screencast_marker, await_screencast_marker,
    begin_approved_screencast, close_portal_session, process_bus_address,
    read_portal_client_state,
)
from .portal_stream import OwnedScreencast, StreamIdentity
from .reload_observation import (
    Activation, ApplicationExit, canonical_refused, explorer_filter, process_identity,
)
from .process_retirement import process_retired
from .ui_outcomes import WindowRef
from .terminal_bus_lifetime import verify_a_descendant_keeps_the_focused_terminals_bus
from .visual import settle_frame
from .visual_constants import POLKIT_PANEL_DRAWN, SEEDTERM_APPLICATION_ID
from .session_logout import verify_log_out_ends_only_the_seeddesk_session
from .xwayland import running_xwayland_servers, xwayland_servers_started_since
from .focused_desktop_fixtures import (
    POLKIT_TEST_ACTION, FocusedDesktopExperiment, LogOut, Reload, TerminalBusLifetime,
    WaitingTerminalExit,
)
from .configuration import copy_installed_executable
from .experiment_binding import ExperimentBinding
from .desktop_services_experiments import polkit_prompt_drawn


def bind_desktop_reload_experiments(guest, backend):
    def reload(parameters, *, deadline):
        desktop_uid = parameters.desktop_uid
        terminal_bus = parameters.terminal_bus
        with operation_scope(deadline, guest=guest) as bound:
            # The runner binds terminal-ready's original issued
            # continuity record before this case; rediscovery grants no shell
            # submission authority and cannot substitute another terminal.
            terminal_ref = backend.scratch.get("terminal")
            if type(terminal_ref) is not WindowRef:
                raise RuntimeError("reload requires the retained original terminal continuity")
            terminal = terminal_ref.instance
            bridge = backend._bridge
            applications = ApplicationObserver(guest)
            if applications.refresh(terminal, bound) is None or terminal.client_process is None:
                raise RuntimeError("the original terminal lost its canonical client")
            with terminal.client_scope(guest):
                if process_bus_address(guest, terminal.client_process.pid) != terminal_bus:
                    raise RuntimeError("the retained terminal belongs to another private bus")
            capture_owner = OwnedScreencast(guest, terminal_ref, desktop_uid)
            backend.scratch["screencast_owner"] = capture_owner
            capture, stream = begin_approved_screencast(
                guest,
                desktop_uid,
                terminal_bus,
                source_types=1,
                owner=capture_owner,
                bridge=bridge,
                name="desktop-focused-reload",
            )
            stream_identity = StreamIdentity.parse(stream)

            broker_pid = int(
                guest.ssh(
                    "/opt/seeddesk/account-session show -p MainPID --value"
                ).stdout.strip()
            )
            desktop_pid = desktop_worker_pid(guest, broker_pid)
            broker = process_identity(guest, broker_pid)
            desktop = process_identity(guest, desktop_pid)
            normal_applications = generation_application_arguments(
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids
            )
            normal_catalog = sibling_generation_artifact(
                "/opt/seeddesk/seeddesk-desktop", "app-catalog"
            )
            before_reload = journal_snapshot(guest)

            # Appended ELF bytes create a distinct content address; the identity
            # stamped inside the worker is what it reports during its handshake.
            guest.ssh(
                copy_installed_executable(
                    "/opt/seeddesk/seeddesk-desktop", "/tmp/seeddesk-desktop-focused-preview") + "; "
                "printf seeddesk-desktop-focused-preview >> "  # atomic-write: exempt read by the later publish-preview, after this command returned
                "/tmp/seeddesk-desktop-focused-preview"
            )
            published = guest.ssh(
                "/opt/seeddesk/seeddeskctl publish-preview "
                "--desktop /tmp/seeddesk-desktop-focused-preview "
                "--renderer /opt/seeddesk/seeddesk-renderer "
                f"{normal_applications} "
                f'--expected-build-id "$({normal_catalog} --seeddesk-build-id)"'
            )
            candidate_id = json.loads(published.stdout)["candidate_id"]

            # Update the standing keyboard keymap/repeat on reload instead of removing/re-adding the
            # seat keyboard, which drops lingering key-repeat timers inside calloop's borrow and
            # aborts.
            def focused(instance):
                current = applications.refresh(instance, bound)
                if current is None or current.process is None or current.client_process is None:
                    raise RuntimeError("the original reload probe lost its canonical client")
                with current.process_scope(guest), current.client_scope(guest):
                    return current.focused

            def launch_probe(application, chord):
                watch = bridge.native_launch(application, bound)
                watch.dispatching()
                press_key(guest, chord)
                instance = bridge.await_keyboard_on_arrival(
                    WindowRef(watch.await_instance(deadline=bound, require_window=True)), bound)
                if instance.client_process is None or instance.process is None:
                    raise RuntimeError("the acquired reload probe omitted its process births")
                return instance

            file_explorer = launch_probe("file-explorer", "meta_l-e")
            # The actual application's complete filter value is its key callback
            # receipt. Evdev acknowledgement and a sleeping host cannot supply it.
            def filter_value():
                if not focused(file_explorer):
                    raise RuntimeError("the reload-probe File Explorer lost focus")
                return explorer_filter(file_explorer,
                    semantic_ui_inventory(guest, within_seconds=bound.remaining))

            await_condition(filter_value, lambda value: value == "",
                boundary="the original File Explorer's empty filter", seconds=bound.remaining)
            press_key(guest, "a")
            await_condition(filter_value, lambda value: value == "a",
                boundary="the original File Explorer consuming its repeatable key",
                seconds=bound.remaining)

            # SeedTerm keeps a different, timer-free keyboard repeat strategy.
            # Preserve that actual application beside the calloop-backed client.
            seedterm = launch_probe("seedterm", "meta_l-q")

            activated = guest.ssh(
                "/opt/seeddesk/seeddeskctl activate-bundle "
                f"--candidate-id {candidate_id}"
            )
            activation = Activation.parse(json.loads(activated.stdout), candidate_id)
            after_reload, reloaded = wait_for_journal(
                guest, before_reload,
                lambda log: activation.committed(before_reload, log, desktop) is not None,
                bound.remaining,
            )
            if not reloaded:
                raise RuntimeError("the exact controller activation has no committed worker result")
            replacement_pid = activation.committed(before_reload, after_reload, desktop)
            replacement = process_identity(guest, replacement_pid)
            await_condition(lambda: process_retired(guest, desktop), bool,
                boundary="the original desktop worker being reaped", seconds=bound.remaining)
            with replacement.checked(guest):
                executable = guest.ssh(f"sudo readlink /proc/{replacement.pid}/exe").stdout.strip()
                if (not executable.startswith(
                        (f"{locations.resolve('GENERATION_SNAPSHOTS_DIRECTORY')}/{candidate_id}-"))
                        or not executable.endswith("/seeddesk-desktop")):
                    raise RuntimeError("the activated worker is outside its exact candidate snapshot")
            broker.require_current(guest)
            if int(guest.ssh("/opt/seeddesk/account-session show -p MainPID --value").stdout.strip()) != broker.pid:
                raise RuntimeError("desktop activation replaced the installed broker")
            for client in (terminal, file_explorer, seedterm):
                current = applications.refresh(client, bound)
                if current is None:
                    raise RuntimeError("desktop activation lost an original application window")
                with current.process_scope(guest), current.client_scope(guest):
                    pass

            # Exact successful broker waits and exact birth disappearance are
            # independent of unmapping. A different same-app exit cannot pass.
            def close_probe(client):
                await_condition(lambda: focused(client), bool,
                    boundary="the original reload probe receiving close input", seconds=bound.remaining)
                before = journal_snapshot(guest)
                result = ApplicationExit(client, before)
                press_key(guest, "alt-f4")
                _, closed = wait_for_journal(guest, before, result.normal_exit, bound.remaining)
                if not closed:
                    raise RuntimeError("the original reload probe has no normal terminal result")
                await_condition(lambda: applications.refresh(client, bound) is None
                    and process_retired(guest, client.process)
                    and process_retired(guest, client.client_process), bool,
                    boundary="the normally closed original client and launch being reaped",
                    seconds=bound.remaining)
                bridge.await_native_exit(client, bound)

            close_probe(seedterm)
            close_probe(file_explorer)

            def newly_captured():
                await_condition(lambda: focused(terminal), bool,
                    boundary="the original terminal receiving the post-reload marker", seconds=bound.remaining)
                marker = arm_screencast_marker(guest, capture, deadline=bound)
                completed = capture["state"] + ".painted-" + marker.token
                bridge.submit_terminal(terminal_ref,
                    marker.terminal_command() + "\n: > " + shlex.quote(completed), completed, deadline=bound)
                value = await_screencast_marker(guest, capture, marker, deadline=bound)
                require(value["marker_match"]["authentication_pixels"] < POLKIT_PANEL_DRAWN,
                    "the newly produced capture contains the trusted authentication panel",
                    "omit trusted authentication UI from the application capture scene",
                    f"cat {capture['state']}")
                return value

            after_reload_stream = newly_captured()
            require(
                StreamIdentity.parse(after_reload_stream) == stream_identity,
                "desktop reload did not migrate the exact approved portal stream",
                "migrate generation state without replacing broker-owned capture resources",
                f"cat {capture['state']}; journalctl -t seeddesk -o cat",
            )

            # A different staged candidate gets corrupted after publication. The
            # broker must reject it without disturbing the active worker or its state.
            guest.ssh(
                copy_installed_executable(
                    "/opt/seeddesk/seeddesk-desktop", "/tmp/seeddesk-desktop-focused-invalid") + "; "
                "printf seeddesk-desktop-focused-invalid >> "  # atomic-write: exempt staged by the seeddeskctl stage that runs after it in this command
                "/tmp/seeddesk-desktop-focused-invalid; "
                "/opt/seeddesk/seeddeskctl stage "
                "--desktop /tmp/seeddesk-desktop-focused-invalid "
                "--renderer /opt/seeddesk/seeddesk-renderer "
                f"{normal_applications}"
            )
            invalid_id = guest.ssh(
                locations.expand("cat @CANONICAL_GENERATION_PATH@")
            ).stdout.strip()
            invalid_desktop = (
                (f"{locations.resolve('GENERATION_CATALOG_DIRECTORY')}/{invalid_id}/seeddesk-desktop")
            )
            guest.ssh(
                f"chmod u+w {invalid_desktop}; "
                f"dd if=/bin/false of={invalid_desktop} status=none"
            )
            # Keep a real PAM prompt on screen while PipeWire captures another frame to verify
            # rendered capture privacy; headless `reload_services` covers prompt withdrawal and
            # credential disposal.
            shell = bridge.terminal_custody_record(terminal_ref).receipt.shell
            call_nonce = uuid.uuid4().hex
            call_path = f"/run/user/{desktop_uid}/seeddesk-reload-call-{call_nonce}"
            call_owner = OwnedProcessSource(guest, terminal, call_nonce,
                                          call_path + ".owner", call_path + ".release")
            # This is the original shell's $$, pinned before submission. The
            # held child becomes that same foreground pkcheck after admission;
            # no retry, replacement caller or shell wrapper can complete it.
            call_source = launch_source(("/usr/bin/pkcheck", "--action-id", POLKIT_TEST_ACTION,
                "--process", str(shell.pid), "--allow-user-interaction"), call_nonce,
                call_owner.owner_path, call_owner.release_path, seconds=bound.remaining)
            guest.ssh("sudo -u seedtest sh -c " + shlex.quote(
                "umask 077; printf %s " + shlex.quote(call_source) + " > " + shlex.quote(call_path + ".py")))
            backend.scratch["reload_call_owner"] = call_owner
            pending = bridge.submit_terminal_pending(terminal_ref,
                "python3 " + shlex.quote(call_path + ".py"), deadline=bound)
            pending.await_started(deadline=bound)
            caller = call_owner.await_owner(bound)
            if (caller.parent_pid, caller.parent_start_ticks) != (shell.pid, shell.start_ticks):
                raise RuntimeError("the reload PolicyKit call belongs to another shell")
            call_owner.release(bound)

            def live_prompt_drawn(frame):
                if call_owner.exited(bound):
                    result = pending.finish(deadline=bound)
                    raise RuntimeError(
                        "the original reload PolicyKit call exited with status "
                        f"{result.completion.status} before its prompt was drawn")
                return polkit_prompt_drawn(frame)

            reload_prompt = settle_frame(guest, "desktop-polkit-before-rejected-reload",
                live_prompt_drawn, deadline_seconds=bound.remaining)
            require(
                polkit_prompt_drawn(reload_prompt),
                "the replacement generation did not restore the session-wide PolicyKit agent",
                "register the replacement agent only after activation and keep applications standing",
                f"open {reload_prompt}; journalctl -t seeddesk -o cat",
            )
            capture_before_prompt = read_portal_client_state(guest, capture)
            capture_during_prompt = await_portal_client(
                guest,
                capture,
                lambda value: value.get("phase") == "streaming"
                and int(value.get("inspected_frames", 0))
                > int(capture_before_prompt.get("inspected_frames", 0)),
                "an approved stream with the authentication prompt withheld",
            )
            require(
                int(capture_during_prompt.get("max_authentication_pixels", 0))
                < POLKIT_PANEL_DRAWN,
                "the trusted authentication prompt entered an application-requested capture",
                "omit authentication UI from the application capture scene while routing its input exclusively",
                f"cat {capture['state']}; open {reload_prompt}",
            )
            before_refusal = journal_snapshot(guest)
            press_key(guest, "meta_l-w")
            _, rejected = wait_for_journal(
                guest,
                before_refusal,
                lambda log: canonical_refused(before_refusal, log, replacement),
                bound.remaining,
            )
            require(
                rejected,
                "an invalid desktop candidate displaced the active generation",
                "commit a candidate only after handshake and migration validation",
                "journalctl -t seeddesk -o cat",
            )
            broker.require_current(guest)
            replacement.require_current(guest)
            terminal.client_process.require_current(guest)
            completed_call = pending.finish(deadline=bound)
            require(
                type(completed_call.completion.status) is int
                and 1 <= completed_call.completion.status <= 255,
                "a PolicyKit conversation survived or succeeded across a rejected desktop reload",
                "withdraw generation-owned service calls at the start and failure of every reload attempt",
                "journalctl -t seeddesk -o cat",
            )
            await_condition(lambda: process_retired(guest, ProcessIdentity(caller.pid, caller.start_ticks)), bool,
                boundary="the original PolicyKit caller being reaped", seconds=bound.remaining)
            after_rejection_stream = newly_captured()
            require(
                StreamIdentity.parse(after_rejection_stream) == stream_identity,
                "a rejected desktop candidate disturbed the active portal stream",
                "leave active generation state untouched until a candidate commits",
                f"cat {capture['state']}; journalctl -t seeddesk -o cat",
            )
            close_portal_session(guest, capture)
            capture_owner.normal_exit(bridge, deadline=bound)

    def terminal_bus_lifetime(parameters, *, deadline):
        terminal = parameters.terminal
        if type(terminal) is not WindowRef or backend.scratch.get("terminal") != terminal:
            raise StaleObservation("the lifetime check requires the original bound terminal")
        record = backend._bridge.terminal_custody_record(terminal)
        if record.terminal != terminal:
            raise StaleObservation("the terminal lifetime custody changed before the check")
        with operation_scope(deadline, guest=guest):
            journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            verify_a_descendant_keeps_the_focused_terminals_bus(
                guest,
                journal,
                shell_pid=str(record.receipt.shell.pid),
            )

    def waiting_terminal_exit(parameters, *, deadline):
        # Wait up to the full experiment deadline for clean terminal exit (0 failure/crash, retired
        # X server/launch); broker journal records can lag tens of seconds on a busy host, so only a
        # hang may fail early.
        with operation_scope(deadline, guest=guest) as bound:
            bridge = backend._bridge
            applications = ApplicationObserver(guest)
            servers_before = running_xwayland_servers(guest)
            watch = bridge.native_launch(SEEDTERM_APPLICATION_ID, bound)
            watch.dispatching()
            press_key(guest, "meta_l-q")
            # Alt+F4 below goes to the window holding the keyboard.
            terminal = bridge.await_keyboard_on_arrival(
                WindowRef(watch.await_instance(deadline=bound, require_window=True)), bound)
            if terminal.client_process is None or terminal.process is None:
                raise RuntimeError("the waiting terminal's launch omitted its process births")
            before = journal_snapshot(guest)
            result = ApplicationExit(terminal, before)
            press_key(guest, "alt-f4")
            after, closed = wait_for_journal(guest, before, result.normal_exit, bound.remaining)
            if not closed:
                raise RuntimeError("closing the waiting terminal's window produced no result for its launch")
            closing = new_journal_lines(before, after)
            if journal_event_count(closing, "application_crash_capsule_started",
                                   application_id=SEEDTERM_APPLICATION_ID):
                raise RuntimeError("closing the waiting terminal's window was reported as an application crash")
            if not journal_event_count(closing, "application_unmapped", application_id=SEEDTERM_APPLICATION_ID):
                raise RuntimeError("the waiting terminal exited without its window being unmapped")
            await_condition(lambda: applications.refresh(terminal, bound) is None
                and process_retired(guest, terminal.process)
                and process_retired(guest, terminal.client_process), bool,
                boundary="the closed terminal and its launch being reaped", seconds=bound.remaining)
            await_condition(lambda: not xwayland_servers_started_since(guest, servers_before), bool,
                boundary="the closed terminal's X server retiring", seconds=bound.remaining)
            # The case logs out next; its lease retirement cannot ask a broker
            # that has ended, so settle this launch while the proof is local.
            bridge.finish_native(terminal, bound)

    def log_out(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            verify_log_out_ends_only_the_seeddesk_session(guest)

    return {
        FocusedDesktopExperiment.RELOAD: ExperimentBinding(Reload, reload),
        FocusedDesktopExperiment.TERMINAL_BUS_LIFETIME: ExperimentBinding(TerminalBusLifetime, terminal_bus_lifetime),
        FocusedDesktopExperiment.WAITING_TERMINAL_EXIT: ExperimentBinding(WaitingTerminalExit, waiting_terminal_exit),
        FocusedDesktopExperiment.LOG_OUT: ExperimentBinding(LogOut, log_out),
    }
