"""Private NetworkManager allocation; ordinary cases receive only finite methods."""
from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path
import uuid
import atomic_file

from .fixture_backend import GuestFixtureBackend, raise_cleanup_failures, retire_owners, run_probe_once
from .guest_facts import discover_guest_executable
from .guest_probe_process import GuestProbeProcess, MAX_PUBLICATION_LIMIT
from .guest_recipes import selected_guest_recipe
from .network_configuration_fixtures import NetworkBaseline, NetworkProfile, NetworkProfiles
from . import network_fixture_observation as evidence
from .network_fixture_view import (network_child_in_scope, network_profile_key, network_view_source, network_view_focus,
                                  network_view_selected, network_view_refusal, network_view_feedback)
from .interactive import semantic_ui_inventory
from .visual import settle_frame
from .visual_constants import SECOND_DISPLAY_DEVICE
from .operation import StaleObservation, operation_scope
from .operation_executor import KeyChord, Press
from .scheduling import observation_pause
from .ui_outcomes import (ControlRef, ControlFlags, ControlPresent, ReceiverRef,
                          ReceiverObservation, ReceiverState, WindowRef)


PERMISSION = "This session is not allowed to change that profile. Complete the system authorization prompt and retry."


def probe_source():
    directory = Path(__file__).parent
    # The real guest and pure tests use the same observer, without source-text
    # product assertions or a second implementation of the data contract.
    return "\n".join((directory / (name + ".py")).read_text().replace(
        "from __future__ import annotations\n", "")
        for name in ("network_fixture_observation", "network_fixture_service"))


class _PipeBudget:
    def __init__(self, deadline):
        self.deadline = deadline

    def remaining(self):
        self.deadline.check("NetworkManager fixture command")
        return self.deadline.remaining


class GuestNetworkConfigurationFixtures(GuestFixtureBackend):
    def __init__(self, guest, bridge, observations, executor, receivers, *, recipe=None):
        self._init_backend(guest, bridge, observations, executor, receivers, with_token=False)
        self._recipe = recipe or selected_guest_recipe()
        self._allocation = uuid.uuid4().hex
        self._root = "/run/seeddesk-network-" + self._allocation
        self._interface = "sdn" + self._allocation[:10]
        self._profiles = {kind: {"uuid": str(uuid.uuid4()), "label": "SeedDesk " + kind + " " + self._allocation[:10]}
                          for kind in ("dummy", "credential")}
        self._owner = None
        self._cleanup_owners = []
        self._identity = None
        self._sequence = 0
        self._current = None
        self._baselines = {}
        self._window = None
        self._provider_build = None
        self._last_selection = None
        self._last_provider_state = None
        self._last_service_state = None
        self._focus_history = []
        self._prepared = self._prepare_attempted = False

    def _request(self, operation, deadline):
        return {"allocation": self._allocation, "root": self._root, "interface": self._interface,
                "rules_directory": self._recipe.network.polkit_rules_directory,
                "user": self._recipe.user, "uid": self._recipe.uid, "seconds": deadline.remaining,
                "operation": operation}

    def _live(self):
        if self._retired or not self._prepared:
            raise StaleObservation("the NetworkManager fixture allocation is not live")
        self._owner.token.check()

    def _accept(self, record):
        evidence.validate_record(record, allocation=self._allocation, sequence=self._sequence,
                                 identity=self._identity)
        if self._identity is None:
            self._identity = record["identity"]
            for kind, actual in record["profiles"].items():
                if actual["uuid"] != self._profiles[kind]["uuid"]:
                    raise StaleObservation("the fixture returned a foreign profile UUID")
                self._profiles[kind]["path"] = actual["path"]
        evidence.validate_profiles(record, self._profiles)
        self._current = record
        return record

    def prepare(self, *, deadline):
        if self._prepare_attempted:
            raise StaleObservation("NetworkManager fixture setup cannot be replayed")
        self._prepare_attempted = True
        with operation_scope(deadline, guest=self._guest):
            executable = discover_guest_executable(self._guest, self._recipe.network.daemon_candidates)
            candidates = self._recipe.network.netplan_generator_candidates
            netplan = discover_guest_executable(self._guest, candidates) if candidates else None
            request = dict(self._request("serve", deadline), profiles=self._profiles, executable=executable,
                           masked_services=self._recipe.network.masked_services, netplan=netplan)
            self._owner = GuestProbeProcess(self._guest, None, probe_source(), (json.dumps(request),),
                                           allocation=self._allocation, publication_limit=MAX_PUBLICATION_LIMIT)
            self._owner.start(deadline=deadline)
            self._accept(self._owner.read(deadline=deadline))
            self._owner.acknowledge(deadline=deadline)
            self._prepared = True
            return NetworkProfiles(self._allocation, self._profiles["dummy"]["uuid"], self._profiles["dummy"]["label"],
                                   self._profiles["credential"]["uuid"], self._profiles["credential"]["label"])

    def _observe(self, operation, deadline, **extra):
        self._live()
        with operation_scope(deadline, guest=self._guest):
            self._sequence += 1
            request = dict(self._request(operation, deadline), sequence=self._sequence, **extra)
            self._owner.pipe.write(request, _PipeBudget(deadline))
            value = self._accept(self._owner.read(deadline=deadline))
            self._owner.acknowledge(deadline=deadline)
            return value

    def _settings(self, window):
        self._live()
        if type(window) is not WindowRef or window != self._window:
            raise StaleObservation("NetworkManager did not allocate this Settings window")
        window.instance.check(self._guest)
        process = window.instance.client_process
        if process is None:
            raise StaleObservation("Settings has no canonical native process birth")
        process.require_current(self._guest)
        return {"pid": process.pid, "birth": process.start_ticks}

    def launch_settings(self, *, deadline):
        self._live()
        if self._window is not None:
            raise StaleObservation("the fixture already owns a Settings launch")
        with operation_scope(deadline, guest=self._guest):
            self._window = WindowRef(self._bridge.menu_entry("Settings", "settings", True, deadline=deadline))
            self._bridge.require_native(self._window.instance, deadline)
            # An observed deny -> allow challenge demonstrates actual rule reload,
            # rather than mistaking the guest's ambient permissions for readiness.
            self._observe("deny", deadline, window=self._settings(self._window))
            self._observe("allow", deadline, window=self._settings(self._window))
            return self._window

    def _view(self, deadline):
        """One complete current native provider, with its process birth bracketed."""
        while True:
            self._settings(self._window)
            started = deadline.clock.monotonic()
            inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
            providers = [{name: source.get(name) for name in ("build_id", "status", "nodes_complete", "nodes_total")}
                         for source in inventory.get("sources", [])
                         if source.get("application_id") == "settings"
                         and source.get("window") == self._window.instance.window]
            if providers != self._last_provider_state:
                atomic_file.write_text(self._guest.work / "network-provider-state.json", json.dumps(providers))
                self._last_provider_state = providers
            source = network_view_source(inventory, window=self._window.instance.window,
                                         session=self._window.instance.session, build=self._provider_build)
            self._settings(self._window)
            if source is not None:
                self._provider_build = source["build_id"]
                return inventory, source
            observation_pause(deadline, deadline.clock.monotonic() - started)

    def _selector(self, role, identity):
        return replace(self._window.instance.selector(role, ""),
                       build=self._provider_build, control_id=identity)

    def _reveal(self, role, identity, deadline, *, expected_text=None):
        # The renderer publishes only visible controls. Real Tab advances and
        # reveals its actual focused item; no position or guessed Tab count is
        # treated as evidence that a control exists. Every Tab is sent once.
        while True:
            started = deadline.clock.monotonic()
            inventory, source = self._view(deadline)
            selector = self._selector(role, identity)
            nodes = selector.matching(inventory)
            if nodes:
                value = nodes[0].get("value", {})
                if expected_text is None or (value.get("kind") == "text" and value.get("complete") is True
                                             and value.get("text") == expected_text):
                    return ControlRef.from_node("settings", nodes[0])
                observation_pause(deadline, deadline.clock.monotonic() - started)
                continue
            self._advance_focus(source, deadline, target=identity)

    def _record_focus(self, source, before, target):
        state = {"window": source["window"], "build_id": source["build_id"],
                 "before": before, "target": target, "focused": network_view_focus(source),
                 "nodes": [{key: node.get(key) for key in ("control_id", "role", "interaction")}
                           for node in source["nodes"] if node.get("interaction", {}).get("interactive") is True]}
        if not self._focus_history or self._focus_history[-1] != state:
            self._focus_history = (self._focus_history + [state])[-8:]
            atomic_file.write_text(self._guest.work / "network-navigation.json", json.dumps(self._focus_history))

    def _advance_focus(self, source, deadline, *, target=None):
        before = network_view_focus(source)
        self._record_focus(source, before, target)
        reference = ReceiverRef("network-focus", self._allocation, uuid.uuid4().hex,
                                "network-focus-v1", self._window.instance.observation, self._window)

        def read(bound):
            _, current = self._view(bound)
            focused = network_view_focus(current)
            self._record_focus(current, before, target)
            return ReceiverObservation(reference, 0, {"changed": focused is not None and focused != before})

        self._receivers.register(reference, read)
        try:
            self._executor.perform(KeyChord(self._window, ("tab",)),
                ReceiverState(reference, (("changed", True),), fresh=False), deadline=deadline)
        finally:
            self._receivers.retire(reference)

    def _profile_key(self, profile):
        if type(profile) is not NetworkProfile:
            raise TypeError("a network control requires an allocated profile")
        saved = self._profiles[profile.value]
        return network_profile_key(self._identity["owner"], saved["path"], saved["uuid"])

    def select_profile(self, profile, *, deadline):
        self._observe("snapshot", deadline)
        key = self._profile_key(profile)
        row = self._reveal("list-item", "profile-row:" + key, deadline)
        reference = ReceiverRef("network-selection", self._allocation, uuid.uuid4().hex,
                                "network-selection-v1", self._window.instance.observation, self._window)
        def read(bound):
            _, source = self._view(bound)
            selected = network_view_selected(source, key)
            # Retain the current real row/editor/status, before native cleanup
            # can close the failed UI. Values are omitted except the actual
            # wrapped feedback; no secret field contents enter diagnostics.
            nodes = [{name: node.get(name) for name in ("control_id", "role", "interaction")}
                     for node in source["nodes"]
                     if node.get("control_id") == "profile-row:" + key
                     or str(node.get("control_id", "")).startswith("profile:" + key + ":")]
            status = [node.get("value") for node in source["nodes"]
                      if node.get("control_id") == "configuration:status"]
            current = {"profile": profile.value, "window": source["window"], "build_id": source["build_id"],
                       "selected": selected, "nodes": nodes, "status": status}
            if current != self._last_selection:
                atomic_file.write_text(self._guest.work / "network-selection.json", json.dumps(current))
                self._last_selection = current
            return ReceiverObservation(reference, 0, {} if selected is None else {"selected": selected})
        self._receivers.register(reference, read)
        try:
            self._executor.ensure(Press(row), ReceiverState(reference, (("selected", True),), fresh=False), deadline=deadline)
        finally:
            self._receivers.retire(reference)
        # The actual loaded editor must exist before returning its controls.
        self.profile_control(profile, "field.name", deadline=deadline)

    def profile_marker(self, profile, marker, *, deadline):
        if marker not in {"heading", "dirty"}:
            raise ValueError("unknown network profile marker")
        anchor = self.profile_control(profile, "save", deadline=deadline)
        return network_child_in_scope(anchor, "heading" if marker == "heading" else "text",
                                      "profile:" + self._profile_key(profile) + ":" + marker)

    def reveal_dirty(self, profile, *, deadline):
        # Binding this marker may navigate to its anchor. Finish that before
        # observing the keyboard precondition for Home.
        dirty = self.profile_marker(profile, "dirty", deadline=deadline)
        # Home scrolls the sheet only when a plain editor does not own the
        # keys. Observe that precondition, instead of sending Home into a field.
        while True:
            _, source = self._view(deadline)
            focused = network_view_focus(source)
            nodes = [node for node in source["nodes"] if node.get("control_id") == focused]
            if len(nodes) == 1 and nodes[0]["role"] not in {"text-field", "password-field"}:
                break
            self._advance_focus(source, deadline, target=dirty.selector.control_id)
        self._executor.ensure(KeyChord(self._window, ("home",)), ControlPresent(dirty), deadline=deadline)
        # Return this same binding: rebinding via profile_marker would navigate
        # to Save again and could hide the marker Home just revealed.
        return dirty

    def profile_control(self, profile, control, *, deadline):
        allowed = {"save", "reconnect", "reload-discard", "field.name", "ipv4.add-route", "ipv6.add-route", "ipv6.add-address",
                   "field.ipv4.address.0", "field.ipv6.address.0", "field.ipv6.method=manual"}
        allowed.update(f"field.{family}.route.0.{field}" for family in ("ipv4", "ipv6")
                       for field in ("destination", "next-hop", "metric"))
        if control not in allowed:
            raise ValueError("unknown network profile control")
        self._observe("snapshot", deadline)
        role = ("radio" if "method=" in control else "text-field" if control.startswith("field.") else "button")
        result = self._reveal(role, "profile:" + self._profile_key(profile) + ":" + control, deadline)
        self._observe("snapshot", deadline)
        return result

    def _press_for_focus(self, control, deadline):
        # Establish a distinguishable focus prestate, then press exactly once.
        # A business action still needs its separate resulting-state proof.
        while True:
            inventory, source = self._view(deadline)
            nodes = control.selector.matching(inventory)
            if nodes and nodes[0].get("interaction", {}).get("focused") is False:
                break
            if not nodes:
                control = self._reveal(control.selector.role, control.selector.control_id, deadline)
            else:
                self._advance_focus(source, deadline, target=control.selector.control_id)
        self._executor.perform(Press(control), ControlFlags(control, focused=True), deadline=deadline)

    def reload_profile(self, profile, expected_address, *, deadline):
        reload = self.profile_control(profile, "reload-discard", deadline=deadline)
        self._press_for_focus(reload, deadline)
        # Only the distinct restored value proves completed Reload, revealing
        # the field again if the asynchronous load reset the scroll range.
        return self._reveal("text-field", "profile:" + self._profile_key(profile) + ":field.ipv4.address.0",
                            deadline, expected_text=expected_address)

    def focus_reload(self, profile, *, deadline):
        reload = self.profile_control(profile, "reload-discard", deadline=deadline)
        # GetSecrets can advance VersionId and turn fields read-only, clearing focus mid-Tab; move
        # keyboard focus to the always-enabled Reload control first without triggering Reload or
        # service mutation.
        while True:
            inventory, source = self._view(deadline)
            nodes = reload.selector.matching(inventory)
            if nodes and (nodes[0].get("interaction", {}).get("focused") is True
                          and nodes[0].get("interaction", {}).get("enabled") is True):
                return
            if not nodes:
                reload = self._reveal("button", reload.selector.control_id, deadline)
            else:
                self._advance_focus(source, deadline, target=reload.selector.control_id)

    def await_saved_presentation(self, profile, expected_address, *, deadline):
        key = self._profile_key(profile)
        message = "Saved state updated. Connecting is a separate action."
        save = self.profile_control(profile, "save", deadline=deadline)
        while True:
            started = deadline.clock.monotonic()
            inventory, source = self._view(deadline)
            nodes = save.selector.matching(inventory)
            if nodes and nodes[0].get("interaction", {}).get("enabled") is False:
                break
            observation_pause(deadline, deadline.clock.monotonic() - started)
        # Save and the address need not fit in one visible-only inventory.
        # Move the real pointer/focus to the editable field: hovering a disabled
        # Save truthfully replaces the footer with its disabled reason.
        address = self._reveal("text-field", "profile:" + key + ":field.ipv4.address.0",
                               deadline, expected_text=expected_address)
        self._press_for_focus(address, deadline)
        # Require current editable value and complete Saved feedback together;
        # a disabled Save alone could instead have been Pending or a failure.
        while True:
            address = self._reveal("text-field", "profile:" + key + ":field.ipv4.address.0",
                                   deadline, expected_text=expected_address)
            started = deadline.clock.monotonic()
            inventory, source = self._view(deadline)
            nodes = address.selector.matching(inventory)
            if nodes:
                value = nodes[0].get("value", {})
                if (value.get("kind") == "text" and value.get("complete") is True
                        and value.get("text") == expected_address
                        and nodes[0].get("interaction", {}).get("enabled") is True
                        and network_view_feedback(source, key) == message):
                    return
            observation_pause(deadline, deadline.clock.monotonic() - started)

    def _service_outcome(self, before, kind):
        self._baseline(before, NetworkProfile.DUMMY if kind != "secret" else NetworkProfile.CREDENTIAL)
        reference = ReceiverRef("network-service", self._allocation, uuid.uuid4().hex,
                                "network-service-v1", self._window.instance.observation, self._window)

        def read(deadline):
            self._settings(self._window)
            current = self._observe("snapshot", deadline)
            self._settings(self._window)
            require = {"saved": evidence.require_dummy_saved, "installed": evidence.require_installed,
                       "secret": evidence.require_credential_saved}[kind]
            try:
                require(current, previous_version=before.version)
            except ValueError as error:
                ready = False
                reason = str(error)
            else:
                ready = True
                reason = None
            # Retain the owned complete source that was actually observed, and
            # its unmet condition. This is diagnostic data, never an input to
            # an outcome. Sequence-only changes do not rewrite the artifact.
            state = (kind, before.version, reason,
                     {key: value for key, value in current.items() if key != "sequence"})
            if state != self._last_service_state:
                atomic_file.write_text(self._guest.work / "network-service-observation.json", json.dumps({
                    "goal": kind, "baseline_version": before.version, "ready": ready,
                    "reason": reason, "record": current}))
                self._last_service_state = state
            return ReceiverObservation(reference, current["sequence"], {"ready": ready})

        self._receivers.register(reference, read)
        # This is a current-state goal. The producer challenge sequence fences
        # stale replies; it is not an application request receipt or attribution.
        return ReceiverState(reference, (("ready", True),), fresh=False)

    def saved_outcome(self, before, *, deadline):
        deadline.check("binding the saved-profile outcome")
        return self._service_outcome(before, "secret" if before.profile is NetworkProfile.CREDENTIAL else "saved")

    def installed_outcome(self, before, *, deadline):
        deadline.check("binding the installed-profile outcome")
        return self._service_outcome(before, "installed")

    def refused_outcome(self, before, *, deadline):
        baseline = self._baseline(before)
        key = self._profile_key(before.profile)
        reference = ReceiverRef("network-refusal", self._allocation, uuid.uuid4().hex,
                                "network-refusal-v1", self._window.instance.observation, self._window)

        def read(bound):
            _, source = self._view(bound)
            current = self._observe("snapshot", bound)
            evidence.require_refused(current, baseline, profile=before.profile.value)
            refused = network_view_refusal(source, key, PERMISSION)
            if refused is None:
                return None
            return ReceiverObservation(reference, current["sequence"], {"refused": refused})

        deadline.check("binding the current visible authorization failure")
        self._receivers.register(reference, read)
        return ReceiverState(reference, (("refused", True),), fresh=False)

    def baseline(self, profile, *, deadline):
        if type(profile) is not NetworkProfile:
            raise TypeError("baseline requires an allocated fixture profile")
        record = self._observe("snapshot", deadline)
        result = NetworkBaseline(self._allocation, profile, record["profiles"][profile.value]["version"], self._sequence)
        self._baselines[result] = record
        return result

    def _baseline(self, before, profile=None):
        self._live()
        if (type(before) is not NetworkBaseline or before not in self._baselines
                or before.allocation != self._allocation
                or profile is not None and before.profile is not profile):
            raise StaleObservation("the observation has no admitted pre-action profile baseline")
        return self._baselines[before]

    def await_installed(self, before, *, deadline):
        self._baseline(before, NetworkProfile.DUMMY)
        record = self._observe("installed", deadline, previous_version=before.version)
        evidence.require_installed(record, previous_version=before.version)

    def assert_secret_retained(self, before, *, deadline):
        self._baseline(before, NetworkProfile.CREDENTIAL)
        record = self._observe("secret", deadline, previous_version=before.version)
        evidence.require_secret_retained(record, previous_version=before.version)

    def refuse_modification(self, window, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            record = self._observe("deny", deadline, window=self._settings(window))
            if record["policy"] != {"mode": "deny", "confirmed": True}:
                raise RuntimeError("the actual scoped authorization refusal is unconfirmed")
            self._settings(window)

    def assert_refused(self, before, *, deadline):
        baseline = self._baseline(before)
        record = self._observe("snapshot", deadline)
        evidence.require_refused(record, baseline, profile=before.profile.value)

    def capture_failure(self, error, *, deadline):
        """Retain actual owned fields and a frame before native retirement."""
        diagnostics = {"failure": type(error).__name__}
        with operation_scope(deadline, guest=self._guest):
            try:
                self._settings(self._window)
                inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
                self._settings(self._window)
                source = network_view_source(inventory, window=self._window.instance.window,
                                             session=self._window.instance.session, build=self._provider_build)
                if source is not None:
                    prefixes = tuple("profile:" + self._profile_key(profile) + ":" for profile in NetworkProfile)
                    nodes = [{key: node.get(key) for key in ("control_id", "role", "interaction")}
                             | ({"value": node.get("value")} if node.get("role") in {"text-field", "label"} else {})
                             for node in source["nodes"]
                             if str(node.get("control_id", "")).startswith(prefixes)
                             or node.get("control_id") == "configuration:status"]
                    atomic_file.write_text(self._guest.work / "network-failure-ui.json", json.dumps({
                        "window": source["window"], "build_id": source["build_id"], "nodes": nodes}))
                    diagnostics["ui"] = "network-failure-ui.json"
                else:
                    diagnostics["ui"] = {"available": False}
            except Exception as diagnostic:
                diagnostics["ui"] = {"available": False, "failure": type(diagnostic).__name__}
            diagnostics["frames"] = []
            displays = (
                (None, SECOND_DISPLAY_DEVICE)
                if getattr(self._guest, "graphics_output_count", 2) >= 2
                else (None,)
            )
            for index, device in enumerate(displays):
                try:
                    bound = deadline.cap(deadline.remaining / (len(displays) - index), dilate=False)
                    name = "network-failure-before-cleanup-display" + str(index)
                    frame = settle_frame(self._guest, name, lambda _: True, device=device,
                                         deadline_seconds=bound.remaining)
                    diagnostics["frames"].append({"display": index, "frame": frame.name})
                except Exception as diagnostic:
                    diagnostics["frames"].append({"display": index, "available": False,
                                                  "failure": type(diagnostic).__name__})
        atomic_file.write_text(self._guest.work / "network-failure-diagnostics.json", json.dumps(diagnostics))

    def retire_dependents(self, *, deadline):
        owners = ([self._owner] if self._owner is not None else []) + self._cleanup_owners
        failures = retire_owners(owners, deadline)
        raise_cleanup_failures(failures, note_prefix="independent network probe retirement: ")

    def restore_resources(self, *, deadline):
        if self._retired or self._owner is None:
            return
        request = dict(self._request("cleanup", deadline),
                       processes_retired=self._owner.retired and self._owner.retirement is not None)
        owner = GuestProbeProcess(self._guest, None, probe_source(), (json.dumps(request),), lifetime=deadline)
        self._cleanup_owners.append(owner)
        def accept(result):
            if result != {"allocation": self._allocation, "cleaned": True}:
                raise StaleObservation("network fixture cleanup returned a foreign receipt")
        run_probe_once(owner, deadline, accept, "network cleanup returned an extra record",
                       retire_in_finally=True)
        self._retired = True
