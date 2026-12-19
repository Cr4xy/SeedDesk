from __future__ import annotations

from dataclasses import dataclass, replace
import json
from pathlib import Path
import uuid

from . import account_settings_probe as probe
from . import account_locations as locations
from .account_settings_fixtures import AccountSettingsExperiment, AccountSettingsFiles, ChangeAccountPassword
from .experiment_binding import ExperimentBinding
from .fixture_backend import (
    GuestFixtureBackend, await_value, equal_json as _account_same, raise_cleanup_failures, retire_owners,
    run_probe_once
)
from .interactive import semantic_ui_inventory
from .keyboard import type_text
from .visual import await_window_drawn_unshaded
from .operation import StaleObservation, operation_scope
from .operation_executor import Press
from .resource_identity import decode_resource
from .ui_outcomes import (AllOf, ControlFlags, ControlRef, ModalState, ReceiverObservation,
                          ReceiverRef, ReceiverState, ResourceIdentity, WindowRef, _scope_value,
                          Observation)
import atomic_file


def _new_account_probe(*args, **kwargs):
    from .guest_probe_process import GuestProbeProcess
    return GuestProbeProcess(*args, **kwargs)


def profile(value, uid):
    if (type(value) is not dict or set(value) != {"Uid", "UserName", "RealName", "IconFile"}
            or type(value["Uid"]) is not int or value["Uid"] != uid or uid <= 0
            or value["UserName"] != "seedtest"
            or any(type(value[key]) is not str for key in ("UserName", "RealName", "IconFile"))):
        raise RuntimeError("Account evidence does not name the disposable own account")
    return value


def password_answer(text):
    """Recognize complete English questions; other live tails need more output."""
    question = text.strip().lower()
    if question in ("current password:", "(current) unix password:", "current unix password:"):
        return "current", probe.OLD_PASSWORD
    if question in ("new password:", "new unix password:"):
        return "new", probe.NEW_PASSWORD
    if question in ("retype new password:", "retype new unix password:"):
        return "confirm", probe.NEW_PASSWORD
    return None


def _account_authorization(value, process):
    if (type(value) is not dict or set(value) != {"decision", "subjects", "pid", "start_ticks"}
            or type(value["pid"]) is not int or value["pid"] != process.pid
            or type(value["start_ticks"]) is not int or value["start_ticks"] != process.start_ticks
            or value["decision"] not in {"allowed", "denied", "mixed", "challenge"}
            or type(value["subjects"]) is not list or not value["subjects"]
            or any(type(name) is not str or not name.startswith(":") for name in value["subjects"])
            or len(set(value["subjects"])) != len(value["subjects"])):
        raise RuntimeError("PolicyKit evidence omitted the exact Settings system-bus subjects")
    return value["decision"]


@dataclass(frozen=True)
class PasswordQuestion:
    work: str
    resource: object
    text: str
    submit: ControlRef


class GuestAccountSettingsFixtures(GuestFixtureBackend):
    def __init__(self, guest, bridge, observations, executor, receivers):
        self._init_backend(guest, bridge, observations, executor, receivers, with_observer=True)
        self._allocation = uuid.uuid4().hex
        self._source = locations.expand(Path(probe.__file__).read_text())
        self._armed = self._prepared = self._denial_armed = self._password_armed = False
        self._restoration_attempted = False
        self._windows = []
        self._picture_chooser = None
        self._picture_diagnostic = None
        self._probe_owners = []
        self._original = self._accepted = self._uid = None
        self._denial_baseline = None
        self._events = []

    def _evidence(self):
        atomic_file.write_text(self._guest.work / "account-settings-witness.json",
            json.dumps(dict(allocation=self._allocation, events=self._events), indent=2) + "\n",
            encoding="utf-8")

    def _record(self, event):
        self._events.append(event)
        self._evidence()

    def _probe(self, command, deadline, *arguments):
        self._token.check()
        # Reserve custody retirement even when a PAM module or system service
        # consumes its entire business share. The source never gets another run.
        business = deadline.cap(deadline.remaining * .75, dilate=False)
        owner = _new_account_probe(self._guest, None, self._source,
            (command, self._allocation, str(business.remaining), *(str(arg) for arg in arguments)), lifetime=business)
        self._probe_owners.append(owner)  # Retain before uncertain startup.
        def accept(value):
            if type(value) is not dict or value.pop("allocation", None) != self._allocation:
                raise RuntimeError("Account system receipt belongs to another allocation")
            return value
        return run_probe_once(
            owner, deadline, accept, "Account probe published an unexpected additional record",
            business_deadline=business, retire_in_finally=True,
            retire_note_prefix="Account probe retirement also failed: ",
        )

    def prepare(self, *, deadline):
        if self._armed:
            raise RuntimeError("the Account fixture is never prepared twice")
        self._armed = True  # Lost setup replies still leave the same cleanup owner.
        with operation_scope(deadline, guest=self._guest):
            self._bridge.ensure_unlocked(deadline=deadline)
            result = self._probe("prepare", deadline)
            if set(result) != {"profile", "photo", "policies"}:
                raise RuntimeError("Account preparation omitted its original resources")
            uid = result["profile"].get("Uid")
            self._original = dict(profile(result["profile"], uid))
            expected = "/home/seedtest/seeddesk-account-settings-" + self._allocation + "-picture/picture.png"
            if result["photo"] != expected:
                raise RuntimeError("Account preparation replaced its owned image")
            self._uid = uid
            self._prepared = True
            self._require_authentication("old-password", "accepted", deadline)
            self._record("prepared")
            return AccountSettingsFiles(self._allocation, probe.REAL_NAME, expected, probe.DENIED_NAME)

    def launch(self, *, deadline):
        if not self._prepared or self._windows:
            raise RuntimeError("Account launch requires one prepared allocation")
        with operation_scope(deadline, guest=self._guest):
            instance = self._bridge.menu_entry("Settings", "settings", True, deadline=deadline)
            self._bridge.require_native(instance, deadline=deadline)
            window = WindowRef(instance)
            self._windows.append(window)
            if instance.window is None or instance.client_process is None or not instance.focused:
                raise RuntimeError("Account launch lacks a focused window and exact process birth")
            return window

    def _window(self, window, deadline):
        self._token.check()
        self._require_owned_window(
            window, deadline,
            not_owned_message="Account fixture did not allocate this Settings window",
            closed_message="the owned Account window has closed",
        )

    def _profile(self, deadline):
        value = self._probe("profile", deadline)
        if (set(value) != {"profile", "picture_matches", "policies_unchanged"}
                or type(value["picture_matches"]) is not bool or value["policies_unchanged"] is not True):
            raise RuntimeError("Account evidence omitted the unchanged installed passwd/PAM stack")
        profile(value["profile"], self._uid)
        return value

    def assert_name(self, *, deadline):
        def sample():
            value = self._profile(deadline)
            return value if value["profile"]["RealName"] == probe.REAL_NAME else None
        value = await_value(deadline, "AccountsService accepted full name", sample)
        if value["profile"]["IconFile"] != self._original["IconFile"]:
            raise RuntimeError("the name edit changed the account picture")
        self._record("name-accepted-by-accountsservice")

    def assert_photo(self, *, deadline):
        def sample():
            value = self._profile(deadline)
            return value if value["picture_matches"] else None
        value = await_value(deadline, "AccountsService accepted picture bytes", sample)
        if value["profile"]["RealName"] != probe.REAL_NAME:
            raise RuntimeError("the picture edit changed the accepted full name")
        self._accepted = dict(value["profile"])
        self._retire_picture_capture()
        self._record("photo-accepted-by-accountsservice")

    def await_chooser_settled(self, window, *, deadline):
        """Sample frames until the chooser is drawn without the shade it
        settles under: no published observation carries the settle."""
        self._token.check()
        if window is not self._picture_chooser or window.instance.window is None:
            raise StaleObservation("Only the retained picture chooser settles here")
        await_window_drawn_unshaded(self._guest, window.instance.window, "account-chooser-settled",
                                    deadline_seconds=deadline.remaining)

    def retain_picture_chooser(self, window, *, deadline):
        self._token.check()
        if (not self._prepared or self._picture_chooser is not None
                or type(window) is not WindowRef or window.instance.application != "file-explorer"):
            raise StaleObservation("Account picture selection requires its one acquired native chooser")
        window.instance.check(self._guest)
        # NewApplication already placed every acquired birth in the runner's
        # native custody before returning, including on uncertain completion.
        self._picture_chooser = window
        self._windows.append(window)
        self._bridge.require_native(window.instance, deadline=deadline)
        listing = self._control(window, "list", "File list", "browser-location", deadline)
        path = self._control(window, "text-field", "Path", "browser-path", deadline)
        self._picture_diagnostic = self._observations._capture_operation(
            window, listing, path, control_ids=("browser-status-message", "browser-filter"))

    def _retire_picture_capture(self):
        if self._picture_diagnostic is None:
            return
        try:
            atomic_file.write_text(self._guest.work / "account-settings-chooser-ui.json",
                json.dumps(self._picture_diagnostic.snapshot(), ensure_ascii=True, separators=(",", ":")) + "\n")
        finally:
            self._observations._retire_capture()
            self._picture_diagnostic = None

    def deny_profile_edit(self, window, *, deadline):
        self._window(window, deadline)
        if self._accepted is None or self._denial_armed:
            raise RuntimeError("profile denial requires the accepted original edit and a fresh rule")
        process = window.instance.client_process
        args = (process.pid, process.start_ticks)
        before = self._probe("authorization", deadline, *args)
        if _account_authorization(before, process) != "allowed":
            raise RuntimeError("the exact Settings process has no prior own-account authorization")
        baseline = self._probe("rule-subject", deadline)
        if (not any(_account_same(baseline, dict(decision=decision, uid=self._uid))
                    for decision in ("allowed", "challenge"))):
            raise RuntimeError("the cleanup subject has no distinguishable own-account policy baseline")
        self._denial_baseline = baseline
        self._denial_armed = True
        if not _account_same(self._probe("deny", deadline), dict(rule_installed=True)):
            raise RuntimeError("the own-account denial rule was not installed")
        def sample():
            result = self._probe("authorization", deadline, *args)
            decision = _account_authorization(result, process)
            if decision == "denied":
                return True
            if decision == "challenge":
                raise RuntimeError("PolicyKit challenged an edit that must be explicitly denied")
            return None
        await_value(deadline, "PolicyKit adopted the owned own-account denial rule", sample)
        self._record("own-profile-denial-ready")

    def assert_denied(self, *, deadline):
        if not self._denial_armed or self._accepted is None:
            raise RuntimeError("no own-profile denial was armed")
        if self._profile(deadline)["profile"] != self._accepted:
            raise RuntimeError("a refused Account edit changed authoritative profile data")
        self._require_authentication("old-password", "accepted", deadline)
        self._record("denied-edit-left-account-unchanged")

    def _require_authentication(self, command, expected, deadline):
        result = self._probe(command, deadline)
        if not _account_same(result, dict(result=expected, prompts=1, uid=self._uid)):
            raise RuntimeError("installed PAM authentication disagreed with the Account password result")

    def assert_password(self, *, deadline):
        if not self._password_armed:
            raise RuntimeError("no native passwd conversation was admitted")
        self._require_authentication("old-password", "rejected", deadline)
        self._require_authentication("new-password", "accepted", deadline)
        if self._profile(deadline)["profile"] != self._accepted:
            raise RuntimeError("the password change modified the accepted profile")
        self._record("old-password-rejected-new-password-accepted-by-pam")

    def _control(self, window, role, label, identity, deadline):
        return self._observations.resolve_control(
            replace(window.instance.selector(role, label), control_id=identity), deadline=deadline)

    def _password_state(self, window, scope, deadline):
        self._window(window, deadline)
        inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
        state = _scope_value(scope, Observation(self._token, inventory=inventory))
        if state is None or state["work"] is None:
            return None
        work = state["work"]
        if work["state"] in ("succeeded", "failed"):
            return (work["identity"], work["state"])
        if state["modal"] != dict(title="Change password", identity="account-password"):
            raise StaleObservation("the owned Account password dialog disappeared")
        if work["state"] != "needs_input":
            return None
        sources = [source for source in inventory["sources"]
                   if source.get("application_id") == "settings" and source.get("window") == window.instance.window
                   and source.get("build_id") == scope.selector.build]
        if len(sources) != 1 or sources[0].get("status") != "complete" or sources[0].get("nodes_complete") is not True:
            return None
        nodes = sources[0]["nodes"]
        buttons = [node for node in nodes if node.get("control_id") == "account-password-submit"]
        prompts = [node for node in nodes if node.get("control_id") == "account-password-prompt"]
        if len(buttons) != 1 or len(prompts) != 1:
            return None
        resource = decode_resource(buttons[0].get("value"))
        if resource is None or resource.namespace != "account.password.prompt":
            raise RuntimeError("Account prompt omitted its actual dialog and prompt identities")
        selector = replace(window.instance.selector("button", "Continue"), control_id="account-password-submit")
        matches = selector.matching(inventory)
        if len(matches) != 1:
            return None
        # This also runs as a receiver read inside an active operation. Build
        # from this already complete sample; never nest another ledger action.
        submit = ControlRef.from_node("settings", matches[0])
        return PasswordQuestion(work["identity"], resource, prompts[0]["label"], submit)

    def change_password(self, parameters, *, deadline):
        window = parameters.window
        self._window(window, deadline)
        if self._password_armed:
            raise RuntimeError("the native passwd conversation is never replayed")
        self._password_armed = True
        scope = self._control(window, "window", "Settings window", "settings-window", deadline)
        start = self._control(window, "button", "Change password…", "account-change-password", deadline)
        self._executor.facade().perform(Press(start), ModalState(scope, "Change password", "account-password"),
                                        deadline=deadline)
        admitted = self._observations.work(scope, window, deadline=deadline)
        if admitted.state not in ("pending", "needs_input"):
            raise RuntimeError("the native password dialog has no admitted conversation")
        seen = set()
        answered = set()
        work, incarnation = admitted.identity, None
        def next_question_or_exit():
            state = self._password_state(window, scope, deadline)
            if type(state) is PasswordQuestion:
                if (state.work != work or incarnation is not None
                        and state.resource.incarnation != incarnation):
                    raise StaleObservation("another dialog replaced the admitted password conversation")
                # Live PTY tails include info lines and split prompt prefixes; return None without
                # binding a prompt ID or sending input until a complete question arrives (bounded by
                # the operation deadline).
                if password_answer(state.text) is None:
                    return None
            return state
        while True:
            state = await_value(deadline, "the next complete passwd question or exit", next_question_or_exit)
            if type(state) is tuple:
                if state != (work, "succeeded") or answered != {"current", "new", "confirm"}:
                    raise RuntimeError("native passwd did not complete the admitted password questions successfully")
                self._record("native-passwd-completed")
                return
            if incarnation is None:
                incarnation = state.resource.incarnation
            if state.work != work or state.resource.incarnation != incarnation or state.resource in seen:
                raise StaleObservation("Account password prompt was replayed or replaced")
            kind, secret = password_answer(state.text)
            if kind in answered:
                raise RuntimeError("installed passwd retried a fixture response")
            field = self._control(window, "text-field", "Response", "account-password-response", deadline)
            self._executor.facade().ensure(Press(field), ControlFlags(field, focused=True), deadline=deadline)
            before = self._password_state(window, scope, deadline)
            if (type(before) is not PasswordQuestion or before.work != state.work
                    or before.resource != state.resource or before.submit != state.submit
                    or password_answer(before.text) != (kind, secret)):
                # Nothing was sent when the live tail or inventory changed; re-read a fresh complete
                # question, which still undergoes all foreign, replay, and retry checks above.
                continue
            seen.add(state.resource)
            answered.add(kind)
            # A physical response is sent once. No text/length facet, arbitrary
            # test credential, partial typing retry or secret log is introduced.
            with operation_scope(deadline, guest=self._guest):
                type_text(self._guest, secret)
            reference = ReceiverRef("account-password", state.resource.identity, uuid.uuid4().hex,
                                    "account-password-step-v1", self._token, window)
            def read(bound, previous=state, reference=reference):
                current = self._password_state(window, scope, bound)
                advanced = False
                if current is not None:
                    if type(current) is tuple:
                        if current[0] != work:
                            raise StaleObservation("another password operation replaced the submitted question")
                        advanced = True
                    else:
                        if current.work != work or current.resource.incarnation != incarnation:
                            raise StaleObservation("another dialog replaced the submitted password question")
                        advanced = current.resource != previous.resource
                return ReceiverObservation(reference, 1 if advanced else 0, dict(advanced=advanced))
            self._receivers.register(reference, read)
            self._executor.facade().perform(Press(state.submit), ReceiverState(reference, (("advanced", True),), fresh=False),
                requires=AllOf((ResourceIdentity(state.submit, state.resource), ControlFlags(field, focused=True))),
                deadline=deadline)

    def closed_window(self, window, *, deadline):
        if window not in self._windows:
            raise StaleObservation("Account fixture did not allocate the closed window")
        self._bridge.await_native_exit(window.instance, deadline=deadline)

    def retire_dependents(self, *, deadline):
        # The runner owns Settings and all passwd descendants through its native
        # launch tracker. It drains that exact tree before restoring resources.
        self._token.check()
        pending = [owner for owner in self._probe_owners if not owner.retired]
        failures = []
        try:
            self._retire_picture_capture()
        except BaseException as error:
            failures.append(error)
        retire_owners(pending, deadline, failures)
        raise_cleanup_failures(
            failures,
            note_prefix="Another Account probe did not retire: ",
            note_format=lambda error: type(error).__name__,
        )

    def restore_resources(self, *, deadline):
        if self._restoration_attempted:
            raise RuntimeError("Account restoration is never replayed after an uncertain result")
        self._restoration_attempted = True
        if not self._armed:
            return
        if any(not owner.retired for owner in self._probe_owners):
            raise RuntimeError("Account restoration requires every system probe to retire")
        self._bridge.require_native_retired()
        policy_failure = None
        if self._denial_armed:
            try:
                # Removal convergence gets a share of its own; a stalled policy
                # daemon cannot consume mandatory profile/password restoration.
                bound = deadline.cap(deadline.remaining * .4, dilate=False)
                if not _account_same(self._probe("remove-denial", bound), dict(removed=True)):
                    raise RuntimeError("the owned profile-denial rule was not removed")
                def sample():
                    value = self._probe("rule-subject", bound)
                    if _account_same(value, self._denial_baseline):
                        return True
                    if not _account_same(value, dict(decision="denied", uid=self._uid)):
                        raise RuntimeError("policy removal changed the owned cleanup subject unexpectedly")
                    return None
                await_value(bound, "PolicyKit adopted the removal of the owned profile rule", sample)
                self._record("own-profile-policy-restored-by-daemon")
            except BaseException as error:
                policy_failure = error
        try:
            result = self._probe("restore", deadline, int(self._prepared))
            self._record(dict(restoration=result, policy_removal_failure=
                              None if policy_failure is None else type(policy_failure).__name__))
            if not _account_same(result, dict(restored=True, failures=[])):
                raise RuntimeError("Account fixture restoration failed; retained witness names the resources")
            if policy_failure is not None:
                raise policy_failure
            self._retired = True
        except BaseException as error:
            if policy_failure is not None and error is not policy_failure:
                error.add_note("PolicyKit rule-removal convergence also failed: " + type(policy_failure).__name__)
            self._record("restoration-incomplete")
            raise


def bind_account_settings_experiments(backend):
    return {AccountSettingsExperiment.CHANGE_PASSWORD:
            ExperimentBinding(ChangeAccountPassword, backend.change_password)}
