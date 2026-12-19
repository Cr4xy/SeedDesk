from __future__ import annotations
from .core import require
from .journal import journal_event_count, wait_for_guest_path, wait_for_journal
from .operation import operation_scope
from .terminal import type_terminal_command
from .visual_constants import SEEDTERM_APPLICATION_ID, SEEDTERM_PROCESS_PATTERN
from .full_protocols_fixtures import ProtocolExperiment, ProtocolStep
from .experiment_binding import ExperimentBinding


def bind_protocol_terminal_experiments(guest, backend):
    def launch_terminal(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            terminal_log = guest.ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat"
            ).stdout
            terminal_mappings = journal_event_count(
                terminal_log, "application_mapped", application_id=SEEDTERM_APPLICATION_ID)
            backend.launch_original_terminal(
                deadline=bound, started_before=journal_event_count(
                    terminal_log, "application_process_started"))
            terminal_log, terminal_mapped = wait_for_journal(
                guest,
                terminal_log,
                lambda log: journal_event_count(
                    log, "application_mapped", application_id=SEEDTERM_APPLICATION_ID)
                > terminal_mappings,
                bound.remaining,
            )
            require(
                terminal_mapped,
                "the desktop menu did not map SeedTerm",
                "inspect the retained compositor and terminal logs",
                "journalctl -t seeddesk -o cat",
            )
            require(
                guest.ssh(
                    f"pgrep -U seedtest -f '{SEEDTERM_PROCESS_PATTERN}'", check=False
                ).returncode
                == 0,
                "SeedTerm is not running as the invoking desktop user",
                "inspect the account credential drop and session bus holder launch pipeline",
                "ps -U seedtest -u seedtest -o pid,user,args",
            )
            backend.store_terminal_log(terminal_log)
            return terminal_mapped

    def type_into_terminal(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            guest.ssh("rm -f /home/seedtest/seeddeskinput")
            type_terminal_command(guest, "touch seeddeskinput")
            wait_for_guest_path(
                guest, "/home/seedtest/seeddeskinput", present=True, seconds=bound.remaining)
            typed = guest.work / "terminal-after-typing.ppm"
            guest.hmp(f"screendump {typed}")
            require(
                guest.ssh("test -e /home/seedtest/seeddeskinput", check=False).returncode == 0,
                "keystrokes sent to the focused terminal did not execute the shell command",
                "inspect keyboard focus, protocol forwarding, and the retained terminal screenshot",
                "test -e /home/seedtest/seeddeskinput && journalctl -t seeddesk -o cat",
            )
            return typed

    return {
        ProtocolExperiment.LAUNCH_TERMINAL: ExperimentBinding(ProtocolStep, launch_terminal),
        ProtocolExperiment.TYPE_INTO_TERMINAL: ExperimentBinding(ProtocolStep, type_into_terminal),
        ProtocolExperiment.SPAWNER_CREDENTIALS: ExperimentBinding(ProtocolStep, lambda parameters, *, deadline: backend.verify_spawner(deadline=deadline)),
        ProtocolExperiment.SUDO_X11_GUARD: ExperimentBinding(ProtocolStep, lambda parameters, *, deadline: backend.verify_sudo_x11_and_guard(deadline=deadline)),
    }
