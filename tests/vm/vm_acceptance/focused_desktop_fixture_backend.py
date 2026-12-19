"""
Runner-owned desktop fixtures with fresh custody per case; the run owns the shared session.
Only an explicit terminal continuity token crosses into reload/cleanup; retained children retire
independently.
"""
from __future__ import annotations
from .desktop_reload_fixture_methods import DesktopReloadFixtureBackend
from .desktop_account_fixture_methods import DesktopAccountFixtureBackend

from .application_operations import ProcessIdentity
from .causal_wait import await_condition
from .core import require
from .desktop_apps import verify_the_desktop_application_environment
from .desktop_shell_input_experiments import require_a_drawn_shell_bar
from .fixture_backend import (
    GuestFixtureBackend, capture_failure_diagnostics, raise_cleanup_failures, run_cleanup_steps
)
from .launch import launch_command
from .operation import operation_scope
from .portals import retain_media_diagnostics
from .process_retirement import process_retired
from .visual import settle_frame
from .focused_desktop_fixtures import POLKIT_POLICY_PATH, POLKIT_TEST_ACTION

import shlex
import atomic_file


class GuestFocusedDesktopFixtures(DesktopAccountFixtureBackend, DesktopReloadFixtureBackend, GuestFixtureBackend):

    def __init__(self, guest, bridge, observations, executor, receivers):
        self._init_backend(guest, bridge, observations, executor, receivers)
        self._session_started = False
        self._physical_input_owners = []
        self._login_scope = None
        self._stop_dispatched = False
        # Reload holds its cross-step state here; each case receives a fresh
        # backend, so this never crosses a case boundary.
        self.scratch = {}


    def install_test_polkit_policy(self, *, deadline):
        self._token.check()
        # not downloaded: the polkit document type's public identifier, a name.
        policy = f"""<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE policyconfig PUBLIC
 \"-//freedesktop//DTD PolicyKit Policy Configuration 1.0//EN\"
 \"http://www.freedesktop.org/standards/PolicyKit/1/policyconfig.dtd\">
<policyconfig>
  <vendor>SeedDesk VM acceptance</vendor>
  <action id=\"{POLKIT_TEST_ACTION}\">
    <description>Change protected SeedDesk test settings</description>
    <message>Change protected SeedDesk test settings</message>
    <defaults>
      <allow_any>auth_self</allow_any>
      <allow_inactive>auth_self</allow_inactive>
      <allow_active>auth_self</allow_active>
    </defaults>
  </action>
</policyconfig>
"""
        with operation_scope(deadline, guest=self._guest):
            installed_policy = self._guest.ssh(
                f"printf %s {shlex.quote(policy)} | sudo tee {POLKIT_POLICY_PATH} >/dev/null; "
                "sudo systemctl restart polkit.service; "
                f"pkaction --verbose --action-id {POLKIT_TEST_ACTION}",
                check=False,
            )
            require(
                installed_policy.returncode == 0
                and POLKIT_TEST_ACTION in installed_policy.stdout,
                "the focused desktop layer could not install its authentication-only polkit action",
                "load the bounded test policy before starting the desktop session",
                f"pkaction --verbose --action-id {POLKIT_TEST_ACTION}; systemctl status polkit.service",
            )

    def launch_desktop_session(self, *, deadline):
        """Start the one desktop session the four ordered cases share, on VT9."""
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            launched = self._guest.ssh(
                launch_command(
                    "/opt/seeddesk/seeddeskctl",
                    "/opt/seeddesk/seeddesk",
                    "/opt/seeddesk/seeddesk-desktop",
                    self._guest.application_ids,
                )
            )
            require(
                "Account SeedDesk runs requested build" in launched.stdout,
                "the focused desktop layer's launch did not report readiness",
                "inspect the retained guest journal",
                "journalctl -t seeddesk -o cat",
            )
            require(
                self._guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty9",
                "the focused desktop layer did not activate VT9",
                "inspect service and VT logs",
                "cat /sys/class/tty/tty0/active",
            )
            self._session_started = True
            self._bridge.session_restarted()

    def shell_is_drawn(self, *, deadline):
        self._token.check()
        require_a_drawn_shell_bar(self._guest, "desktop-session-ready", deadline=deadline)



    def desktop_uid(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            return self._guest.ssh("id -u seedtest").stdout.strip()

    def terminal_bus_address(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            values = self.terminal_environment(deadline=deadline)
            address = values.get("DBUS_SESSION_BUS_ADDRESS", "")
            if not address.startswith("unix:path=/run/user/"):
                raise RuntimeError("the original terminal has no private session bus")
            return address

    def terminal_environment(self, *, deadline):
        self._token.check()
        terminal = self.scratch["terminal"]
        with operation_scope(deadline, guest=self._guest), \
                terminal.instance.client_scope(self._guest) as process:
            environment = self._guest.ssh(
                f"cat /proc/{process.pid}/environ"
            ).stdout
        return dict(item.split("=", 1) for item in environment.split("\0") if "=" in item)

    def verify_application_environment(self, desktop_uid, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            values = self.terminal_environment(deadline=deadline)
            verify_the_desktop_application_environment(
                self._guest, desktop_uid, environment_values=values
            )



    def capture_failure(self, error, *, deadline):
        self._token.check()
        def capture_journal(diagnostics):
            journal = self._guest.ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat", check=False).stdout
            atomic_file.write_text(self._guest.work / "focused-desktop-failure-journal.txt", journal[-65536:])
            diagnostics["journal"] = "focused-desktop-failure-journal.txt"
            diagnostics["media"] = retain_media_diagnostics(
                self._guest, "focused-desktop-failure-media.txt", threads=True)
        capture_failure_diagnostics(
            self._guest, error, deadline,
            diagnostics_file="focused-desktop-diagnostics.json",
            frame_prefix="focused-desktop-failure-before-cleanup",
            capture_frame=settle_frame,
            extra_steps=(("focused desktop journal unavailable", capture_journal),),
        )



    def retire_dependents(self, *, deadline):
        """
        Retire case-owned children while preserving the borrowed session.
        Input custody survives stale observations, and each owner gets an independent cleanup share
        even if another fails.
        """
        owners = [("input", owner) for owner in reversed(self._physical_input_owners)]
        if self._login_scope is not None:
            owners.append(("login-scope", self._login_scope))
        owners.extend((name, self.scratch[name])
                      for name in ("reload_call_owner", "screencast_owner", "account_broker_owner", "account_install_owner") if name in self.scratch)
        def retire_one(name, owner, bound):
            if name in {"input", "login-scope", "account_broker_owner", "account_install_owner"}:
                owner.retire(deadline=bound)
                return
            self._token.check()
            with operation_scope(bound, guest=self._guest):
                if name == "screencast_owner":
                    owner.retire(deadline=bound)
                else:
                    owner.terminate(bound)
                    child = owner.process_owner
                    await_condition(lambda: process_retired(self._guest,
                        ProcessIdentity(child.pid, child.start_ticks)), bool,
                        boundary="the original PolicyKit child being reaped during cleanup",
                        seconds=bound.remaining)
        failures = run_cleanup_steps(
            [(name, lambda bound, n=name, o=owner: retire_one(n, o, bound)) for name, owner in owners],
            deadline,
            catch=BaseException,
            label_note=lambda name, _err: "retiring focused-desktop owner " + name,
        )
        raise_cleanup_failures(
            failures,
            note_format=lambda failure: str(failure) + ": " + "; ".join(getattr(failure, "__notes__", ())),
        )

    def restore_resources(self, *, deadline):
        """No per-case restoration: the shared session is owned by the ordered
        lifecycle (cleanup stops it) and by the runner's guest teardown."""
        self._check_not_retired("the focused-desktop fixture was already retired")
        self._token.check()
        deadline.check("retiring the focused-desktop fixture")
        if "account_broker_owner" in self.scratch:
            self.scratch["account_broker_owner"].restore(deadline=deadline)
        if "account_install_owner" in self.scratch:
            self.scratch["account_install_owner"].restore(deadline=deadline)
        self._retired = True
