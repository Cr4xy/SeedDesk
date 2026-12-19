"""Ubuntu profile and installer fixtures; these tests never boot a guest."""

import base64
import copy
import hashlib
import json
import os
import shlex
import subprocess
from unittest.mock import patch

import atomic_file
import desktop_checks
import execution
import footprint
import fresh_install
import guest_profiles
import ubuntu_install
from fixture_support import (
    FootprintTestCase,
    admitted_main_env,
    content_record,
    control_evidence_snapshots,
    dir_record,
    file_record,
    symlink_record,
    write_stubs,
    write_tree,
)


def control_evidence():
    # Replay the selected measured state under today's explicit policy. The
    # source capture's version remains recorded in the fixture itself.
    return control_evidence_snapshots("ubuntu_control_evidence.json", profile="ubuntu")


class UbuntuProfileTests(FootprintTestCase):
    def test_desktop_pin_and_shared_package_flow(self):
        profile = guest_profiles.UBUNTU
        self.assertEqual(guest_profiles.PROFILES["ubuntu"], profile)
        self.assertEqual(profile.package_backend, "dpkg")
        self.assertEqual(profile.installer, "subiquity")
        self.assertEqual(profile.display_manager, "gdm")
        self.assertTrue(profile.uefi)
        self.assertTrue(profile.supports_uninstall)
        self.assertEqual(profile.stock_steps[:-1], guest_profiles.MINT.stock_steps)
        self.assertEqual(profile.stock_steps[-1][1], "stock-fwupd")
        self.assertEqual(profile.probe_packages, guest_profiles.MINT.probe_packages)
        self.assertEqual(profile.package_review_steps, guest_profiles.MINT.package_review_steps)
        self.assertEqual(profile.iso_sha256, "d7fe3d6a0419667d2f8eff12796996328daa2d4f90cd9f87aa9371b362f987bf")
        self.assertEqual(profile.login_screen_keys, (("ret",),))

    def test_answers_embed_verified_setup_and_use_the_desktop_installer(self):
        key = b"ssh-ed25519 Zml4dHVyZQ== fixture\n"
        payload = fresh_install.installer_payloads(guest_profiles.UBUNTU, key, 256)
        config = json.loads(payload["user-data"].decode().split("\n", 1)[1])["autoinstall"]
        self.assertEqual(config["source"], {"id": "ubuntu-desktop", "search_drivers": False})
        self.assertFalse(config["refresh-installer"]["update"])
        self.assertEqual(config["storage"]["layout"]["match"], {"path": "/dev/vda"})
        self.assertEqual(config["identity"]["username"], "seedtest")
        self.assertEqual(config["ssh"]["authorized-keys"], [key.decode().strip()])
        self.assertEqual(config["shutdown"], "poweroff")
        words = shlex.split(config["late-commands"][0])
        self.assertEqual(base64.b64decode(words[2]), payload["ubuntu-setup.sh"])
        self.assertIn(hashlib.sha256(payload["ubuntu-setup.sh"]).hexdigest(), config["late-commands"][1])
        self.assertIn(ubuntu_install.FAILED, config["error-commands"][-1])
        result = subprocess.run(["sh", "-n"], input=payload["ubuntu-setup.sh"], capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr.decode())

    def test_boot_uses_nocloud_and_refuses_a_source_not_on_the_iso(self):
        boot = self.temp_dir()
        atomic_file.write_text(boot / "install-sources.yaml", "- id: ubuntu-desktop\n  name: Desktop\n")
        args = fresh_install.installer_boot_arguments(guest_profiles.UBUNTU, boot, {}, 1234)
        self.assertIn("autoinstall", args)
        self.assertIn("ds=nocloud-net;s=http://10.0.2.2:1234/", args)
        self.assertIn("console=ttyS0,115200", args)
        atomic_file.write_text(boot / "install-sources.yaml", "- id: ubuntu-server\n")
        with self.assertRaisesRegex(ValueError, "does not declare"):
            fresh_install.installer_boot_arguments(guest_profiles.UBUNTU, boot, {}, 1234)
        with self.assertRaisesRegex(ValueError, "public key"):
            ubuntu_install.payloads(b"not a key", "ubuntu-desktop")

    def test_late_setup_works_before_cloud_init_creates_the_account(self):
        root = self.temp_dir()
        target = write_tree(root / "target", {
            "etc/gdm3/custom.conf": "[daemon]\nAutomaticLoginEnable=false\n[security]\nDisallowTCP=true\n",
        })
        config = target / "etc/gdm3/custom.conf"
        tools = write_stubs(root / "bin", {
            "curtin": '#!/bin/sh\nprintf "%s\\n" "$*" >> "$CURTIN_CALLS"\n',  # atomic-write: exempt command trace is read only after the subprocess exits
        })
        console, calls = root / "serial.log", root / "curtin.log"
        environment = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"], CURTIN_CALLS=str(calls))
        script = ubuntu_install.setup_script(str(target), str(console)).encode()
        result = subprocess.run(["sh"], input=script, env=environment, capture_output=True)
        self.assertEqual(result.returncode, 0, console.read_text())
        self.assertFalse((target / "home/seedtest").exists())
        self.assertIn("AutomaticLogin=seedtest", config.read_text())
        self.assertIn("DisallowTCP=true", config.read_text())
        self.assertEqual(calls.read_text().splitlines(), [
            f"in-target --target={target} -- update-grub",
            f"in-target --target={target} -- systemctl enable ssh.service"])
        self.assertIn("\n" + ubuntu_install.READY + "\n", console.read_text())
        config.unlink()
        result = subprocess.run(["sh"], input=script, env=environment, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("\n" + ubuntu_install.FAILED + "installer-setup:", console.read_text())

    def test_gdm_preparation_retains_settings_and_selects_seeddesk(self):
        root = write_tree(self.temp_dir(), {
            "etc/gdm3/custom.conf": "[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=seedtest\nTimedLoginEnable=true\nWaylandEnable=true\n[security]\nDisallowTCP=true\n",
        })
        config = root / "etc/gdm3/custom.conf"
        changed = desktop_checks.prepare_gdm(root, "seedtest", "seeddesk",
                                              guest_profiles.UBUNTU.display_manager_configuration)
        self.assertIn("etc/gdm3/custom.conf", changed)
        self.assertIn("#AutomaticLoginEnable=true", config.read_text())
        self.assertIn("#TimedLoginEnable=true", config.read_text())
        self.assertIn("WaylandEnable=true", config.read_text())
        record = root / "var/lib/AccountsService/users/seedtest"
        self.assertIn("Session=seeddesk", record.read_text())
        self.assertIn("XSession=seeddesk", record.read_text())
        self.assertEqual(record.stat().st_mode & 0o777, 0o600)
        self.assertEqual(desktop_checks.prepare_gdm(root, "seedtest", "seeddesk",
                                                    guest_profiles.UBUNTU.display_manager_configuration), [])

    def test_ubuntu_expectations_do_not_inherit_mint_only_residue(self):
        rules = footprint.EXPECTED_BY_PROFILE["ubuntu"]
        self.assertFalse(any(rule.pattern.startswith("/home/seedtest/.linuxmint") for rule in rules))
        self.assertFalse(any(rule.condition == "touchegg-lock" for rule in rules))
        self.assertTrue(any(rule.condition == "live-host-kernel" for rule in rules))

    def test_recorded_gnome_control_churn_leaves_snapd_unclassified(self):
        before, *observations = control_evidence()
        for after in observations:
            with self.subTest(stage=after["label"]):
                verdict = self.result(before, after)
                self.assertTrue(verdict["complete"])
                self.assertEqual({(row["section"], row["key"]) for row in verdict["unexpected"]},
                                 set() if after["label"] == "after-control-idle" else {("files", "/var/lib/snapd/state.json")})

    def test_gnome_rules_preserve_provenance_metadata_and_failure_detection(self):
        before, _, after, _ = control_evidence()
        cases = [
            ("files", "/home/seedtest/.local/share/gvfs-metadata/root", {"mode": "0666"}),
            ("files", "/home/seedtest/.config/tiling-assistant/tiledSessionRestore.json", {"sha256": "other"}),
            ("runtime_user_units", "app-gnome-im\\x2dlaunch-1810.scope", {"active": "failed", "sub": "failed"}),
            ("runtime_system_units", "systemd-timedated.service", {"active": "failed", "sub": "failed"}),
        ]
        for section, key, changed in cases:
            with self.subTest(key=key):
                altered = copy.deepcopy(after)
                altered[section][key].update(changed)
                self.assertIn(key, self.unexpected_keys(before, altered))
        for path, key in (("/etc/xdg/autostart/im-launch.desktop", "app-gnome-im\\x2dlaunch-1810.scope"),
                          ("/usr/lib/systemd/system/systemd-timedated.service", "systemd-timedated.service")):
            with self.subTest(provenance=path):
                altered = copy.deepcopy(after)
                altered["files"][path]["sha256"] = "modified"
                self.assertIn(key, self.unexpected_keys(before, altered))

    def test_boot_rounding_requires_a_reboot_all_aliases_and_one_thread_only(self):
        before, _, _, after = control_evidence()
        for change in ("same-boot", "larger-change", "broken-alias"):
            with self.subTest(change=change):
                altered = copy.deepcopy(after)
                if change == "same-boot":
                    altered["boot_id"] = before["boot_id"]
                elif change == "larger-change":
                    altered["sysctl"]["kernel.threads-max"]["value"] = "112952"
                    for name in footprint.NAMESPACE_LIMITS:
                        altered["sysctl"][name]["value"] = "56476"
                else:
                    altered["sysctl"][footprint.NAMESPACE_LIMITS[0]]["value"] = "56473"
                self.assertIn("kernel.threads-max", self.unexpected_keys(before, altered))

    def test_snapd_boot_state_checks_all_other_content_and_exact_timing_pruning(self):
        before, _, after, _ = control_evidence()
        # The real control changed just these boot IDs and pruned timings.
        # Minimal documents keep the remaining state explicit for mutations.
        document = {"data": {"ensure-boot-ok-boot-id": before["boot_id"],
                    "fde-repair-state": {"boot-id": before["boot_id"], "status": "unchanged"},
                    "timings": [{"task": 42}, {"task": 44}, {"task": 45}],
                    "snaps": {"example": {"revision": 1}}, "config": {"setting": True}},
                    "tasks": {"1": "done"}, "changes": {"1": "done"}, "notices": [{"id": "3"}, {"id": "4"}]}
        before["captured_at"], after["captured_at"] = "2026-10-08T12:00:00+00:00", "2026-10-08T13:00:00+00:00"
        started = {"tags": {"startup": "load-state"}, "start-time": "2026-10-08T12:30:00.123456789Z"}
        finished = {"ready-time": "2026-10-07T12:59:59.999999999Z", "task-ids": ["40", "41"]}
        updated = copy.deepcopy(document)
        updated["data"]["ensure-boot-ok-boot-id"] = updated["data"]["fde-repair-state"]["boot-id"] = after["boot_id"]
        updated["notices"].reverse()  # snapd saves them in no fixed order.
        updated["data"]["timings"] = [*updated["data"]["timings"][1:], started]
        # snapd drops this change and its two tasks a day after it finished.
        document["changes"]["2"] = finished
        document["tasks"].update({"40": {"change": "2"}, "41": {"change": "2"}})
        path = "/var/lib/snapd/state.json"
        before["files"][path] = content_record(json.dumps(document), mode="0600")
        after["files"][path] = content_record(json.dumps(updated), mode="0600")
        self.assertNotIn(path, self.unexpected_keys(before, after))
        mutations = [
            lambda data: data["data"]["snaps"]["example"].update(revision=2),
            lambda data: data["data"]["config"].update(setting=False),
            lambda data: data["data"]["fde-repair-state"].update(status="changed"),
            lambda data: data["tasks"].update({"2": "done"}),
            lambda data: data["data"].update({"ensure-boot-ok-boot-id": before["boot_id"]}),
            lambda data: data["data"]["timings"].append({"task": 46}),
            lambda data: data["data"]["timings"].append({**started, "tags": {"change-id": "9", "startup": "x"}}),
            lambda data: data["data"]["timings"].append({**started, "start-time": "2026-10-08T11:59:59Z"}),
            lambda data: data["notices"].pop(),
            lambda data: data["changes"].clear(),
            lambda data: data["tasks"].clear(),
            lambda data: data["tasks"].update({"40": {"change": "2"}}),
        ]
        for index, mutate in enumerate(mutations):
            with self.subTest(mutation=index):
                changed = copy.deepcopy(updated)
                mutate(changed)
                candidate = copy.deepcopy(after)
                candidate["files"][path] = content_record(json.dumps(changed), mode="0600")
                self.assertIn(path, self.unexpected_keys(before, candidate))
        for name, change in (("unfinished", {"ready-time": None}), ("recent", {"ready-time": "2026-10-07T13:00:01Z"}),
                             ("foreign task", {"task-ids": ["40", "41", "1"]})):
            with self.subTest(pruned=name):
                altered, baseline = copy.deepcopy(document), copy.deepcopy(before)
                altered["changes"]["2"].update(change)
                baseline["files"][path] = content_record(json.dumps(altered), mode="0600")
                self.assertIn(path, self.unexpected_keys(baseline, after))
        candidate = copy.deepcopy(after)
        candidate["files"][path]["sha256"] = "mismatched evidence"
        self.assertIn(path, self.unexpected_keys(before, candidate))
        candidate = copy.deepcopy(after)
        candidate["boot_id"] = before["boot_id"]
        self.assertIn(path, self.unexpected_keys(before, candidate))

    def test_a_reboot_may_renumber_the_same_disks_one_for_one(self):
        before, _, after, _ = control_evidence()
        plugged = {"load": "loaded", "active": "active", "sub": "plugged"}
        def unit(number):
            return f"dev-disk-by\\x2ddiskseq-{number}.device"
        for section in ("runtime_system_units", "runtime_user_units"):
            for data, number in ((before, 21), (after, 22)):
                data[section].update({unit(number): dict(plugged), unit(9): dict(plugged), "dev-loop3.device": dict(plugged)})
        self.assertFalse({unit(21), unit(22)} & self.unexpected_keys(before, after))
        for name, mutate, expected in (
                ("same boot", lambda data: data.update(boot_id=before["boot_id"]), {unit(21), unit(22)}),
                ("extra number", lambda data: data["runtime_system_units"].update({unit(23): dict(plugged)}), {unit(21), unit(22), unit(23)}),
                ("extra disk", lambda data: data["runtime_system_units"].update({"dev-loop4.device": dict(plugged)}),
                 {unit(21), unit(22), "dev-loop4.device"}),
                ("failed", lambda data: data["runtime_system_units"][unit(22)].update(active="failed"), {unit(22)})):
            with self.subTest(change=name):
                candidate = copy.deepcopy(after)
                mutate(candidate)
                self.assertLessEqual(expected, self.unexpected_keys(before, candidate))

    def test_stock_desktop_and_package_hook_writes_need_their_baseline_source(self):
        # Measured by a stock Ubuntu control without SeedDesk; the package hooks by an installation run.
        user = {"uid": 1000, "gid": 1000}
        esm = "/var/lib/ubuntu-advantage/apt-esm/var/cache/apt/pkgcache.bin"
        listing = "/var/lib/ubuntu-advantage/apt-esm/var/lib/apt/lists/esm.ubuntu.com_apps_ubuntu_dists_noble-apps-updates_InRelease"
        updates = "/var/lib/update-notifier/updates-available"
        esm_hook, notifier_hook = "/etc/apt/apt.conf.d/20apt-esm-hook.conf", "/etc/apt/apt.conf.d/99update-notifier"
        tracker = footprint.GNOME_TRACKER_ROOT + "meta.db-wal"
        tags, record = footprint.NAUTILUS_TAGS, footprint.ACCOUNTS_SERVICE_RECORD
        snap, timer = footprint.FIRMWARE_UPDATER_DATA, footprint.FIRMWARE_UPDATER_TIMER
        mount = "run-snapd-ns-firmware\\x2dupdater.mnt.mount"
        before, after = self.pair("after-uninstall", profile="ubuntu")
        for data in (before, after):
            data["files"].update({tags: file_record(**user), esm_hook: file_record(), notifier_hook: file_record()})
            data["global_user_units"][timer] = {"state": "enabled", "preset": "enabled"}
        for path in (esm, listing, updates):
            before["files"][path], after["files"][path] = file_record(), file_record(sha256="refreshed", size=9)
        before["files"][tracker], after["files"][tracker] = file_record(**user), file_record(**user, sha256="indexed", size=0)
        before["files"][record], after["files"][record] = file_record(), file_record(mode="0600")
        after["files"].update({tags + "-shm": file_record(**user), tags + "-wal": file_record(**user),
                               snap: dir_record(**user), snap + "/current": symlink_record("167", **user)})
        after["runtime_system_units"][mount] = {"load": "loaded", "active": "active", "sub": "mounted"}
        self.assertPasses(before, after)
        for name, mutate, expected in (
                ("changed esm hook", lambda b, a: a["files"][esm_hook].update(sha256="edited"), {esm_hook, esm, listing}),
                ("changed notifier hook", lambda b, a: a["files"][notifier_hook].update(sha256="edited"), {notifier_hook, updates}),
                ("writable cache", lambda b, a: a["files"][esm].update(mode="0666"), {esm}),
                ("account content", lambda b, a: a["files"][record].update(sha256="edited"), {record}),
                ("readable account", lambda b, a: b["files"][record].update(mode="0600") or a["files"][record].update(mode="0644"), {record}),
                ("no tag database", lambda b, a: b["files"].pop(tags), {tags, tags + "-shm", tags + "-wal"}),
                ("foreign side file", lambda b, a: a["files"][tags + "-wal"].update(uid=0), {tags + "-wal"}),
                ("disabled timer", lambda b, a: b["global_user_units"][timer].update(state="disabled"), {timer, snap, snap + "/current", mount}),
                ("root in snap data", lambda b, a: a["files"][snap + "/current"].update(uid=0), {snap + "/current"}),
                ("another snap", lambda b, a: a["files"].update({snap + "-other": dir_record(**user)}), {snap + "-other"}),
                ("failed mount", lambda b, a: a["runtime_system_units"][mount].update(active="failed"), {mount}),
                ("new index", lambda b, a: b["files"].pop(tracker), {tracker})):
            with self.subTest(change=name):
                old, new = copy.deepcopy(before), copy.deepcopy(after)
                mutate(old, new)
                self.assertEqual(self.unexpected_keys(old, new), expected)

    def test_the_fingerprint_state_rule_has_its_unit_evidence(self):
        for profile, rules in footprint.EXPECTED_BY_PROFILE.items():
            if any(rule.condition == "fprintd-state-mode" for rule in rules):
                with self.subTest(profile=profile):
                    self.assertIn(footprint.FPRINTD_UNIT, footprint.BOUNDED_FILE_EVIDENCE[profile])

    def test_network_boot_rounding_preserves_outer_limits_formula_and_correlation(self):
        before, _, after, _ = control_evidence()
        names = ("net.ipv4.tcp_mem", "net.ipv4.udp_mem")
        for data, middle in ((before, (252658, 505317)), (after, (252659, 505318))):
            for name, limit in zip(names, middle):
                data["sysctl"][name] = {"value": f"{limit // 4 * 3}\t{limit}\t{limit // 4 * 6}"}
        self.assertFalse(set(names) & self.unexpected_keys(before, after))
        for value in ("1 2 3", "189492 252660 378984", "189493 252659 378986"):
            with self.subTest(value=value):
                candidate = copy.deepcopy(after)
                candidate["sysctl"][names[0]]["value"] = value
                self.assertIn(names[0], self.unexpected_keys(before, candidate))
        candidate = copy.deepcopy(after)
        candidate["boot_id"] = before["boot_id"]
        self.assertIn(names[0], self.unexpected_keys(before, candidate))

    def test_host_refusal_has_reserved_status_and_a_terminal_summary(self):
        root = self.temp_dir()
        with admitted_main_env(patch_run=False, patch_base=True,
                               disk_preflight_side_effect=execution.HostUnavailable("no disk space"),
                               extra=(patch.object(execution, "cleanup_stopped"),)) as mocks:
            status = fresh_install.main(["--admitted", "--distro", "ubuntu", "--cache", str(root / "cache"),
                                         "--artifacts", str(root / "report"), "base"])
        self.assertEqual(status, 78)
        summary = json.loads((root / "report/summary.json").read_text())
        self.assertEqual(summary["exit_status"], 78)
        self.assertEqual(summary["profile"], "ubuntu")
        self.assertIn("SeedDesk host unusable", summary["error"])
        self.assertIsNotNone(summary["finished_at"])
        mocks.base.assert_not_called()
