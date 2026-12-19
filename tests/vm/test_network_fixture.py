"""Negative controls for evidence which could otherwise falsely pass the VM."""
from __future__ import annotations

from copy import deepcopy
import contextlib
import json
from pathlib import Path
import stat
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

import test_keyboard_leds as probe_harness
from vm_acceptance.guest_probe_process import GuestProbeProcess, MAX_PUBLICATION_LIMIT, ProbeFailure
from vm_acceptance.operation import Deadline, ObservationAuthority
from vm_acceptance.semantic_operations import Selector
from vm_acceptance.ui_outcomes import (ControlPresent, ControlRef, EvaluationStatus, Observation,
                                       evaluate, validate_outcome)
from vm_acceptance import network_fixture_observation as observation
from vm_acceptance import network_fixture_service as service
from vm_acceptance import network_fixture_view as view
import atomic_file


ALLOCATION = "1" * 32


def installed_record():
    ipv4 = {"method": "manual", "addresses": [observation.IPV4_ADDRESS], "routes": [list(observation.IPV4_ROUTE)]}
    ipv6 = {"method": "manual", "addresses": [observation.IPV6_ADDRESS], "routes": [list(observation.IPV6_ROUTE)]}
    dummy = {"uuid": "dummy-uuid", "path": "/org/freedesktop/NetworkManager/Settings/1", "version": 2,
             "saved": True, "ipv4": ipv4, "ipv6": ipv6, "secret_retained": None}
    credential = {"uuid": "credential-uuid", "path": "/org/freedesktop/NetworkManager/Settings/2", "version": 2,
                  "saved": True, "ipv4": {"method": "manual", "addresses": [observation.CREDENTIAL_ADDRESS], "routes": []},
                  "ipv6": {"method": "disabled", "addresses": [], "routes": []}, "secret_retained": True}
    return {"allocation": ALLOCATION, "sequence": 4, "complete": True,
            "identity": {"owner": ":1.12", "pid": 50, "birth": 600, "ifindex": 7, "root": [8, 900]},
            "profiles": {"dummy": dummy, "credential": credential},
            "device": {"state": 100, "uuid": dummy["uuid"], "profile_path": dummy["path"], "ifindex": 7,
                       "ipv4": deepcopy(ipv4), "ipv6": deepcopy(ipv6)},
            "kernel": {"ifindex": 7, "ipv4": deepcopy(ipv4), "ipv6": deepcopy(ipv6)},
            "policy": {"mode": "allow", "confirmed": True}}


def status_source(text: str, *, label: str | None = None) -> dict:
    return {"nodes": [
        {"control_id": "profile:owned:save", "role": "button"},
        {"control_id": "configuration:status", "role": "label",
         "label": text if label is None else label,
         "value": {"kind": "text", "text": text, "complete": True}},
    ]}


def dummy_link(**overrides) -> dict:
    return {"ifname": "owned-dummy", "ifindex": 7, "ifalias": ALLOCATION,
            "address": service.interface_address(ALLOCATION),
            "linkinfo": {"info_kind": "dummy"}, **overrides}


class NetworkEvidenceTests(unittest.TestCase):
    def _cleanup_fixture(self, *, interface: str, processes_retired: bool, interface_index: str | None = None):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        root = directory / "fixture"
        if interface_index is None:
            root.mkdir()
        else:
            (root / "private").mkdir(parents=True)
            atomic_file.write_text(root / "private/interface", interface_index)
        rules = directory / "rules"
        rules.mkdir()
        policy = rules / ("00-seeddesk-network-" + ALLOCATION + ".rules")
        atomic_file.write_text(policy, "synthetic policy")
        request = {"allocation": ALLOCATION, "root": str(root), "rules_directory": str(rules),
                   "interface": interface, "processes_retired": processes_retired}
        return root, policy, request

    def test_compact_profile_identity_cannot_alias_a_foreign_profile(self):
        owner = ":1.119"
        path = "/org/freedesktop/NetworkManager/Settings/1"
        uuid = "65b699ae-0c8f-40bd-beb3-ab87d5784519"
        key = view.network_profile_key(owner, path, uuid)
        self.assertEqual(key, ":1.119|~s1|" + uuid)
        source = {"nodes": [{"role": "list-item", "control_id": "profile-row:" + key,
                              "interaction": {"selected": True}}]}
        self.assertIs(view.network_view_selected(source, key), True)
        for foreign in ((":1.120", path, uuid), (owner, path + "0", uuid),
                        (owner, path, "75b699ae-0c8f-40bd-beb3-ab87d5784519"),
                        (owner, "~s1", uuid), (owner, "/foreign/Settings/1", uuid)):
            with self.subTest(foreign=foreign):
                self.assertIsNone(view.network_view_selected(source, view.network_profile_key(*foreign)))

    def test_selected_row_requires_current_exact_profile_and_explicit_state(self):
        source = {"nodes": [{"role": "list-item", "control_id": "profile-row:owned",
                              "interaction": {"selected": True}}]}
        self.assertIs(view.network_view_selected(source, "owned"), True)
        self.assertIsNone(view.network_view_selected(source, "foreign"))
        source["nodes"][0]["interaction"]["selected"] = False
        self.assertIs(view.network_view_selected(source, "owned"), False)
        for state in ({}, {"selected": 1}, {"selected": "true"}):
            source["nodes"][0]["interaction"] = state
            self.assertIsNone(view.network_view_selected(source, "owned"))
        source["nodes"] *= 2
        with self.assertRaises(ValueError):
            view.network_view_selected(source, "owned")

    def test_future_profile_child_retains_actual_parent_and_provider_scope(self):
        token = ObservationAuthority().capture()
        source = {"application_id": "settings", "window": 12, "build_id": "current-build",
                  "status": "complete", "nodes_complete": True, "nodes": [
                      {"role": "group", "label": "Current sheet", "parent": None, "sources": []},
                      {"role": "button", "label": "Add", "control_id": "profile:owned:add", "parent": 0,
                       "sources": [{"file": "paint.rs", "line": 1}],
                       "interaction": {"enabled": True, "supports_press": True}}]}
        inventory = {"session_id": "session", "sources": [source], "sources_complete": True}
        intent = Selector("settings", "button", "Add", window=12, observation=token, session="session")
        anchor = ControlRef.from_node("settings", intent.matching(inventory)[0])
        child = view.network_child_in_scope(anchor, "text-field", "profile:owned:field.ipv4.address.0")
        outcome = ControlPresent(child)
        observed = lambda: Observation(token, inventory=inventory)
        validate_outcome(outcome, "press", anchor, observed())
        self.assertTrue(evaluate(outcome, observed()).proves_not_satisfied)
        source["nodes"].extend([
            {"role": "group", "label": "Foreign sheet", "parent": None, "sources": []},
            {"role": "text-field", "label": "Address", "control_id": child.selector.control_id,
             "parent": 2, "sources": [{"file": "different.rs", "line": 2}]}])
        self.assertTrue(evaluate(outcome, observed()).proves_not_satisfied)
        source["nodes"][3]["parent"] = 0
        self.assertIs(evaluate(outcome, observed()).status, EvaluationStatus.SATISFIED)
        source["build_id"] = "replaced-build"
        self.assertIs(evaluate(outcome, observed()).status, EvaluationStatus.INVALID)

    def test_complete_current_owned_sources_certify_only_the_three_declared_claims(self):
        value = installed_record()
        observation.validate_record(value, allocation=ALLOCATION, sequence=4, identity=value["identity"])
        observation.validate_profiles(value, value["profiles"])
        observation.require_dummy_saved(value, previous_version=1)
        observation.require_installed(value, previous_version=1)
        observation.require_secret_retained(value, previous_version=1)
        denied = deepcopy(value)
        denied["policy"] = {"mode": "deny", "confirmed": True}
        observation.require_refused(denied, value, profile="dummy")

    def test_regular_profile_observations_do_not_repeat_version_changing_secret_calls(self):
        fixture = object.__new__(service.Fixture)
        fixture.profiles = {"credential": {"uuid": "credential-uuid", "label": "synthetic", "path": "/owned"}}
        fixture.end = 0
        remote = SimpleNamespace(GetSettings=mock.Mock(return_value={
            "connection": {"uuid": "credential-uuid", "id": "synthetic"},
            "ipv4": {"method": "manual"}, "ipv6": {"method": "disabled"}}), GetSecrets=mock.Mock())
        fixture.iface = mock.Mock(return_value=remote)
        fixture.properties = mock.Mock(return_value={"VersionId": 2, "Unsaved": False})
        with mock.patch.object(service, "remaining", return_value=10):
            first = fixture.profile("credential")
            second = fixture.profile("credential")
            with self.assertRaisesRegex(RuntimeError, "lost its profile version"):
                fixture.profile("credential", credential_secret=(1, True))
        self.assertEqual(first, second)
        self.assertEqual(first["version"], 2)
        self.assertIsNone(first["secret_retained"])
        remote.GetSecrets.assert_not_called()

    def test_secret_probe_cannot_supply_its_own_save_version_evidence(self):
        fixture = object.__new__(service.Fixture)
        fixture.end = 0
        value = installed_record()
        value["profiles"]["credential"]["version"] = 1
        fixture.synthetic_secret_retained = mock.Mock(return_value=(3, True))
        snapshots = []
        def snapshot(sequence, *, credential_secret=None):
            snapshots.append(credential_secret)
            result = deepcopy(value)
            result["profiles"]["credential"]["secret_retained"] = None
            if credential_secret is not None:
                result["profiles"]["credential"]["version"], retained = credential_secret
                result["profiles"]["credential"]["secret_retained"] = retained
            return result
        fixture.snapshot = snapshot
        def one_observation(predicate, _end):
            result = predicate()
            if result is None:
                raise RuntimeError("unsatisfied outcome")
            return result
        # The guest concatenates these same observation functions and service
        # into one module; pure calls supply the identical globals explicitly.
        with mock.patch.object(service, "wait_for", side_effect=one_observation), \
                mock.patch.multiple(service, create=True,
                                    require_credential_saved=observation.require_credential_saved,
                                    require_secret_retained=observation.require_secret_retained):
            with self.assertRaisesRegex(RuntimeError, "unsatisfied outcome"):
                fixture.observe_secret(4, 1)
            fixture.synthetic_secret_retained.assert_not_called()
            value["profiles"]["credential"]["version"] = 2
            proven = fixture.observe_secret(4, 1)
        self.assertEqual(snapshots, [None, None, (3, True)])
        fixture.synthetic_secret_retained.assert_called_once_with(expected_version=2)
        observation.require_secret_retained(proven, previous_version=1)

    def test_missing_stored_secret_refuses_before_get_secrets_can_repair_it(self):
        fixture = object.__new__(service.Fixture)
        fixture.profiles = {"credential": {"path": "/owned"}}
        fixture.check = mock.Mock()
        fixture.properties = mock.Mock(return_value={"VersionId": 2})
        fixture.stored_secret_retained = mock.Mock(return_value=False)
        fixture.iface = mock.Mock()
        with self.assertRaisesRegex(RuntimeError, "before the probe"):
            fixture.synthetic_secret_retained(expected_version=2)
        fixture.stored_secret_retained.assert_called_once_with({"VersionId": 2})
        fixture.iface.assert_not_called()

    def test_saved_credential_without_explicit_secret_probe_cannot_prove_retention(self):
        value = installed_record()
        value["profiles"]["credential"]["secret_retained"] = None
        observation.require_credential_saved(value, previous_version=1)
        with self.assertRaises(ValueError):
            observation.require_secret_retained(value, previous_version=1)

    def test_missing_stale_or_foreign_records_cannot_pass(self):
        valid = installed_record()
        changes = (("complete", False), ("sequence", 3), ("allocation", "2" * 32),
                   ("identity", dict(valid["identity"], owner=":1.99")),
                   ("identity", dict(valid["identity"], birth=601)),
                   ("identity", dict(valid["identity"], ifindex=8)),
                   ("identity", dict(valid["identity"], root=[8, 901])), ("kernel", None))
        for key, replacement in changes:
            with self.subTest(key=key, replacement=replacement):
                value = deepcopy(valid)
                value[key] = replacement
                with self.assertRaises(ValueError):
                    observation.validate_record(value, allocation=ALLOCATION, sequence=4, identity=valid["identity"])
        for key in valid:
            with self.subTest(missing=key):
                value = deepcopy(valid)
                del value[key]
                with self.assertRaises(ValueError):
                    observation.validate_record(value, allocation=ALLOCATION, sequence=4, identity=valid["identity"])

    def test_reused_profile_path_or_uuid_cannot_substitute_for_the_seeded_profile(self):
        valid = installed_record()
        for key in ("uuid", "path"):
            value = deepcopy(valid)
            value["profiles"]["dummy"][key] += "foreign"
            with self.subTest(key=key), self.assertRaises(ValueError):
                observation.validate_profiles(value, valid["profiles"])

    def test_saved_config_without_complete_current_nm_and_kernel_installation_fails(self):
        valid = installed_record()
        for source in ("profiles", "device", "kernel"):
            for family in ("ipv4", "ipv6"):
                for field in ("addresses", "routes"):
                    with self.subTest(source=source, family=family, field=field):
                        value = deepcopy(valid)
                        owner = value[source]["dummy"] if source == "profiles" else value[source]
                        del owner[family][field]
                        with self.assertRaises(ValueError):
                            observation.require_installed(value, previous_version=1)
        for key, replacement in (("state", 40), ("uuid", "foreign"), ("profile_path", "/foreign"), ("ifindex", 8)):
            value = deepcopy(valid)
            value["device"][key] = replacement
            with self.subTest(key=key), self.assertRaises(ValueError):
                observation.require_installed(value, previous_version=1)
        with self.assertRaises(ValueError):
            observation.require_installed(valid, previous_version=2)

    def test_optional_direct_route_cannot_replace_the_required_static_gateway(self):
        value = installed_record()
        for family, destination, prefix in (("ipv4", "192.0.2.0", 24), ("ipv6", "2001:db8:353::", 64)):
            value["device"][family]["routes"].append([destination, prefix, "", -1])
        observation.require_installed(value, previous_version=1)
        for family in ("ipv4", "ipv6"):
            for missing in ((2, ""), (3, -1)):
                incomplete = deepcopy(value)
                incomplete["device"][family]["routes"][0][missing[0]] = missing[1]
                with self.subTest(family=family, missing=missing), self.assertRaises(ValueError):
                    observation.require_installed(incomplete, previous_version=1)

    def test_save_requires_new_expected_settings_before_reconnect_can_certify_installation(self):
        value = installed_record()
        value["device"] = {}
        value["kernel"] = {}
        observation.require_dummy_saved(value, previous_version=1)
        with self.assertRaises(ValueError):
            observation.require_installed(value, previous_version=1)
        for key, replacement in (("saved", False), ("version", 1)):
            changed = deepcopy(value)
            changed["profiles"]["dummy"][key] = replacement
            with self.subTest(key=key), self.assertRaises(ValueError):
                observation.require_dummy_saved(changed, previous_version=1)
        for family in ("ipv4", "ipv6"):
            for key, replacement in (("method", "auto"), ("addresses", []), ("routes", [])):
                changed = deepcopy(value)
                changed["profiles"]["dummy"][family][key] = replacement
                with self.subTest(family=family, key=key), self.assertRaises(ValueError):
                    observation.require_dummy_saved(changed, previous_version=1)

    def test_tentative_or_dad_failed_kernel_json_cannot_prove_address_installation(self):
        address = {"family": "inet6", "local": "2001:db8:353::10", "prefixlen": 64}
        self.assertEqual(observation.kernel_addresses([address], "inet6"), [observation.IPV6_ADDRESS])
        for flag in ("tentative", "dadfailed"):
            for flags in ({flag: True}, {"flags": [flag]}):
                with self.subTest(flags=flags):
                    value = installed_record()
                    value["kernel"]["ipv6"]["addresses"] = observation.kernel_addresses([dict(address, **flags)], "inet6")
                    with self.assertRaises(ValueError):
                        observation.require_installed(value, previous_version=1)

    def test_missing_truncated_or_foreign_gui_sources_cannot_certify_navigation(self):
        source = {"application_id": "settings", "window": 12, "build_id": "gui-build",
                  "status": "complete", "nodes_complete": True,
                  "nodes": [{"control_id": "configuration:close", "interaction": {"focused": True}}]}
        value = {"session_id": "session", "sources": [source]}
        def read(record):
            return view.network_view_source(record, window=12, session="session", build="gui-build")
        self.assertEqual(view.network_view_focus(read(value)), "configuration:close")
        for key, replacement in (("application_id", "foreign"), ("window", 13),
                                 ("status", "unavailable"), ("nodes_complete", False)):
            changed = deepcopy(value)
            changed["sources"][0][key] = replacement
            with self.subTest(key=key):
                self.assertIsNone(read(changed))
        self.assertIsNone(read({"session_id": "session", "sources": []}))
        # Unavailable replies may be broker placeholders without a build; they
        # establish neither a changed native provider nor a successful view.
        for status in ("unavailable", "complete"):
            changed = deepcopy(value)
            changed["sources"][0].update(status=status, build_id=None)
            self.assertIsNone(read(changed))
        for key, replacement in (("session_id", "old-session"), ("sources", [source, source])):
            changed = deepcopy(value)
            changed[key] = replacement
            with self.subTest(key=key), self.assertRaises(ValueError):
                read(changed)
        changed = deepcopy(value)
        changed["sources"][0]["build_id"] = "old-build"
        with self.assertRaises(ValueError):
            read(changed)
        changed = deepcopy(source)
        changed["nodes"].append({"control_id": "foreign-focus", "interaction": {"focused": True}})
        with self.assertRaises(ValueError):
            view.network_view_focus(changed)

    def test_old_unsaved_or_unobserved_secret_cannot_prove_retention(self):
        valid = installed_record()
        for key, replacement in (("version", 1), ("saved", False), ("secret_retained", None), ("secret_retained", False)):
            value = deepcopy(valid)
            value["profiles"]["credential"][key] = replacement
            with self.subTest(key=key), self.assertRaises(ValueError):
                observation.require_secret_retained(value, previous_version=1)
        value = deepcopy(valid)
        value["profiles"]["credential"]["ipv4"]["addresses"] = []
        with self.assertRaises(ValueError):
            observation.require_secret_retained(value, previous_version=1)

    def test_permission_footer_without_same_current_profile_editor_cannot_prove_refusal(self):
        source = status_source("Loaded · Not allowed · Connected")
        self.assertIs(view.network_view_refusal(source, "owned", "Not allowed"), True)
        self.assertIsNone(view.network_view_refusal(source, "foreign", "Not allowed"))
        self.assertIsNone(view.network_view_refusal({"nodes": source["nodes"][1:]}, "owned", "Not allowed"))
        self.assertIs(view.network_view_refusal({"nodes": source["nodes"][:1]}, "owned", "Not allowed"), False)
        changed = deepcopy(source)
        changed["nodes"][1]["value"]["text"] = "Connected"
        self.assertIs(view.network_view_refusal(changed, "owned", "Not allowed"), False)
        changed["nodes"][1]["control_id"] = "foreign-status"
        changed["nodes"][1]["label"] = "Not allowed"
        self.assertIs(view.network_view_refusal(changed, "owned", "Not allowed"), False)

    def test_clipped_label_or_incomplete_full_text_cannot_supply_permission_evidence(self):
        permission = "This session is not allowed to change that profile. Complete the system authorization prompt and retry."
        source = status_source(permission, label=permission[:96])
        self.assertIs(view.network_view_refusal(source, "owned", permission), True)
        for value in (None, {}, {"kind": "text", "text": permission, "complete": False},
                      {"kind": "text", "text": permission}, {"kind": "text", "complete": True},
                      {"kind": "secret", "text": permission, "complete": True}):
            changed = deepcopy(source)
            changed["nodes"][1]["value"] = value
            with self.subTest(value=value):
                self.assertIsNone(view.network_view_refusal(changed, "owned", permission))
        changed = deepcopy(source)
        changed["nodes"][1]["label"] = permission
        changed["nodes"][1]["value"]["text"] = permission[:96]
        self.assertIs(view.network_view_refusal(changed, "owned", permission), False)

    def test_saved_feedback_requires_complete_text_for_the_same_current_profile(self):
        message = "Saved state updated. Connecting is a separate action."
        source = status_source(message)
        self.assertEqual(view.network_view_feedback(source, "owned"), message)
        self.assertIsNone(view.network_view_feedback(source, "foreign"))
        for value in (None, {}, {"kind": "text", "text": message, "complete": False},
                      {"kind": "text", "text": message}, {"kind": "secret", "text": message, "complete": True}):
            changed = deepcopy(source)
            changed["nodes"][1]["value"] = value
            with self.subTest(value=value):
                self.assertIsNone(view.network_view_feedback(changed, "owned"))
        source["nodes"][1]["value"]["text"] = "Still pending"
        self.assertNotEqual(view.network_view_feedback(source, "owned"), message)

    def test_unconfirmed_policy_or_changed_saved_content_cannot_prove_refusal(self):
        baseline = installed_record()
        for policy in ({"mode": "allow", "confirmed": True}, {"mode": "deny", "confirmed": False}, {}):
            value = deepcopy(baseline)
            value["policy"] = policy
            with self.subTest(policy=policy), self.assertRaises(ValueError):
                observation.require_refused(value, baseline, profile="dummy")
        value = deepcopy(baseline)
        value["policy"] = {"mode": "deny", "confirmed": True}
        value["profiles"]["dummy"]["version"] += 1
        with self.assertRaises(ValueError):
            observation.require_refused(value, baseline, profile="dummy")

    def test_refusal_requires_the_exact_unchanged_target_not_another_active_profile(self):
        baseline = installed_record()
        value = deepcopy(baseline)
        value["policy"] = {"mode": "deny", "confirmed": True}
        value["profiles"]["dummy"]["version"] += 1
        observation.require_refused(value, baseline, profile="credential")
        for key, changed in (("uuid", "foreign"), ("path", "/foreign"), ("version", 1), ("saved", False),
                             ("ipv4", {"method": "manual", "addresses": ["192.0.2.99/24"], "routes": []})):
            foreign = deepcopy(value)
            foreign["profiles"]["credential"][key] = changed
            with self.subTest(key=key), self.assertRaises(ValueError):
                observation.require_refused(foreign, baseline, profile="credential")
        for missing in ("current", "baseline", "both"):
            current, before = deepcopy(value), deepcopy(baseline)
            if missing != "baseline":
                del current["profiles"]["credential"]
            if missing != "current":
                del before["profiles"]["credential"]
            with self.subTest(missing=missing), self.assertRaises(ValueError):
                observation.require_refused(current, before, profile="credential")
        with self.assertRaises(ValueError):
            observation.require_refused(value, baseline, profile="foreign")

    def test_unproven_process_retirement_cannot_publish_successful_cleanup(self):
        # Lost/interrupted daemon retirement cannot be turned into a cleaned
        # fixture. The independently owned account policy is still removed.
        root, policy, request = self._cleanup_fixture(interface="synthetic-dummy", processes_retired=False)
        with mock.patch.object(service, "own", return_value=[1, 2]), \
                mock.patch.object(service, "run") as command, \
                mock.patch.object(service, "publish", create=True) as publish:
            with self.assertRaisesRegex(RuntimeError, "retirement is unproven"):
                service.cleanup(request, 0)
            command.assert_not_called()
            publish.assert_not_called()
        self.assertFalse(policy.exists())
        self.assertTrue(root.is_dir())

    def test_missing_foreign_or_replaced_link_cannot_supply_fixture_ownership(self):
        link = dummy_link()
        self.assertEqual(service.require_interface([link], "owned-dummy", ALLOCATION, index=7, phase="test"), 7)
        records = ([], [link, link], [dict(link, ifindex=8)], [dict(link, ifalias="foreign")],
                   [dict(link, ifname="foreign")], [dict(link, address="foreign")],
                   [dict(link, linkinfo={"info_kind": "veth"})], [dict(link, linkinfo=None)],
                   [{key: value for key, value in link.items() if key != "ifalias"}])
        for record in records:
            with self.subTest(record=record), mock.patch.object(service.sys, "stderr"), \
                    self.assertRaises(RuntimeError):
                service.require_interface(record, "owned-dummy", ALLOCATION, index=7, phase="test")

    def test_partial_alias_initialization_requires_the_atomic_creation_identity(self):
        link = {key: value for key, value in dummy_link().items() if key != "ifalias"}
        self.assertEqual(service.require_interface([link], "owned-dummy", ALLOCATION, index=7,
                                                   phase="test", require_alias=False), 7)
        changes = (("ifalias", "foreign"), ("ifindex", 8), ("address", "foreign"),
                   ("ifname", "foreign"), ("linkinfo", {"info_kind": "ether"}))
        for key, value in changes:
            with self.subTest(key=key), mock.patch.object(service.sys, "stderr"), self.assertRaises(RuntimeError):
                service.require_interface([dict(link, **{key: value})], "owned-dummy", ALLOCATION, index=7,
                                          phase="test", require_alias=False)

    def test_replaced_interface_is_retained_while_independent_owned_resources_retire(self):
        root, policy, request = self._cleanup_fixture(interface="owned-dummy", processes_retired=True,
                                                      interface_index="7")
        reply = mock.Mock(returncode=0, stdout=json.dumps([dummy_link(ifindex=8)]))
        with mock.patch.object(service, "own", return_value=[1, 2]), \
                mock.patch.object(service, "run", return_value=reply) as command, \
                mock.patch.object(service.sys, "stderr"), \
                mock.patch.object(service, "publish", create=True) as publish:
            with self.assertRaisesRegex(RuntimeError, "cleanup failed"):
                service.cleanup(request, 0)
            self.assertEqual(command.call_count, 1)
            self.assertEqual(command.call_args.args[0][-4:], ["link", "show", "dev", "owned-dummy"])
            publish.assert_not_called()
        self.assertFalse(policy.exists())
        self.assertFalse(root.exists())


class NetworkStorageBoundaryTests(unittest.TestCase):
    def test_only_the_exact_private_keyfile_directory_can_supply_stored_secret_evidence(self):
        root = Path('/owned-fixture')
        self.assertEqual(service.profile_storage_file(root, str(service.PROFILE_DIRECTORY / 'synthetic.nmconnection')),
                         root / 'nm/state/fixture-connections/synthetic.nmconnection')
        for filename in ('', 'synthetic.nmconnection', '/etc/NetworkManager/system-connections/synthetic',
                         '/run/NetworkManager/system-connections/synthetic', '/etc/netplan/synthetic.yaml',
                         str(service.PROFILE_DIRECTORY / '../synthetic'), str(service.PROFILE_DIRECTORY / 'nested/synthetic')):
            with self.subTest(filename=filename), self.assertRaises(RuntimeError):
                service.profile_storage_file(root, filename)

    @contextlib.contextmanager
    def wrapper(self, arguments=('generate',), *, configuration=None, root_metadata=None, executable_metadata=None,
                populated=False):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for relative in ('etc/netplan', 'lib/netplan', 'run/netplan'):
                (root / relative).mkdir(parents=True)
            if populated:
                atomic_file.write_text(root / 'etc/netplan/foreign.yaml', 'foreign')
            values = {'allocation': ALLOCATION, 'root': str(root), 'root_identity': [1, 2],
                      'executable': '/usr/libexec/netplan/generate', 'executable_identity': [3, 4]}
            values.update(configuration or {})
            root_metadata = root_metadata or SimpleNamespace(st_mode=stat.S_IFDIR | 0o700, st_uid=0, st_dev=1, st_ino=2)
            executable_metadata = executable_metadata or SimpleNamespace(
                st_mode=stat.S_IFREG | 0o755, st_uid=0, st_dev=3, st_ino=4)
            execute = mock.Mock(side_effect=SystemExit(0))
            with mock.patch.object(sys, 'argv', ['netplan', *arguments]), \
                    mock.patch.object(Path, 'lstat', return_value=root_metadata), \
                    mock.patch.object(service.os, 'getxattr', return_value=ALLOCATION.encode()), \
                    mock.patch.object(service.os, 'open', return_value=61), \
                    mock.patch.object(service.os, 'fstat', return_value=executable_metadata), \
                    mock.patch.object(service.os, 'set_inheritable'), mock.patch.object(service.os, 'close'), \
                    mock.patch.object(service.os, 'execve', execute):
                yield lambda: exec(compile(service.netplan_wrapper(values), '<netplan-wrapper>', 'exec'), {}), execute, values

    def test_generator_dispatch_pins_real_executable_and_private_root_with_clean_environment(self):
        with self.wrapper() as (run, execute, configuration):
            with self.assertRaises(SystemExit):
                run()
            descriptor, argv, environment = execute.call_args.args
            self.assertEqual(descriptor, 61)
            self.assertEqual(argv, ['/usr/libexec/netplan/generate', '--root-dir', configuration['root']])
            self.assertEqual(environment, {'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'LANG': 'C.UTF-8', 'LC_ALL': 'C.UTF-8'})

    def _assert_wrapper_refused(self, *args, **kwargs):
        with self.wrapper(*args, **kwargs) as (run, execute, _values):
            with self.assertRaises(RuntimeError):
                run()
            execute.assert_not_called()

    def test_wrong_generator_arguments_or_foreign_executable_never_dispatch(self):
        for arguments in ((), ('apply',), ('generate', '--root-dir', '/'), ('generate', '--mapping', 'foreign')):
            with self.subTest(arguments=arguments):
                self._assert_wrapper_refused(arguments)
        for configuration in ({'executable': None}, {'executable': 'netplan'}, {'executable_identity': [3, 5]}):
            with self.subTest(configuration=configuration):
                self._assert_wrapper_refused(configuration=configuration)
        for uid, mode in ((1, stat.S_IFREG | 0o755), (0, stat.S_IFREG | 0o777),
                          (0, stat.S_IFDIR | 0o755), (0, stat.S_IFREG | 0o600)):
            metadata = SimpleNamespace(st_uid=uid, st_mode=mode, st_dev=3, st_ino=4)
            with self.subTest(uid=uid, mode=mode):
                self._assert_wrapper_refused(executable_metadata=metadata)

    def test_foreign_or_populated_generator_root_never_dispatches(self):
        for configuration in ({'root_identity': [1, 3]}, {'allocation': 'foreign'}):
            with self.subTest(configuration=configuration):
                self._assert_wrapper_refused(configuration=configuration)
        self._assert_wrapper_refused(populated=True)


class NetworkProbePublicationTests(unittest.TestCase):
    # Reuse the existing native pipe/process-custody harness without importing
    # its TestCase into this module's discoverable test classes.
    setUp = probe_harness.GuestProbeWireContracts.setUp
    spawn = probe_harness.GuestProbeWireContracts.spawn

    def test_extended_owner_accepts_more_than_128_acknowledged_records(self):
        child, pipe, budget, _root = self.spawn(
            "for ordinal in range(160): publish({'ordinal': ordinal})",
            publication_limit=MAX_PUBLICATION_LIMIT)
        owner = GuestProbeProcess(None, None, "pass", (), allocation=probe_harness.ALLOCATION,
                                  publication_limit=MAX_PUBLICATION_LIMIT)
        owner.pipe = pipe
        deadline = Deadline.after(30)
        held = owner._read(deadline)
        pipe.write({'release': owner.allocation, 'invocation': held['invocation']}, budget)
        for ordinal in range(160):
            record = owner._read(deadline)
            self.assertEqual(record['payload'], {'ordinal': ordinal})
            pipe.write({'ack': record['sequence'], 'allocation': owner.allocation}, budget)
        terminal = owner._read(deadline)
        self.assertEqual((terminal['state'], terminal['success']), ('terminal', True))
        pipe.write({'ack': terminal['sequence'], 'allocation': owner.allocation}, budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 0)

    def test_default_wrapper_and_reader_keep_the_128_publication_bound(self):
        owner = GuestProbeProcess(None, None, "pass", (), allocation=probe_harness.ALLOCATION)
        self.assertEqual(owner.publication_limit, 128)
        child, pipe, budget, _root = self.spawn("for ordinal in range(128): publish({'ordinal': ordinal})")
        held = pipe.read(budget)
        pipe.write({'release': owner.allocation, 'invocation': held['invocation']}, budget)
        for sequence in range(2, 129):
            record = pipe.read(budget)
            self.assertEqual(record['sequence'], sequence)
            pipe.write({'ack': sequence, 'allocation': owner.allocation}, budget)
        self.assertEqual(child.wait(timeout=budget.remaining()), 1)
        self.assertEqual(child.stdout.read(), b'')
        owner.sequence = 128
        owner.pipe = mock.Mock(read=mock.Mock(return_value=dict(held, sequence=129)))
        with self.assertRaises(ProbeFailure):
            owner._read(Deadline.after(30))

    def test_invalid_limits_are_rejected_before_wrapper_startup(self):
        for limit in (False, True, 0, -1, 1.0, "128", None, 1 << 64):
            with self.subTest(limit=limit):
                with self.assertRaises(ValueError):
                    GuestProbeProcess(None, None, "pass", (), publication_limit=limit)
                child, _pipe, budget, root = self.spawn("raise AssertionError('payload ran')", publication_limit=limit)
                self.assertEqual(child.wait(timeout=budget.remaining()), 1)
                self.assertEqual(child.stdout.read(), b'')
                self.assertIn(b'invalid probe publication limit', child.stderr.read())
                self.assertTrue((root / 'permit').exists())
                self.assertEqual((root / 'cgroup.kill').read_bytes(), b'')

    def test_reader_enforces_the_exact_admitted_limit_including_64_bit_ceiling(self):
        record = {'schema': 1, 'allocation': probe_harness.ALLOCATION, 'session': None,
                  'invocation': 'b' * 32, 'pid': 7, 'start_ticks': 17,
                  'parent_pid': 1, 'parent_start_ticks': 1, 'state': 'record', 'payload': {}}
        for limit in (1, MAX_PUBLICATION_LIMIT):
            with self.subTest(limit=limit):
                owner = GuestProbeProcess(None, None, "pass", (), allocation=probe_harness.ALLOCATION,
                                          publication_limit=limit)
                owner.sequence = limit - 1
                owner.pipe = mock.Mock(read=mock.Mock(return_value=dict(record, sequence=limit)))
                owner._read(Deadline.after(30))
                owner.pipe.read.return_value = dict(record, sequence=limit + 1)
                with self.assertRaises(ProbeFailure):
                    owner._read(Deadline.after(30))


if __name__ == "__main__":
    unittest.main()
