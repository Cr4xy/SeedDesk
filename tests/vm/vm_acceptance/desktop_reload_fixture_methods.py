from __future__ import annotations
from .configuration import HOST_DESKTOP_STOP_MESSAGE
from .core import require
from .installed_login_scope import InstalledLoginScope
from .installed_invocation import capture_installed_invocation
from .operation import operation_scope
from .ui_outcomes import WindowRef
from .visual_constants import TRUSTED_CONTROLLER_PATH

class DesktopReloadFixtureBackend:

    def bind_terminal(self, terminal: WindowRef, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            if type(terminal) is not WindowRef:
                raise TypeError("the focused desktop requires its retained terminal window")
            terminal.instance.check(self._guest)
            record = self._bridge.terminal_custody_record(terminal)
            if record.terminal != terminal:
                raise RuntimeError("the borrowed shell record belongs to another terminal")
            self.scratch["terminal"] = terminal

    def stop_session(self, *, deadline):
        self._token.check()
        if self._stop_dispatched or self._login_scope is not None:
            raise RuntimeError("the original desktop stop cannot be replayed")
        terminal = self.scratch.get("terminal")
        if terminal is None:
            raise RuntimeError("desktop stop requires its retained original terminal")
        business = deadline.cap(deadline.remaining * 3 / 4, dilate=False)
        with operation_scope(business, guest=self._guest):
            invocation = capture_installed_invocation(self._guest, deadline=business)
            if invocation.run != terminal.instance.session:
                raise RuntimeError("desktop stop no longer names the original borrowed session")
            self._login_scope = InstalledLoginScope(self._guest, invocation, lifetime=deadline)
        failure = None
        try:
            self._login_scope.start(deadline=business)
            self._stop_dispatched = True
            with operation_scope(business, guest=self._guest):
                stopped = self._guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop", check=False)
                require(stopped.returncode == 0 and HOST_DESKTOP_STOP_MESSAGE in stopped.stdout,
                        "the focused desktop layer could not stop its session cleanly",
                        "inspect controller stop and generation shutdown",
                        f"sudo {TRUSTED_CONTROLLER_PATH} stop")
            self._login_scope.await_retired(deadline=business)
            self._session_started = False
        except BaseException as error:
            failure = error
            raise
        finally:
            try:
                self._login_scope.retire(deadline=deadline)
            except BaseException as error:
                if failure is None:
                    raise
                failure.add_note("desktop stop observer retirement also failed: " + str(error))
