from __future__ import annotations
import json
import shlex
from .core import require
from .application_focus import focus_owned_window
from .journal import journal_snapshot, wait_for_journal
from .keyboard import press_key
from .operation import operation_scope
import atomic_file

class ProtocolSceneFixtureBackend:

    def fixed_network_component(self, *, deadline):
        from .network_service_fixture import PROGRAM
        with operation_scope(deadline, guest=self._guest) as bound:
            terminal = self.original_terminal(deadline=bound)
            process = terminal.instance.process
            if process is None:
                raise RuntimeError("terminal fixture has no native process")
            if self._network_observer is not None:
                raise RuntimeError("the network accounting observer is already open")
            # Background network recorder requests no counter reads until an active observer (Task
            # Manager) opens; acquire the GUI via the native tracker before waiting so failed
            # startup stays under independent cleanup.
            self._network_observer = self._bridge.menu_entry(
                "Task Manager", "task-manager", True, deadline=bound)
            log, _ = wait_for_journal(self._guest, journal_snapshot(self._guest, synchronized=False),
                                      lambda log: "fixed_network_accounting_ready" in log, bound.remaining)
            require("fixed_network_accounting_ready" in log,
                    "broker never selected the installed fixed network counters",
                    "repair the packaged seeddesk-network service",
                    "journalctl -u seeddesk-network.service")
            with process.checked(self._guest):
                result = self._guest.ssh("python3 -I -B -c " + shlex.quote(PROGRAM) + " " + str(process.pid))
            evidence = json.loads(result.stdout)
            atomic_file.write_text(self._guest.work / "fixed-network-component.json",
                                   json.dumps(evidence, indent=2))
            print("Installed fixed network counter mode: " + evidence["mode"], flush=True)

    def focus_network_terminal(self, *, deadline):
        with operation_scope(deadline, guest=self._guest) as bound:
            terminal = self.original_terminal(deadline=bound)
            focus_owned_window(self._guest, terminal.instance, deadline=bound)

    def close_network_observer(self, *, deadline):
        observer = self._network_observer
        if observer is None:
            return
        with operation_scope(deadline, guest=self._guest) as bound:
            self._bridge.require_native(observer, bound)
            focus_owned_window(self._guest, observer, deadline=bound)
            press_key(self._guest, "alt-f4")
            self._bridge.await_native_exit(observer, bound)
            self._network_observer = None
