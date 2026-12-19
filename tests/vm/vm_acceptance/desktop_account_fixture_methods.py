from __future__ import annotations

class DesktopAccountFixtureBackend:

    def account_broker_launch(self, *, deadline):
        from .account_broker_owner import AccountBrokerOwner
        self._token.check()
        owner = self.scratch.get("account_broker_owner") or AccountBrokerOwner(self._guest, self._bridge, self._executor)
        self.scratch["account_broker_owner"] = owner
        owner.launch(deadline=deadline)

    def account_install(self, *, deadline):
        from .account_install_owner import AccountInstallOwner
        self._token.check()
        owner = AccountInstallOwner(self._guest, self._bridge)
        self.scratch["account_install_owner"] = owner
        owner.run(deadline=deadline)

    def account_broker_integrity(self, *, deadline):
        self.scratch["account_broker_owner"].integrity(deadline=deadline)

    def display_manager_account_launch(self, *, deadline):
        from .display_manager_owner import DisplayManagerOwner
        self._token.check()
        owner = DisplayManagerOwner(self._guest, self._bridge, self._executor)
        self.scratch["account_broker_owner"] = owner
        owner.launch(deadline=deadline)

    def account_background_reload(self, *, deadline):
        self.scratch["account_broker_owner"].background_reload(deadline=deadline)

    def account_second_broker_refused(self, *, deadline):
        self.scratch["account_broker_owner"].second_broker_refused(deadline=deadline)

    def account_private_bus(self, *, deadline):
        self.scratch["account_broker_owner"].private_bus(deadline=deadline)

    def account_kept_restart(self, locked, *, deadline):
        self.scratch["account_broker_owner"].kept_restart(locked, deadline=deadline)
        if terminal := self.scratch.pop("terminal", None):
            self._bridge.finish_native_terminal(terminal, deadline)

    def account_broker_failure(self, watchdog, *, deadline):
        self.scratch["account_broker_owner"].failure(watchdog, deadline=deadline)

    def account_sigterm_recovery(self, *, deadline):
        self.scratch["account_broker_owner"].failure(False, deadline=deadline, sigterm=True)

    def account_holder_death(self, *, deadline):
        self.scratch["account_broker_owner"].holder_death(deadline=deadline)
        if terminal := self.scratch.pop("terminal", None):
            self._bridge.finish_native_terminal(terminal, deadline)

    def account_closing_login(self, *, deadline):
        self.scratch["account_broker_owner"].closing_login(deadline=deadline)

    def account_broker_logout(self, *, deadline):
        self.scratch["account_broker_owner"].logout(deadline=deadline)
        if terminal := self.scratch.pop("terminal", None):
            self._bridge.finish_native_terminal(terminal, deadline)
