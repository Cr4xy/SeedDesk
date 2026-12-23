"""Synthetic footprint and collector tests; these never start a VM."""

import ast
from contextlib import chdir, closing, nullcontext, ExitStack
import copy
from dataclasses import asdict as dataclasses_asdict, replace
import errno
import gzip
import hashlib
import io
import itertools
import json
import os
import shlex
import sqlite3
import stat
import struct
import subprocess
from pathlib import Path
from types import SimpleNamespace
import tempfile
import sys
import unittest
from unittest.mock import Mock, patch

import footprint
import footprint_collect
import fresh_install
import desktop_checks
import guest_profiles
import probe_packages
import runtime_probe
import atomic_file
import package_guest
import package_scenarios
import recovery_guest
import recovery_scenarios
import stock_holds
import update_guest
import update_scenarios
from fixture_support import (
    BOOT_ID,
    FootprintTestCase,
    FreshInstallTestCase,
    admitted_main_env,
    admitted_sds,
    base_install_env,
    collector_snapshot_env,
    content_record,
    dir_record,
    empty_calendar,
    file_record,
    host_trusted_file_env,
    make_guest,
    make_proc_entry,
    runtime_locations_env,
    seeddesk_profiles,
    snapshot,
    stock_read,
    symlink_record,
    write_json,
    write_stubs,
    write_tree,
)

# Hand-recorded schema facts from the pinned installer, not the moving branch:
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/args.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/hardware.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/bootloader.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/device.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/profile.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/locale.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/mirrors.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/network.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/application.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/lib/models/users.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/default_profiles/profile.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/default_profiles/desktop.py
# https://github.com/archlinux/archinstall/blob/3.0.9/archinstall/default_profiles/desktops/plasma.py
# Profile names and flags can be silently ignored by 3.0.9, so validate those
# as well as the enums that raise ValueError. Free strings/lists/bools below
# pin our intended recipe; they are not additional upstream enums.
ARCHINSTALL_309 = {
    "bootloader": {"Systemd-boot", "Grub", "Efistub", "Limine"},
    "gfx_driver": {"All open-source", "AMD / ATI (open-source)", "Intel (open-source)",
                   "Nvidia (open kernel module for newer GPUs, Turing+)",
                   "Nvidia (open-source nouveau driver)", "Nvidia (proprietary)",
                   "VirtualBox (open-source)"},
    "greeter": {"lightdm-gtk-greeter", "lightdm-slick-greeter", "sddm", "gdm", "ly"},
    "profile": {"main": "Desktop", "details": ["KDE Plasma"]},
    "config_type": {"default_layout", "manual_partitioning", "pre_mounted_config"},
    "status": {"existing", "modify", "delete", "create"},
    "type": {"boot", "primary", "unknown"},
    "fs_type": {"btrfs", "ext2", "ext3", "ext4", "f2fs", "fat12", "fat16", "fat32",
                "ntfs", "xfs", "linux-swap", "crypto_LUKS"},
    "flags": {"boot", "bls_boot", "esp", "linux-home", "swap"},
    "units": {"B", "kB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB", "KiB", "MiB",
              "GiB", "TiB", "PiB", "EiB", "ZiB", "YiB", "sectors"},
    "network_type": {"iso", "nm", "manual"},
    "audio": {"No audio server", "pipewire", "pulseaudio"},
    "scalars": {"archinstall-language": "English", "hostname": "seeddesk-fresh",
                "kernels": ["linux"], "packages": ["openssh", "sudo", "python", "xorg-server"],
                "services": ["sshd"], "ntp": True, "swap": True, "timezone": "UTC", "version": "3.0.9"},
    "locale_config": {"kb_layout": "us", "sys_enc": "UTF-8", "sys_lang": "en_US"},
    "mirror_config": {"mirror_regions": {}, "custom_servers": [
        {"url": "https://archive.archlinux.org/repos/2026/10/05/$repo/os/$arch"}],
        "optional_repositories": [], "custom_repositories": []},
    "credentials": {"users": [{"username": "seedtest", "!password": "Test123", "sudo": True, "groups": ["wheel"]}]},
}


class ComparisonTests(FootprintTestCase):
    def test_compare_detects_state_changes_and_ignores_non_state_metadata(self):
        before, after = snapshot("stock"), snapshot("installed")
        before["files"] = {"/etc/old": file_record(), "/etc/policy": file_record(),
                           "/etc/unit": symlink_record("/dev/null"), "/opt/object": dir_record(mode="0644"),
                           "/usr/bin/program": file_record(), "/opt": file_record(type="directory", sha256=None, size=4096),
                           "/opt/file": file_record()}
        after["files"] = {"/opt/new": file_record(), "/etc/policy": file_record(mode="0600", uid=1000, sha256="new"),
                          "/etc/unit": symlink_record("/usr/lib/systemd/system/unit"), "/opt/object": file_record(),
                          "/usr/bin/program": file_record(hash_hint=[9, 8, 3, 6, 5]),
                          "/opt": file_record(type="directory", sha256=None, size=8192), "/opt/file": file_record(size=4)}
        after.update(captured_at="later", hashes={"read": 100, "reused": 200})
        before["global_user_units"]["pulseaudio.service"] = {"state": "enabled", "preset": "enabled"}
        after["global_user_units"]["pulseaudio.service"] = {"state": "masked", "preset": "enabled"}
        before["packages"]["a:amd64"], after["packages"]["a:amd64"] = {"version": "1"}, {"version": "2"}
        before["apt_auto"]["a"], after["apt_manual"]["a"] = True, True
        for section in footprint.SECTIONS[1:]:
            after[section]["probe-key"] = {"value": "new"}
        changes = footprint.compare(before, after)["changes"]
        files = changes["files"]
        self.assertEqual((list(files["added"]), list(files["removed"])), (["/opt/new"], ["/etc/old"]))
        self.assertEqual(set(files["changed"]), {"/etc/policy", "/etc/unit", "/opt/object", "/opt/file"})
        self.assertEqual((files["changed"]["/etc/policy"]["after"]["mode"], files["changed"]["/etc/policy"]["after"]["uid"],
                          files["changed"]["/etc/policy"]["after"]["sha256"]), ("0600", 1000, "new"))
        self.assertIn("pulseaudio.service", changes["global_user_units"]["changed"])
        self.assertIn("a:amd64", changes["packages"]["changed"])
        self.assertEqual((changes["apt_auto"]["removed"], changes["apt_manual"]["added"]["a"]), ({"a": True}, True))
        for section in footprint.SECTIONS[1:]:
            self.assertEqual(changes[section]["added"]["probe-key"], {"value": "new"})
        # Directory uid changes remain visible while return to baseline has an empty diff.
        before2, after2 = snapshot("before"), snapshot("after")
        before2["files"]["/opt"] = file_record(type="directory", sha256=None, size=4096)
        after2["files"]["/opt"] = file_record(type="directory", sha256=None, size=8192, uid=1000)
        self.assertIn("/opt", footprint.compare(before2, after2)["changes"]["files"]["changed"])
        baseline, running, uninstalled = snapshot("stock"), snapshot("running"), snapshot("after-uninstall")
        running["files"]["/etc/systemd/system/seeddesk.service"] = file_record()
        self.assertIn("/etc/systemd/system/seeddesk.service", footprint.compare(running, uninstalled)["changes"]["files"]["removed"])
        self.assertFalse(any(any(c.values()) for c in footprint.compare(baseline, uninstalled)["changes"].values()))

    def test_filtered_names_completeness_report_and_incompatible_snapshots(self):
        before, after = snapshot("before"), snapshot("after")
        before["filtered_entries"]["/var/log/old"] = {"filter": "/var/log"}
        after["filtered_entries"].update({"/var/log/new": {"filter": "/var/log"},
                                          "/var/lib/systemd/timers/stamp-seeddesk.timer": {"filter": "/var/lib/systemd/timers"}})
        after["filters"][0]["hidden_entries"] = 27
        diff = footprint.compare(before, after)
        report = footprint.render(diff)
        self.assertIn("/var/log/old", diff["changes"]["filtered_entries"]["removed"])
        self.assertIn("/var/log/new", report)
        self.assertIn("0 -> 27", report)
        for rule in footprint.NOISE_FILTERS:
            self.assertIn(rule.pattern, report)
            self.assertIn(rule.reason, report)
        self.assertEqual([entry["key"] for entry in footprint.classify_uninstall(diff)["unexpected"]],
                         ["/var/lib/systemd/timers/stamp-seeddesk.timer"])
        after["errors"] = [{"key": "/etc/secret", "error": "permission denied"}]
        err_diff = footprint.compare(before, after)
        self.assertFalse(err_diff["complete"])
        self.assertIn("permission denied", footprint.render(err_diff))
        after["errors"], after["complete"] = [], False
        self.assertFalse(footprint.compare(before, after)["complete"])
        for mutation in (lambda d: d.update(schema=99), lambda d: d.update(schema=4), lambda d: d.update(schema=2),
                         lambda d: d["coverage"].update(roots=["/etc"]), lambda d: d.pop("packages"),
                         lambda d: d.pop("autoremove_candidates"), lambda d: d.pop("anacron_jobs"), lambda d: d.pop("boot_id")):
            b, a = snapshot("before"), snapshot("after")
            mutation(a)
            with self.assertRaises(ValueError):
                footprint.compare(b, a)

    def test_filter_anchoring_quota_counters_retained_builds_and_hash_reuse(self):
        self.assertIsNotNone(footprint.filter_index("files", "/var/lib/apt/lists/partial/index"))
        for section, key in (
            ("files", "/var/lib/apt/lists-other"), ("files", "/var/lib/seeddesk/performance/current.json"),
            ("files", "/etc/systemd/user/pulseaudio.service.d/seeddesk.conf"),
            ("sysctl", "kernel.random.write_wakeup_threshold"), ("sysctl", "kernel.task_delayacct"), ("sysctl", "kernel.sysrq"),
            ("sysctl", "fs.inotify.max_user_instances"), ("runtime_system_units", "seeddesk.automount"),
        ):
            self.assertIsNone(footprint.filter_index(section, key))
        for unit in ("proc-sys-fs-binfmt_misc.mount", "proc-sys-fs-binfmt_misc.automount"):
            self.assertIsNotNone(footprint.filter_index("runtime_system_units", unit))
        with self.assertRaises(ValueError):
            footprint.filter_report([])
        for profile in ("mint", "arch"):
            for key in footprint.QUOTA_ACTIVITY_COUNTERS:
                self.assertIsNone(footprint.filter_index("sysctl", key))
                for new, verdict in (("57", "passed"), ("0", "passed"), ("-1", "failed"), ("bad", "failed")):
                    b, a = snapshot("before-dependencies"), snapshot("after-uninstall")
                    b["guest_profile"] = a["guest_profile"] = profile
                    b["sysctl"][key], a["sysctl"][key] = {"value": "53"}, {"value": new}
                    diff = footprint.compare(b, a)
                    self.assertIn(key, diff["changes"]["sysctl"]["changed"])
                    self.assertEqual(footprint.classify_uninstall(diff)["verdict"], verdict)
        b, a = snapshot("before-dependencies"), snapshot("after-uninstall-reboot")
        for key in ("fs.quota.warnings", "fs.quota.allocated_dquots", "fs.quota.free_dquots",
                    "fs.inotify.max_user_instances", "kernel.task_delayacct"):
            self.assertIsNone(footprint.filter_index("sysctl", key))
            b["sysctl"], a["sysctl"] = {key: {"value": "0"}}, {key: {"value": "1"}}
            self.assertFails(b, a)
        for profile in (n for n in footprint.EXPECTED_BY_PROFILE if guest_profiles.PROFILES[n].seeddesk_unsupported is None):
            b, a = snapshot("before-dependencies"), snapshot("after-uninstall")
            b["guest_profile"] = a["guest_profile"] = profile
            for path in ("/home/seedtest/SeedDesk/target/example", "/home/seedtest/.rustup/toolchains/example"):
                a["files"][path] = file_record(uid=1000, gid=1000)
            self.assertPasses(b, a)
        record = file_record()
        self.assertEqual(footprint.reusable_hash(record, [1, 2, 3, 4, 5]), "original")
        for index in range(5):
            hint = [1, 2, 3, 4, 5]
            hint[index] += 1
            self.assertIsNone(footprint.reusable_hash(record, hint))
        for update in ({"type": "symlink"}, {"sha256": None}, {"error": "changed during read"}):
            self.assertIsNone(footprint.reusable_hash({**record, **update}, [1, 2, 3, 4, 5]))


class CollectorTests(FootprintTestCase):
    def test_vanished_entries_and_read_or_permission_errors(self):
        for category in ("plain", "filtered", "cgroup"):
            with self.subTest(category=category):
                root = self.temp_dir()
                child = root / "vanishing"
                atomic_file.write_text(child, "gone before lstat")
                original = Path.lstat
                def lstat(p, _c=child, _o=original):
                    if p == _c:
                        _c.unlink(missing_ok=True)
                    return _o(p)
                rules = (footprint.NoiseFilter("files", str(root), "test", True),) if category == "filtered" else ()
                with patch.dict(footprint.PACKAGE_POLICIES, {"dpkg": replace(footprint.package_policy("dpkg"), filters=rules)}), \
                        patch.object(Path, "lstat", lstat):
                    collector = footprint_collect.Collector()
                    collector.walk(root, cgroup=category == "cgroup")
                self.assertEqual(collector.errors, [])
                for attr in ("files", "filtered_entries", "cgroup_entries"):
                    self.assertNotIn(str(child), getattr(collector, attr))
                if category == "filtered":
                    self.assertEqual(collector.counts, [1])
        root = self.temp_dir()
        path = root / "file"
        atomic_file.write_bytes(path, b"data")
        for target_obj, attr, exc, walk_path, err_sub in (
            (None, "digest", FileNotFoundError("vanished"), path, None),
            (footprint_collect.os, "scandir", FileNotFoundError("vanished"), root, None),
            (Path, "lstat", PermissionError("denied"), path, "denied"),
            (None, "digest", RuntimeError("file changed while hashing"), path, "file changed"),
        ):
            with self.subTest(attr=attr, err=err_sub):
                collector = footprint_collect.Collector()
                with patch.object(collector if target_obj is None else target_obj, attr, side_effect=exc):
                    collector.walk(walk_path)
                if err_sub is None:
                    self.assertEqual((collector.files, collector.errors), ({}, []))
                else:
                    self.assertIn(err_sub, collector.errors[0]["error"])
                    if target_obj is None:
                        self.assertIsNone(collector.files[str(path)]["sha256"])

    def test_hash_retry_fstat_change_and_persistent_instability(self):
        path = self.temp_dir() / "file"
        atomic_file.write_bytes(path, b"a")
        collector, attempts = footprint_collect.Collector(), []
        digest = collector.digest
        def changing(p, info):
            attempts.append(info.st_size)
            if len(attempts) < footprint_collect.HASH_ATTEMPTS:
                atomic_file.write_bytes(p, b"x" * (info.st_size + 1))
                raise footprint_collect.FileChanged("file changed while hashing")
            return digest(p, info)
        with patch.object(collector, "digest", side_effect=changing):
            collector.walk(path)
        self.assertEqual((attempts, collector.files[str(path)]["size"], collector.errors), ([1, 2, 3], 3, []))
        self.assertEqual(collector.files[str(path)]["sha256"], hashlib.sha256(b"xxx").hexdigest())
        unstable = footprint_collect.Collector()
        with patch.object(unstable, "digest", side_effect=footprint_collect.FileChanged("still changing")) as read:
            unstable.walk(path)
        self.assertEqual((read.call_count, unstable.files[str(path)]["sha256"]), (footprint_collect.HASH_ATTEMPTS, None))
        self.assertIn("unstable after 3 attempts", unstable.errors[0]["error"])
        before, after = snapshot("stock"), snapshot("after-uninstall")
        after["files"]["/home/seedtest/SeedDesk/file"], after["errors"] = unstable.files[str(path)], unstable.errors
        self.assertFails(before, after)
        info = path.lstat()
        changed = SimpleNamespace(st_dev=info.st_dev, st_ino=info.st_ino, st_size=info.st_size,
                                  st_mtime_ns=info.st_mtime_ns + 1, st_ctime_ns=info.st_ctime_ns)
        with patch.object(footprint_collect.os, "fstat", side_effect=[info, info, changed]), \
                self.assertRaises(footprint_collect.FileChanged):
            footprint_collect.Collector().digest(path, info)

    def test_sysctl_pruning_unavailability_and_write_only_keys(self):
        children = ["binfmt_misc", "inotify"]
        def walk(*args, **kwargs):
            yield "/proc/sys/fs", children, ["quota.syncs"]
            self.assertEqual(children, ["inotify"])
            yield "/proc/sys/fs/inotify", [], ["max_user_instances", "vanished"]
        def read_binfmt(p):
            if str(p).endswith("vanished"):
                raise FileNotFoundError("gone")
            self.assertNotIn("binfmt_misc", str(p))
            return "128\n"
        c = footprint_collect.Collector()
        with patch.object(footprint_collect.os, "walk", side_effect=walk), patch.object(Path, "read_text", read_binfmt):
            values = c.sysctls()
        self.assertEqual((values, c.errors, sum(c.counts)),
                         ({"fs.inotify.max_user_instances": {"value": "128"}, "fs.quota.syncs": {"value": "128"}}, [], 0))
        self.assertIn("automount", footprint.coverage()["excluded_sysctl_trees"]["fs/binfmt_misc"])
        c2 = footprint_collect.Collector()
        tree = [("/proc/sys/kernel", [], ["task_delayacct", "ns_last_pid"]), ("/proc/sys/net/ipv6", [], ["secret"])]
        with patch.object(footprint_collect.os, "walk", return_value=tree), \
                patch.object(Path, "read_text", lambda p: (_ for _ in ()).throw(OSError("write-only")) if str(p).endswith("secret") else "1\n"):
            values = c2.sysctls()
        self.assertEqual((values["kernel.task_delayacct"], c2.errors[0]["key"], sum(c2.counts)),
                         ({"value": "1"}, "net.ipv6.secret", 1))
        self.assertNotIn("kernel.ns_last_pid", values)
        self.assertIn("unavailable", values["net.ipv6.secret"])
        wo_tree = [("/proc/sys/vm", [], ["drop_caches", "compact_memory"]),
                   ("/proc/sys/net/ipv4/route", [], ["flush"]), ("/proc/sys/net/ipv6/route", [], ["flush"]),
                   ("/proc/sys/net/ipv6/conf/all", [], ["stable_secret"]),
                   ("/proc/sys/net/ipv6/conf/eth0", [], ["stable_secret"]),
                   ("/proc/sys/net/ipv6/conf/lo", [], ["stable_secret"])]
        def read_wo(p):
            if "/all/" in str(p): raise OSError(errno.EIO, "unset")
            if "/lo/" in str(p): raise OSError(errno.EACCES, "denied")
            if "/eth0/" in str(p): return "configured\n"
            self.fail(f"write-only key was read: {p}")
        c3 = footprint_collect.Collector()
        with patch.object(footprint_collect.os, "walk", return_value=wo_tree), patch.object(Path, "read_text", read_wo):
            values = c3.sysctls()
        self.assertEqual(len([v for v in values.values() if "unavailable_by_design" in v]), 5)
        self.assertEqual((values["net.ipv6.conf.eth0.stable_secret"], [e["key"] for e in c3.errors]),
                         ({"value": "configured"}, ["net.ipv6.conf.lo.stable_secret"]))
        self.assertTrue(all(rule.reason for rule in footprint.UNAVAILABLE_SYSCTLS))

    def test_account_and_group_backup_neutral_hashes_and_reuse(self):
        root = self.temp_dir()
        cases = (
            ("passwd", True, False, "without_coredump_sha256",
             b"root:x:0:0:root:/root:/bin/bash\nsystemd-coredump:x:999:999:systemd Core Dumper:/:/usr/sbin/nologin\nsystemd-coredump-other:x:998:998:Other:/:/usr/sbin/nologin\n",
             b"root:x:0:0:root:/root:/bin/bash\nsystemd-coredump-other:x:998:998:Other:/:/usr/sbin/nologin\n", False),
            ("group-", False, True, "without_test_membership_sha256",
             b"sudo:x:27:seedtest\naudio:x:29:pulse,seedtest\nrender:x:107:seedtest\nvideo:x:44:seedtest\n",
             b"sudo:x:27:seedtest\naudio:x:29:pulse\nrender:x:107:\nvideo:x:44:seedtest\n", True),
            ("group-both", True, True, "without_coredump_and_test_membership_sha256",
             b"sudo:x:27:seedtest\naudio:x:29:pulse,seedtest\nrender:x:107:seedtest\nvideo:x:44:seedtest\nsystemd-coredump:x:984:\nseeddesk-x11-guard:x:965:\n",
             b"sudo:x:27:seedtest\naudio:x:29:pulse\nrender:x:107:\nvideo:x:44:seedtest\n", True),
        )
        for name, is_acct, is_grp, field, raw, expected, check_rehash in cases:
            with self.subTest(name=name):
                path = root / name
                atomic_file.write_bytes(path, raw)
                with patch.object(footprint, "ACCOUNT_DATABASES", (str(path),) if is_acct else ()), \
                        patch.object(footprint, "GROUP_BACKUPS", (str(path),) if is_grp else ()):
                    collector = footprint_collect.Collector()
                    collector.walk(path)
                    rec = collector.files[str(path)]
                    want = hashlib.sha256(expected).hexdigest()
                    self.assertEqual((rec["sha256"], rec[field]), (hashlib.sha256(raw).hexdigest(), want))
                    if is_acct and is_grp:
                        self.assertNotEqual(rec["without_coredump_sha256"], want)
                        self.assertNotEqual(rec["without_test_membership_sha256"], want)
                    reused = footprint_collect.Collector({"files": collector.files})
                    reused.walk(path)
                    self.assertEqual((reused.files[str(path)][field], reused.hashes["bytes_read"]), (want, 0))
                    if check_rehash:
                        del collector.files[str(path)][field]
                        rehashed = footprint_collect.Collector({"files": collector.files})
                        rehashed.walk(path)
                        self.assertEqual((rehashed.files[str(path)][field], rehashed.hashes["bytes_read"]), (want, len(raw)))
        self.assertEqual(footprint.without_test_membership(b"audio:!::seedtest\nrender:!:admin:other,seedtest\n"),
                         b"audio:!::\nrender:!:admin:other\n")

    def test_fwupd_pending_rows_count_only_firmware_tables(self):
        path = self.temp_dir() / "pending.db"
        with closing(sqlite3.connect(path)) as db:
            for table in (*footprint.FWUPD_PENDING_TABLES, "hsi_history"):
                db.execute(f"CREATE TABLE {table} (value TEXT)")
            db.execute("INSERT INTO hsi_history VALUES ('score')")
            db.execute("INSERT INTO history VALUES ('firmware')")
            db.commit()
        self.assertEqual(footprint_collect.fwupd_rows(path), {"history": 1, "approved_firmware": 0, "blocked_firmware": 0})
        atomic_file.write_bytes(path, b"not a database")
        self.assertIsNone(footprint_collect.fwupd_rows(path))

    def test_hints_kept_and_autoremove_baseline_resolution(self):
        c1, d1 = footprint_collect.Collector(), snapshot("after-uninstall")
        d1["packages"] = {"ffmpeg": {"state": "installed"}, "stale:amd64": {"state": "installed"}, "keep": {"state": "installed"}}
        c1.files = {"/usr/bin/ffmpeg": {}, "/var/lib/dpkg/info/ffmpeg.list": {}, "/usr/bin/stale": {}}
        def cmd1(*argv):
            if argv[0] == "dpkg-query":
                return "/usr/bin/ffmpeg\n/usr/share/doc/absent\n" if argv[-1] == "ffmpeg" else ""
            return "Purg stale [1]\n" + ("Purg ffmpeg [7]\n" if "APT::AutoRemove::SuggestsImportant=false" in argv else "")
        with patch.object(c1, "command", side_effect=cmd1):
            self.assertEqual(c1.autoremove_hints_kept(d1),
                             {"packages": ["ffmpeg"], "files": ["/usr/bin/ffmpeg", "/var/lib/dpkg/info/ffmpeg.list"]})
        c2, d2 = footprint_collect.Collector(), snapshot("before-dependencies")
        d2["packages"] = {"old:amd64": {"state": "installed", "version": "1"}, "keep": {"state": "installed"}}
        d2["apt_auto"] = {"old": True, "keep": True}
        c2.files = {p: file_record() for p in ("/usr/bin/old", "/usr/bin/keep", "/var/lib/dpkg/info/old:amd64.list")}
        def cmd2(*args):
            if args[0] == "apt-get":
                return "Reading package lists...\nRemv old [1]\nPurg old [1]\n"
            self.assertEqual(args, ("dpkg-query", "--listfiles", "old:amd64"))
            return "/usr/bin/old\n/never-measured\n"
        with patch.object(c2, "command", side_effect=cmd2) as invoked:
            cand = c2.autoremove_baseline(d2)
        self.assertEqual(cand, {"packages": {"old:amd64": d2["packages"]["old:amd64"]},
                                "files": ["/usr/bin/old", "/var/lib/dpkg/info/old:amd64.list"], "apt_auto": ["old"],
                                "simulation": "Reading package lists...\nRemv old [1]\nPurg old [1]\n"})
        self.assertTrue({"-s", "--purge"} <= set(invoked.call_args_list[0].args))
        for output in ("Remv unknown [1]", "Remv ambiguous [1]"):
            with self.assertRaises(ValueError):
                footprint_collect.parse_autoremove(output, {"ambiguous:amd64": {}, "ambiguous:i386": {}})

    def test_tree_walk_hashing_noise_filtering_cgroups_and_main_publish(self):
        root = self.temp_dir()
        atomic_file.write_bytes(root / "file", b"abc")
        (root / "link").symlink_to("/never-read-this-link")
        os.mkfifo(root / "fifo")
        c = footprint_collect.Collector()
        c.walk(root)
        self.assertEqual((c.files[str(root / "file")]["sha256"], c.files[str(root / "link")]["target"],
                          c.files[str(root / "fifo")]["type"], c.errors),
                         (hashlib.sha256(b"abc").hexdigest(), "/never-read-this-link", "fifo", []))
        reused = footprint_collect.Collector({"files": c.files})
        reused.walk(root)
        self.assertEqual((reused.hashes["reused"], reused.hashes["bytes_read"]), (1, 0))
        atomic_file.write_bytes(root / "file", b"xyz")
        os.utime(root / "file", ns=(1_000_000_000, 2_000_000_000))
        changed = footprint_collect.Collector({"files": c.files})
        changed.walk(root)
        self.assertEqual((changed.files[str(root / "file")]["sha256"], changed.hashes["reused"]),
                         (hashlib.sha256(b"xyz").hexdigest(), 0))
        # Excluded subtrees are counted once without hashing, and cgroups skip content reads.
        hroot = write_tree(self.temp_dir(), {"hidden/nested/data": b"not hashed"})
        rule = footprint.NoiseFilter("files", str(hroot / "hidden"), "test noise", True)
        with patch.dict(footprint.PACKAGE_POLICIES, {"dpkg": replace(footprint.package_policy("dpkg"), filters=(rule,))}):
            hc = footprint_collect.Collector()
            hc.walk(hroot)
            hc.walk(hroot / "hidden")
        self.assertEqual((hc.counts, hc.hashes["read"], set(hc.files)), ([3], 0, {str(hroot)}))
        self.assertEqual(set(hc.filtered_entries), {str(hroot / p) for p in ("hidden", "hidden/nested", "hidden/nested/data")})
        self.assertTrue(all(v == {"filter": str(hroot / "hidden")} for v in hc.filtered_entries.values()))
        cgroot = write_tree(self.temp_dir(), {"control": "write-only in the real cgroup"})
        cgc = footprint_collect.Collector()
        with patch.object(cgc, "digest", side_effect=AssertionError("cgroup content read")):
            cgc.walk(cgroot, cgroup=True)
        self.assertEqual((set(cgc.cgroup_entries), cgc.files, cgc.errors), ({str(cgroot), str(cgroot / "control")}, {}, []))
        out_dir = self.temp_dir()
        output, data = out_dir / "snapshot.json.gz", snapshot("synthetic")
        data["hashes"] = {"read": 0, "reused": 0, "bytes_read": 0}
        self.patch_object(footprint_collect.os, "geteuid", return_value=0)
        self.patch_object(footprint_collect.sys, "argv", ["collector", "--guest-profile", "mint", "--label", "synthetic", "--output", str(output)])
        self.patch_object(footprint_collect.Collector, "snapshot", return_value=data)
        self.assertEqual(footprint_collect.main(), 0)
        with gzip.open(output, "rt") as source:
            self.assertEqual(json.load(source), data)
        self.assertEqual(list(out_dir.iterdir()), [output])

    def test_command_parsers_runtime_units_and_device_aliases(self):
        self.assertEqual(footprint_collect.parse_units("sound.service masked enabled\nsound.socket disabled\n"),
                         {"sound.service": {"state": "masked", "preset": "enabled"}, "sound.socket": {"state": "disabled", "preset": None}})
        self.assertEqual(footprint_collect.parse_units("session-99.scope transient -\n"),
                         {"session-99.scope": {"state": "transient", "preset": "-"}})
        self.assertEqual(footprint_collect.parse_packages(
            "lib:amd64\t1.2\tinstalled\tinstall\tok\nold\t1\tconfig-files\tdeinstall\tok\nbroken\t2\thalf-configured\tinstall\treinstreq\n"),
            {"lib:amd64": {"version": "1.2", "state": "installed", "wanted": "install", "error": "ok"},
             "old": {"version": "1", "state": "config-files", "wanted": "deinstall", "error": "ok"},
             "broken": {"version": "2", "state": "half-configured", "wanted": "install", "error": "reinstreq"}})
        self.assertEqual(footprint_collect.parse_accounts("test:x:1000:1000:Test:/home/test:/bin/bash\n")["test"]["uid"], 1000)
        self.assertEqual(footprint_collect.parse_accounts("team:x:10:z,a\n", groups=True)["team"]["members"], ["a", "z"])
        with self.assertRaises(ValueError):
            footprint_collect.parse_units("unexpected\n")
        rt = footprint_collect.parse_runtime_units(
            "seeddesk.socket not-found active listening Missing socket\ntransient.service loaded failed failed Failed work\n")
        self.assertEqual((rt["seeddesk.socket"], rt["transient.service"]["active"]),
                         ({"load": "not-found", "active": "active", "sub": "listening"}, "failed"))
        before, after = snapshot("stock"), snapshot("uninstalled")
        after["runtime_system_units"] = after["runtime_user_units"] = rt
        self.assertUnexpectedCount(before, after, 4)
        collector = footprint_collect.Collector()
        rows = "fixture.service loaded failed failed Broken\nhealthy.service loaded active running Healthy\n"
        with patch.object(collector, "command", side_effect=[rows, "Id=fixture.service\nResult=timeout\n"]) as cmd:
            units = collector.runtime_units(("systemctl", "--system"), ("list-units",))
        self.assertEqual((units["fixture.service"]["result"], cmd.call_args.args[-2:]), ("timeout", ("--", "fixture.service")))
        self.assertNotIn("result", units["healthy.service"])
        with patch.object(footprint_collect.pwd, "getpwnam", return_value=SimpleNamespace(pw_uid=1234)), \
                patch.object(collector, "command", side_effect=[rows, "Id=fixture.service\nResult=exit-code\n"]) as cmd:
            units = collector.user_runtime_units(("list-units",))
        self.assertEqual(units["fixture.service"]["result"], "exit-code")
        self.assertTrue(all("--user" in c.args and "XDG_RUNTIME_DIR=/run/user/1234" in c.args for c in cmd.call_args_list))
        for bad in ("", "Id=foreign.service\nResult=timeout\n", "Id=fixture.service\nResult=\n",
                    "Id=fixture.service\nResult=timeout\n\nId=fixture.service\nResult=timeout\n"):
            with self.subTest(output=bad), patch.object(collector, "command", side_effect=[rows, bad]), self.assertRaises(ValueError):
                collector.runtime_units(("systemctl", "--system"), ("list-units",))
        names = [f"fixture-{i:03}.service" for i in range(65)]
        def batch_cmd(*args):
            if "list-units" in args:
                return "".join(f"{n} loaded failed failed Broken\n" for n in names)
            selected = args[args.index("--") + 1:]
            self.assertLessEqual(len(selected), 64)
            return "\n\n".join(f"Id={n}\nResult=timeout" for n in selected)
        with patch.object(collector, "command", side_effect=batch_cmd) as calls:
            batched = collector.runtime_units(("systemctl", "--system"), ("list-units",))
        self.assertEqual((calls.call_count, set(batched)), (3, set(names)))
        self.assertTrue(all(s["result"] == "timeout" for s in batched.values()))
        alias = Path("/dev/disk/by-uuid/fixture")
        with patch.object(Path, "glob", side_effect=[[alias, Path("/dev/disk/by-uuid/regular")], []]), \
                patch.object(Path, "is_symlink", side_effect=[True, False]), \
                patch.object(footprint_collect.os.path, "realpath", return_value="/dev/zram0"):
            self.assertEqual(collector.device_aliases(), {str(alias): "/dev/zram0"})

    def test_snapshot_reads_both_managers_and_records_baseline_failures(self):
        collector = footprint_collect.Collector()
        def command(*argv):
            if "list-units" in argv:
                return "stock.service loaded active running Stock\nproc-sys-fs-binfmt_misc.mount loaded active mounted binfmt\n"
            return "held\n" if "showhold" in argv else ""
        with collector_snapshot_env(collector, command=command) as (walked, commands):
            data = collector.snapshot("before-dependencies")
        self.assertTrue(data["complete"])
        self.assertEqual((data["apt_holds"], data["boot_id"], data["anacron_jobs"], data["autoremove_candidates"]["packages"]),
                         ({"held": True}, BOOT_ID, ["cron.daily"], {}))
        self.assertEqual({call.args[0] for call in walked.call_args_list}, set(map(Path, footprint.FILE_ROOTS)))
        self.assertTrue({"/boot", "/var/cache/debconf", "/var/spool/anacron"} <= set(footprint.FILE_ROOTS))
        self.assertNotIn("/var/spool", footprint.FILE_ROOTS)
        invocations = [call.args for call in commands.call_args_list]
        for flag in ("--system", "--user"):
            args = next(a for a in invocations if flag in a and "list-units" in a)
            self.assertIn("--all", args)
            if flag == "--user":
                self.assertIn("XDG_RUNTIME_DIR=/run/user/1234", args)
        self.assertNotIn("proc-sys-fs-binfmt_misc.mount", data["runtime_system_units"])
        self.assertIn("proc-sys-fs-binfmt_misc.mount", data["runtime_user_units"])
        self.assertEqual(data["filters"][footprint.filter_index("runtime_system_units", "proc-sys-fs-binfmt_misc.mount")]["hidden_entries"], 1)
        self.assertIn(("apt-get", "-s", "-o", "DPkg::Lock::Timeout=600", "autoremove", "--purge"), invocations)
        c_auto = footprint_collect.Collector()
        with collector_snapshot_env(c_auto, extra=(patch.object(c_auto, "autoremove_baseline", side_effect=RuntimeError("simulation failed")),)):
            auto_data = c_auto.snapshot("before-dependencies")
        self.assertEqual((auto_data["complete"], auto_data["errors"][0]["key"]), (False, "baseline autoremove"))
        for target_path, failure, err_key, field, expected in (
            ("/etc/anacrontab", PermissionError("denied"), "baseline anacrontab", "anacron_jobs", []),
            ("/etc/anacrontab", "invalid row", "baseline anacrontab", "anacron_jobs", []),
            ("/proc/sys/kernel/random/boot_id", FileNotFoundError("missing"), "boot identity", "boot_id", None),
            ("/proc/sys/kernel/random/boot_id", PermissionError("denied"), "boot identity", "boot_id", None),
            ("/proc/sys/kernel/random/boot_id", "invalid", "boot identity", "boot_id", None),
        ):
            with self.subTest(path=target_path, failure=failure):
                c_fail = footprint_collect.Collector()
                def read(p, _t=target_path, _f=failure):
                    if str(p) == _t:
                        if isinstance(_f, Exception): raise _f
                        return _f
                    return stock_read(p)
                with collector_snapshot_env(c_fail, read_text=read):
                    failed = c_fail.snapshot("before-dependencies")
                self.assertEqual((failed["complete"], failed[field]), (False, expected))
                self.assertIn(err_key, [error["key"] for error in failed["errors"]])


class UninstallTests(FootprintTestCase):
    def test_stock_timers_coredumps_and_retained_system_identities(self):
        before, after = snapshot("stock"), snapshot("after-uninstall")
        for timer in ("apt-daily.timer", "man-db.timer", "fstrim.timer", "e2scrub_all.timer", "other-stock.timer"):
            self.set_both(before, after, "system_units", timer, {"state": "enabled", "preset": "enabled"})
            after["filtered_entries"]["/var/lib/systemd/timers/stamp-" + timer] = {"filter": "/var/lib/systemd/timers"}
        self.assertPasses(before, after)
        before["system_units"].pop("man-db.timer")
        after["system_units"].pop("man-db.timer")
        for timer in ("seeddesk.timer", "apt-daily.timer/child"):
            self.set_both(before, after, "system_units", timer, {"state": "enabled"})
            after["filtered_entries"]["/var/lib/systemd/timers/stamp-" + timer] = {"filter": "/var/lib/systemd/timers"}
        after["filtered_entries"]["/var/lib/systemd/timers/stamp-new.timer"] = {"filter": "/var/lib/systemd/timers"}
        self.assertUnexpectedKeys(before, after, {"/var/lib/systemd/timers/stamp-" + t
                                                  for t in ("man-db.timer", "seeddesk.timer", "new.timer", "apt-daily.timer/child")})
        # SeedDesk coredumps stay unexpected findings.
        b_core, a_core = snapshot("stock"), snapshot("after-uninstall")
        root_core = "core.seeddeskctl.0." + "a" * 32 + ".123.456.zst"
        for name in (root_core, root_core.replace(".0.", ".1000."), "core.other.0." + "a" * 32 + ".123.456.zst",
                     root_core + "/nested", "core.seeddeskctl.unrelated"):
            a_core["files"]["/var/lib/systemd/coredump/" + name] = file_record()
        self.assertUnexpectedCount(b_core, a_core, 5)
        identity_cases = (
            ("systemd-coredump", {"uid": 999, "gid": 999, "description": "systemd Core Dumper", "home": "/", "shell": "/usr/sbin/nologin"},
             {"gid": 999, "members": []},
             ((lambda b, a: b["packages"].update({"systemd-coredump:amd64": {"state": "installed"}}), 11),
              (lambda b, a: a["users"]["systemd-coredump"].update(shell="/bin/bash"), 10),
              (lambda b, a: a["groups"]["systemd-coredump"].update(members=["seedtest"]), 10),
              (lambda b, a: b["users"].update({"systemd-coredump": {"uid": 998, "gid": 999, "description": "systemd Core Dumper", "home": "/", "shell": "/usr/sbin/nologin"}}), 10))),
            ("seeddesk-x11-guard", {"uid": 965, "gid": 965, "description": "SeedDesk session X11 guard", "home": "/", "shell": "/usr/sbin/nologin"},
             {"gid": 965, "members": []},
             ((lambda b, a: a["users"]["seeddesk-x11-guard"].update(shell="/bin/bash"), 10),
              (lambda b, a: a["users"]["seeddesk-x11-guard"].update(uid=1001, gid=1001), 10),
              (lambda b, a: a["groups"]["seeddesk-x11-guard"].update(members=["seedtest"]), 10),
              (lambda b, a: a["users"]["seeddesk-x11-guard"].update(description="Other"), 10),
              (lambda b, a: b["users"].update({"seeddesk-x11-guard": {"uid": 964, "gid": 965, "description": "SeedDesk session X11 guard", "home": "/", "shell": "/usr/sbin/nologin"}}), 10))),
        )
        for account, user, group, mutations in identity_cases:
            with self.subTest(account=account):
                b, a = snapshot("stock"), snapshot("after-uninstall")
                a["users"][account], a["groups"][account] = dict(user), dict(group)
                for path in footprint.ACCOUNT_DATABASES:
                    b["files"][path] = file_record(without_coredump_sha256="other-rows")
                    a["files"][path] = file_record(sha256="with-row", size=100, without_coredump_sha256="other-rows")
                self.assertPasses(b, a)
                if account == "systemd-coredump":
                    b["files"]["/etc/passwd-"]["without_coredump_sha256"] = "older-backup"
                    b["files"].pop("/etc/group-")
                    self.assertPasses(b, a)
                for mutate, count in mutations:
                    bc, ac = copy.deepcopy(b), copy.deepcopy(a)
                    mutate(bc, ac)
                    self.assertUnexpectedCount(bc, ac, count)
                a["files"]["/etc/shadow"]["without_coredump_sha256"] = "another-account-changed"
                a["files"]["/etc/passwd"]["mode"] = "0600"
                expected_bad = {"/etc/shadow", "/etc/passwd"}
                if account == "systemd-coredump":
                    a["users"]["another-account"] = user
                    expected_bad.add("another-account")
                self.assertUnexpectedKeys(b, a, expected_bad)
        for profile in ("arch", "ubuntu", "fedora"):
            self.assertLessEqual({"x11-guard-account", "x11-guard-database"},
                                 {r.condition for r in footprint.EXPECTED_BY_PROFILE[profile]}, profile)
        # Neutral account hashes omit the x11 guard row.
        guard, grp = b"seeddesk-x11-guard:x:965:\n", b"root:x:0:\naudio:x:63:seedtest\n"
        self.assertEqual(footprint.without_test_membership(grp + guard), b"root:x:0:\naudio:x:63:\n")
        gpath = self.temp_dir() / "group"
        atomic_file.write_bytes(gpath, grp + guard)
        with patch.object(footprint, "ACCOUNT_DATABASES", (str(gpath),)):
            c = footprint_collect.Collector()
            c.walk(gpath)
        self.assertEqual(c.files[str(gpath)]["without_coredump_sha256"], hashlib.sha256(grp).hexdigest())

    def test_ubuntu_group_backups_compose_coredump_identity_and_test_membership_strictly(self):
        root = self.temp_dir()
        def collect_record(name, content, mode=0o644):
            target = root / name
            atomic_file.write_bytes(target, content)
            os.chmod(target, mode)
            with patch.object(footprint, "ACCOUNT_DATABASES", (str(target),)), \
                    patch.object(footprint, "GROUP_BACKUPS", (str(target),) if name.endswith("-") else ()):
                c = footprint_collect.Collector(profile="ubuntu")
                c.walk(target)
                rec = dict(c.files[str(target)])
            rec.update(uid=0, gid=42 if "gshadow" in name else 0)
            return rec
        grp_base = b"root:x:0:\naudio:x:29:\nrender:x:107:\nvideo:x:44:\n"
        grp_live = grp_base + b"systemd-coredump:x:984:\n"
        grp_bak = b"root:x:0:\naudio:x:29:\nrender:x:107:seedtest\nvideo:x:44:\nsystemd-coredump:x:984:\n"
        gsh_base = b"root:*::\naudio:*::\nrender:!::\nvideo:*::\n"
        gsh_live = gsh_base + b"systemd-coredump:!*::\n"
        gsh_bak = b"root:*::\naudio:*::\nrender:!::seedtest\nvideo:*::\nsystemd-coredump:!*::\n"
        def ubuntu_pair(label="after-uninstall", *, grp_x=b"", gsh_x=b"", grp_bx=b"", gsh_bx=b""):
            b, a = snapshot("stock", profile="ubuntu"), snapshot(label, profile="ubuntu")
            b["files"].update({"/etc/group": collect_record("group", grp_base),
                               "/etc/group-": collect_record("group-", b"root:x:0:\naudio:x:29:\n"),
                               "/etc/gshadow": collect_record("gshadow", gsh_base, 0o640),
                               "/etc/gshadow-": collect_record("gshadow-", b"root:*::\naudio:*::\n", 0o640)})
            a["users"]["systemd-coredump"] = {"uid": 984, "gid": 984, "description": "systemd Core Dumper", "home": "/", "shell": "/usr/sbin/nologin"}
            a["groups"]["systemd-coredump"] = {"gid": 984, "members": []}
            a["files"].update({"/etc/group": collect_record("group", grp_live + grp_x),
                               "/etc/group-": collect_record("group-", grp_bak + grp_bx),
                               "/etc/gshadow": collect_record("gshadow", gsh_live + gsh_x, 0o640),
                               "/etc/gshadow-": collect_record("gshadow-", gsh_bak + gsh_bx, 0o640)})
            return b, a
        for label in footprint.UNINSTALL_LABELS:
            with self.subTest(label=label):
                self.assertPasses(*ubuntu_pair(label))
        b, a = ubuntu_pair(grp_x=b"seeddesk-x11-guard:x:965:\n", grp_bx=b"seeddesk-x11-guard:x:965:\n",
                           gsh_x=b"seeddesk-x11-guard:!*::\n", gsh_bx=b"seeddesk-x11-guard:!*::\n")
        a["users"]["seeddesk-x11-guard"] = {"uid": 965, "gid": 965, "description": "SeedDesk session X11 guard", "home": "/", "shell": "/usr/sbin/nologin"}
        a["groups"]["seeddesk-x11-guard"] = {"gid": 965, "members": []}
        self.assertPasses(b, a)
        self.assertUnexpectedKeys(*ubuntu_pair(grp_bx=b"extra:x:9999:\n", gsh_bx=b"extra:!::\n"), {"/etc/group-", "/etc/gshadow-"})
        for desc, mutate, expected in (
            ("non-device-member", lambda x: x["files"].__setitem__("/etc/group-", collect_record(
                "group-", b"root:x:0:\naudio:x:29:\nrender:x:107:seedtest\nvideo:x:44:seedtest\nsystemd-coredump:x:984:\n")), {"/etc/group-"}),
            ("live-membership", lambda x: x["files"].__setitem__("/etc/group", collect_record("group", grp_bak)), {"/etc/group"}),
            ("bad-mode", lambda x: x["files"]["/etc/group-"].__setitem__("mode", "0666"), {"/etc/group-"}),
        ):
            with self.subTest(case=desc):
                b, a = ubuntu_pair()
                mutate(a)
                self.assertUnexpectedKeys(b, a, expected)
        b, a = ubuntu_pair()
        a["users"]["systemd-coredump"]["shell"] = "/bin/bash"
        self.assertLessEqual({"/etc/group", "/etc/group-", "/etc/gshadow", "/etc/gshadow-", "systemd-coredump"},
                             self.unexpected_keys(b, a))

    def test_baseline_autoremove_home_churn_scopes_payload_and_incompleteness(self):
        before, after = snapshot("stock"), snapshot("after-uninstall")
        pkg = {"state": "installed", "version": "1", "wanted": "install", "error": "ok"}
        before["packages"], before["apt_auto"] = {"old:amd64": pkg, "keep": pkg}, {"old": True, "keep": True}
        before["files"] = {"/usr/bin/old": file_record(), "/usr/bin/keep": file_record()}
        before["autoremove_candidates"] = {"packages": {"old:amd64": pkg}, "apt_auto": ["old"], "files": ["/usr/bin/old"]}
        self.assertEqual(len(self.assertUnexpectedKeys(before, after, {"keep", "/usr/bin/keep"})["expected"]), 3)
        after["packages"]["old:amd64"] = {**pkg, "state": "config-files"}
        after["apt_auto"]["old"], after["files"]["/usr/bin/old"] = False, file_record(sha256="changed")
        self.assertEqual(self.assertUnexpectedCount(before, after, 6)["expected"], [])
        b, a = snapshot("stock"), snapshot("after-uninstall")
        for path in ("/home/seedtest/.xsession-errors", "/home/seedtest/.xsession-errors.old", "/var/lib/logrotate/status"):
            idx = footprint.filter_index("files", path)
            self.assertIsNotNone(idx)
            a["filtered_entries"][path] = {"filter": footprint.NOISE_FILTERS[idx].pattern}
        b["runtime_system_units"]["session-1.scope"] = dict(footprint.HEALTHY_SCOPE)
        a["runtime_system_units"]["session-9.scope"] = dict(footprint.HEALTHY_SCOPE)
        for key in ("/var/lib/dpkg/status", "/var/cache/debconf/config.dat"):
            b["files"][key], a["files"][key] = file_record(), file_record(sha256="updated")
        for key in ("/home/seedtest/SeedDesk/target/app", "/home/seedtest/.rustup/toolchains/pinned/bin/rustc",
                    "/home/seedtest/.cargo/bin/rustup", "/home/seedtest/.cargo/env"):
            a["files"][key] = file_record()
        a["filtered_entries"]["/var/log/apt/history.log"] = {"filter": "/var/log"}
        res = self.assertPasses(b, a)
        self.assertEqual(len(res["expected"]), 12)
        self.assertTrue(all(e["reason"] for e in res["expected"]))
        a["runtime_system_units"]["session-9.scope"]["active"] = "failed"
        for key in ("/home/seedtest/.config/seeddesk/preferences", "/home/seedtest/.local/state/seeddesk",
                    "/home/seedtest/.xsession-errors-unrelated", "/var/lib/logrotate/status-other",
                    "/home/seedtest/.cargo/registry/leftover", "/root/.rustup/toolchains/unexpected",
                    "/etc/pam.d/seeddesk-unlock", "/var/lib/seeddesk", "/run/lock/seeddesk-lock", "/boot/unexpected"):
            self.assertIsNone(footprint.filter_index("files", key))
            a["files"][key] = file_record()
        a["cgroup_entries"]["/sys/fs/cgroup/seeddesk/worker"] = {"type": "directory"}
        a["apt_holds"]["held"], a["packages"]["residual"] = True, {"state": "config-files"}
        self.assertUnexpectedCount(b, a, 14)
        b_inc, a_inc = snapshot("stock"), snapshot("after-uninstall")
        for failed in (b_inc, a_inc):
            failed["complete"] = False
            self.assertEqual(self.assertFails(b_inc, a_inc)["unexpected"], [])
            failed["complete"] = True
        a_inc["errors"] = [{"error": "read failed"}]
        self.assertFails(b_inc, a_inc)

    def test_uninstall_sequence_partial_failure_and_guest_command_receipts(self):
        calls = []
        guest = SimpleNamespace(run=lambda *a, **kw: calls.append((a, kw)), output=lambda c: "account-v1")
        rec = SimpleNamespace(capture=lambda label: calls.append(label), baseline={}, probe_before={}, probe_transaction={})
        with patch.object(probe_packages, "cleanup", side_effect=lambda *a: calls.append("probe-cleanup")):
            fresh_install.uninstall_stages(guest, rec, lambda n, fn: fn(), lambda l: calls.append(l))
        ctl = runtime_probe.MAINTENANCE_CONTROLLER
        self.assertEqual(calls, [
            (("stop-before-uninstall", f"if systemctl is-active --quiet seeddesk-login@seedtest.service; then {ctl} stop; fi"), {"sudo": True}),
            (("uninstall", ctl + " uninstall --purge --yes"), {"sudo": True}), "after-system-uninstall",
            (("user-purge", "cd SeedDesk && python3 scripts/user_footprint.py purge --yes --include-settings"), {}),
            "probe-cleanup",
            (("apt-autoremove", "DEBIAN_FRONTEND=noninteractive apt-get -s -o DPkg::Lock::Timeout=600 autoremove --purge"), {"sudo": True}),
            "after-uninstall", "after-uninstall-reboot", "after-uninstall-reboot"])
        for status in (1, 75, 255):
            with self.subTest(status=status):
                ev, failure = [], fresh_install.CommandFailure("command failed", status)
                def run_fail(name, *a, _ev=ev, _f=failure, **kw):
                    _ev.append(name)
                    if name == "uninstall": raise _f
                g = SimpleNamespace(run=run_fail, output=lambda c: "account-v1")
                with self.assertRaises(fresh_install.CommandFailure) as raised:
                    fresh_install.uninstall_stages(g, SimpleNamespace(capture=ev.append), lambda n, fn: fn(),
                                                   lambda l: self.fail("reboot after failure"))
                self.assertIs(raised.exception, failure)
                self.assertEqual(ev, ["stop-before-uninstall", "uninstall"] + (["after-uninstall"] if status == 1 else []))
        root = self.temp_dir()
        guest2 = fresh_install.Guest(SimpleNamespace(artifacts=root), Path("unused-key"))
        terminal = SimpleNamespace(buffer=io.BytesIO(), flush=lambda: None)
        for status in (0, 75, 1):
            with patch.object(guest2, "argv", return_value=[sys.executable, "-c", f"print('evidence'); raise SystemExit({status})"]), \
                    patch.object(fresh_install.sys, "stdout", terminal):
                if status:
                    with self.assertRaises(fresh_install.Failure):
                        guest2.run(f"command-{status}", "synthetic command")
                else:
                    guest2.run(f"command-{status}", "synthetic command")
            self.assertEqual((root / f"command-{status}.log").read_text(), "evidence\n")
        commands = json.loads((root / "commands.json").read_text())
        self.assertEqual([c["exit_status"] for c in commands], [0, 75, 1])
        self.assertTrue(all(c["command"] == "synthetic command" for c in commands))


class StockChurnTests(FootprintTestCase):
    def _assert_mutations_fail(self, before, after, mutations, *, expected_key=None):
        for idx, mutate in enumerate(mutations):
            with self.subTest(mutation=idx):
                b, a = copy.deepcopy(before), copy.deepcopy(after)
                mutate(b, a)
                if expected_key is None:
                    self.assertFails(b, a)
                else:
                    self.assertIn(expected_key, self.unexpected_keys(b, a))

    def test_live_coredump_and_host_kernel_values_and_ddc_tombstone(self):
        settings = json.loads((fresh_install.ROOT / "config/host-kernel-settings.json").read_text())
        for (_, name), value in footprint.HOST_KERNEL_LIVE.items():
            self.assertEqual(value, str(settings["delay_accounting"] if "delayacct" in name else settings["inotify_instances_floor"]), name)
        # Live coredump state: exact, purged, and pre-reboot only.
        before, after = self.pair()
        for key, target in footprint.COREDUMP_SYSCTLS.items():
            before["sysctl"][key], after["sysctl"][key] = {"value": "stock"}, {"value": target}
        after["runtime_system_units"]["systemd-coredump.socket"] = {"load": "not-found", "active": "active", "sub": "listening"}
        self.assertEqual(len(self.assertPasses(before, after)["expected"]), 4)
        for key, target in footprint.COREDUMP_SYSCTLS.items():
            b, a = copy.deepcopy(before), copy.deepcopy(after)
            a["sysctl"][key] = {"value": target + " incorrect"}
            self.assertUnexpectedKeys(b, a, [key])
        for label in ("after-uninstall-reboot", *fresh_install.CONTROL_LABELS, "after-reboot"):
            a = copy.deepcopy(after)
            a["label"] = label
            self.assertUnexpectedCount(before, a, 4)
        for state in ("installed", "config-files"):
            b, a = copy.deepcopy(before), copy.deepcopy(after)
            b["packages"]["systemd-coredump:amd64"] = a["packages"]["systemd-coredump:amd64"] = {"state": state}
            self.assertUnexpectedCount(b, a, 4)
        a_cfg = copy.deepcopy(after)
        a_cfg["packages"]["systemd-coredump:amd64"] = {"state": "config-files"}
        self.assertUnexpectedCount(before, a_cfg, 5)
        a_bad = copy.deepcopy(after)
        a_bad["sysctl"]["kernel.core_pattern"] = {"value": "|/some/other/handler"}
        a_bad["runtime_system_units"]["systemd-coredump.socket"]["active"] = "failed"
        self.assertUnexpectedKeys(before, a_bad, {"kernel.core_pattern", "systemd-coredump.socket"})
        # Live host kernel values: only after-uninstall with host claims removed.
        b_k, a_k = self.pair()
        for (sec, name), val in footprint.HOST_KERNEL_LIVE.items():
            b_k[sec][name], a_k[sec][name] = {"value": "0"}, {"value": val}
        self.set_both(b_k, a_k, "packages", "seeddesk-host-install", {"state": "config-files", "wanted": "deinstall", "version": "1", "error": "ok"})
        self.assertPasses(b_k, a_k)
        for mutate, exp in (
            (lambda b, a: a.update(label="after-uninstall-reboot"), len(footprint.HOST_KERNEL_LIVE)),
            (lambda b, a: [d["packages"]["seeddesk-host-install"].update(state="installed") for d in (b, a)], len(footprint.HOST_KERNEL_LIVE)),
            (lambda b, a: a["sysctl"].update({"kernel.task_delayacct": {"value": "2"}}), 1),
        ):
            bc, ac = copy.deepcopy(b_k), copy.deepcopy(a_k)
            mutate(bc, ac)
            self.assertUnexpectedCount(bc, ac, exp)
        # DDC tombstone: pre-reboot and root-private only.
        def add_tombstone(data, mode=None):
            for p, (kind, wanted) in footprint.DDC_TOMBSTONE.items():
                data["files"][p] = {"type": kind, "mode": mode or wanted, "uid": 0, "gid": 0, "sha256": None if kind == "directory" else "record"}
        b_t, a_t = self.pair()
        add_tombstone(a_t)
        self.assertPasses(b_t, a_t)
        for label, mode in (("after-uninstall-reboot", None), ("after-uninstall", "0755")):
            bt, at = self.pair(label)
            add_tombstone(at, mode)
            self.assertUnexpectedCount(bt, at, len(footprint.DDC_TOMBSTONE))
        a_t["files"]["/run/seeddesk-ddc-access/other"] = file_record()
        self.assertUnexpectedKeys(b_t, a_t, {"/run/seeddesk-ddc-access/other"})

    def test_named_stock_desktop_login_and_mintupdate_files(self):
        before, after = self.pair()
        for path in ("/etc/cups/subscriptions.conf", "/etc/cups/subscriptions.conf.O", "/var/lib/apt/daily_lock"):
            gid = 7 if path.startswith("/etc/cups/") else 0
            before["files"][path], after["files"][path] = file_record(gid=gid), file_record(gid=gid, sha256="churn", size=50)
        for path in ("/home/seedtest/.config/dconf/user", "/home/seedtest/.cache/gstreamer-1.0/registry.x86_64.bin",
                     "/home/seedtest/.cache/event-sound-cache.tdb.x86_64-pc-linux-gnu"):
            after["files"][path] = file_record(uid=1000, gid=1000, mode="0600")
        self.assertEqual(len(self.assertPasses(before, after)["expected"]), 6)
        for path in tuple(after["files"]):
            orig = dict(after["files"][path])
            for mut in ({"type": "symlink"}, {"uid": 1234}, {"mode": "0777"}, {"error": "denied"}):
                after["files"][path] = {**orig, **mut}
                self.assertIn(path, self.unexpected_keys(before, after))
            after["files"][path] = orig
        for path in ("/etc/cups/subscriptions.conf.extra", "/var/lib/apt/daily_lock/child", "/var/lib/apt/seeddesk",
                     "/home/seedtest/.config/dconf/user/seeddesk", "/home/seedtest/.cache/gstreamer-1.0/seeddesk.bin",
                     "/home/seedtest/.cache/gstreamer-1.0/registry.x86_64.bin/child", "/home/seedtest/.cache/event-sound-cache.tdb/child",
                     "/home/seedtest/.cache/seeddesk", "/home/seedtest/.config/seeddesk/preferences",
                     "/home/seedtest/.cache/gstreamer-1.0/registry.seeddesk.bin", "/home/seedtest/.cache/event-sound-cache.tdb.seeddesk"):
            after["files"][path] = file_record()
        self.assertUnexpectedCount(before, after, 11)
        self.assertTrue(all(footprint.filter_index("files", p) is None for p in after["files"]))
        # User umask 0664 accepted for test-account desktop churn, never for system stock files.
        b_u, a_u = self.pair()
        dconf = "/home/seedtest/.config/dconf/user"
        b_u["files"][dconf] = file_record(uid=1000, gid=1000, mode="0664")
        a_u["files"][dconf] = file_record(uid=1000, gid=1000, mode="0664", sha256="churn", size=8464)
        self.assertPasses(b_u, a_u)
        self._assert_mutations_fail(b_u, a_u, (
            lambda b, a: b["files"][dconf].update(mode="0644"),
            lambda b, a: a["files"][dconf].update(uid=0),
        ), expected_key=dconf)
        for path, gid in (("/var/lib/apt/daily_lock", 0), ("/etc/cups/subscriptions.conf", 7)):
            a_u["files"][path] = file_record(gid=gid, mode="0664")
        self.assertUnexpectedKeys(b_u, a_u, {"/var/lib/apt/daily_lock", "/etc/cups/subscriptions.conf"})
        # MintUpdate daily record: exact, user-owned, hashed, not removable.
        b_m, a_m = self.pair()
        mpath = "/home/seedtest/.linuxmint/mintupdate/updates.json"
        a_m["files"][mpath] = file_record(uid=1000, gid=1000)
        self.assertPasses(b_m, a_m)
        b_m["files"][mpath] = file_record(uid=1000, gid=1000, sha256="yesterday")
        self.assertPasses(b_m, a_m)
        self.assertIsNone(footprint.filter_index("files", mpath))
        self._assert_mutations_fail(b_m, a_m, [
            *(lambda b, a, _m=m: a["files"][mpath].update(_m) for m in ({"type": "symlink"}, {"uid": 0}, {"gid": 0}, {"mode": "0600"}, {"error": "denied"})),
            lambda b, a: a["files"].clear(),
        ], expected_key=mpath)
        for name in ("updates.json.old", "updates.json/child", "seeddesk.json", "settings.json"):
            a_m["files"]["/home/seedtest/.linuxmint/mintupdate/" + name] = dict(a_m["files"][mpath])
        self.assertUnexpectedCount(b_m, a_m, 4)
        # Existing-only login desktop files + plymouth boot-duration.
        login_paths = {"/home/seedtest/.config/ibus/bus/d8cd9dcceb9647158a9f13495b813caf-unix-0": (1000, "0664"),
                       "/home/seedtest/.config/nemo/desktop-metadata": (1000, "0664"),
                       "/home/seedtest/.local/share/evolution/addressbook/system/contacts.db": (1000, "0644"),
                       "/var/lib/plymouth/boot-duration": (0, "0644")}
        b_l, a_l = self.pair()
        for path, (uid, mode) in login_paths.items():
            b_l["files"][path] = file_record(uid=uid, gid=uid, mode=mode)
            a_l["files"][path] = file_record(uid=uid, gid=uid, mode=mode, sha256="login")
        self.assertPasses(b_l, a_l)
        for path, (uid, _) in login_paths.items():
            self._assert_mutations_fail(b_l, a_l, (
                lambda b, a, _p=path: b["files"].pop(_p),
                lambda b, a, _p=path, _u=uid: a["files"][_p].update(uid=0 if _u else 1000),
                lambda b, a, _p=path: a["files"][_p].update(mode="0666"),
                lambda b, a, _p=path: a["files"][_p].update(type="symlink"),
            ), expected_key=path)
        for path in ("/home/seedtest/.config/ibus/bus/seeddesk-unix-0", "/home/seedtest/.config/ibus/bus/d8cd9dcceb9647158a9f13495b813caf-unix-0.seeddesk",
                     "/home/seedtest/.config/nemo/seeddesk", "/home/seedtest/.local/share/evolution/addressbook/seeddesk/contacts.db"):
            b_l["files"][path], a_l["files"][path] = file_record(uid=1000, gid=1000, mode="0664"), file_record(uid=1000, gid=1000, mode="0664", sha256="changed")
        self.assertUnexpectedCount(b_l, a_l, 4)

    def test_evolutions_empty_calendar_and_tasks_need_their_folder_writer_and_time(self):
        early, created, late = ("2026-12-18T%s" % time for time in (
            "21:19:17.537632+00:00", "22:46:20.000001Z", "22:47:05.059914+00:00"))
        factory = footprint.EVOLUTION_CALENDAR_FACTORY
        for profile, mode, wrong in (("mint", "0664", "0644"), ("ubuntu", "0664", "0644"), ("fedora", "0644", "0664")):
            self.assertLessEqual(footprint.EVOLUTION_EVIDENCE.keys(), footprint.BOUNDED_FILE_EVIDENCE[profile].keys())
            for path in (footprint.EVOLUTION_SYSTEM_CALENDAR, footprint.EVOLUTION_SYSTEM_TASKS):
                before, after = self.pair(profile=profile)
                folder = path.rsplit("/", 1)[0]
                self.set_both(before, after, "files", folder, dir_record(mode="0700", uid=1000, gid=1000))
                self.set_both(before, after, "files", factory, file_record(mode="0755"))
                before["captured_at"], after["captured_at"] = early, late
                after["files"][path] = empty_calendar(created, mode=mode)
                self.assertPasses(before, after)
                with_event = after["files"][path]["content_evidence"].replace("END:V", "BEGIN:VEVENT\r\nEND:VEVENT\r\nEND:V")
                for name, mutate in (
                        ("no folder", lambda b, a, f=folder: b["files"].pop(f)),
                        ("changed writer", lambda b, a: a["files"][factory].update(sha256="edited")),
                        ("mode", lambda b, a, p=path, m=wrong: a["files"][p].update(mode=m)),
                        ("owner", lambda b, a, p=path: a["files"][p].update(uid=0)),
                        ("an event", lambda b, a, p=path, m=mode, t=with_event: a["files"].update({p: content_record(t, uid=1000, gid=1000, mode=m)})),
                        ("other digest", lambda b, a, p=path: a["files"][p].update(sha256="other")),
                        ("no evidence", lambda b, a, p=path: a["files"][p].pop("content_evidence")),
                        ("older than the baseline", lambda b, a, p=path, m=mode: a["files"].update({p: empty_calendar("2026-12-18T21:19:17.000000Z", mode=m)})),
                        ("newer than the capture", lambda b, a, p=path, m=mode: a["files"].update({p: empty_calendar("2026-12-18T22:47:06.000000Z", mode=m)}))):
                    with self.subTest(profile=profile, path=path, change=name):
                        old, new = copy.deepcopy(before), copy.deepcopy(after)
                        mutate(old, new)
                        self.assertIn(path, self.unexpected_keys(old, new))

    def test_a_gvfs_journal_may_only_gain_entries(self):
        def journal(entries, tag=0x3A056A0B, size=footprint.GVFS_JOURNAL_SIZE, count=None):
            body = b"".join(entries)
            header = b"\xda\x1ajour\x01\x00" + struct.pack(">III", tag, size, len(entries) if count is None else count)
            return (header + body).ljust(footprint.GVFS_JOURNAL_SIZE, b"\0")
        def entry(path):
            length = struct.pack(">I", 22 + len(path))
            return length + b"\1" * 12 + b"\0" + path + b"\0" + length
        one, two = entry(b"/Desktop"), entry(b"/Documents")
        read = footprint_collect.gvfs_journal_entries
        digests = read(journal([one, two]), "3a056a0b")
        self.assertEqual(digests, [hashlib.sha256(one).hexdigest(), hashlib.sha256(two).hexdigest()])
        self.assertEqual(read(journal([]), "3a056a0b"), [])
        for name, content, tag in (("another file's tag", journal([one]), "3a056a0c"), ("size", journal([one], size=64), "3a056a0b"),
                                   ("magic", b"X" + journal([one])[1:], "3a056a0b"), ("count", journal([one], count=2), "3a056a0b"),
                                   ("torn entry", journal([one[:-1] + b"\1"]), "3a056a0b"), ("short", journal([one])[:-1], "3a056a0b")):
            with self.subTest(journal=name):
                self.assertIsNone(read(content, tag))
        path, daemon = "/home/seedtest/.local/share/gvfs-metadata/home-3a056a0b.log", footprint.GVFS_METADATA_DAEMON
        for profile, mode in footprint.GVFS_JOURNAL_MODES.items():
            before, after = self.pair(profile=profile)
            self.set_both(before, after, "files", daemon, file_record(mode="0755"))
            record = file_record(uid=1000, gid=1000, mode=mode, size=footprint.GVFS_JOURNAL_SIZE)
            before["files"][path] = {**record, "gvfs_journal": digests[:1]}
            after["files"][path] = {**record, "sha256": "appended", "gvfs_journal": digests}
            self.assertPasses(before, after)
            for name, mutate in (
                    ("rewritten entry", lambda b, a: a["files"][path].update(gvfs_journal=digests[::-1])),
                    ("lost entry", lambda b, a: a["files"][path].update(gvfs_journal=[])),
                    ("no new entry", lambda b, a: a["files"][path].update(gvfs_journal=digests[:1])),
                    ("invalid journal", lambda b, a: a["files"][path].update(gvfs_journal=None)),
                    ("no baseline evidence", lambda b, a: b["files"][path].pop("gvfs_journal")),
                    ("size", lambda b, a: a["files"][path].update(size=65536)),
                    ("mode", lambda b, a: a["files"][path].update(mode="0666")),
                    ("owner", lambda b, a: a["files"][path].update(uid=0)),
                    ("changed daemon", lambda b, a: a["files"][daemon].update(sha256="edited"))):
                with self.subTest(profile=profile, change=name):
                    old, new = copy.deepcopy(before), copy.deepcopy(after)
                    mutate(old, new)
                    self.assertIn(path, self.unexpected_keys(old, new))

    def test_a_gvfs_tree_may_be_met_while_it_is_replaced(self):
        root, daemon = "/home/seedtest/.local/share/gvfs-metadata/", footprint.GVFS_METADATA_DAEMON
        temporary = root + "root.8VWW03"
        for profile in footprint.GVFS_JOURNAL_MODES:
            before, after = self.pair(profile=profile)
            self.set_both(before, after, "files", daemon, file_record(mode="0755"))
            self.set_both(before, after, "files", root + "root", file_record(uid=1000, gid=1000, mode="0600"))
            after["files"][temporary] = file_record(uid=1000, gid=1000, mode="0600", sha256="new tree")
            self.assertPasses(before, after)
            earlier, later = copy.deepcopy(before), copy.deepcopy(after)
            earlier["files"][temporary] = later["files"].pop(temporary)
            self.assertPasses(earlier, later)
            for name, key, mutate in (
                    ("no tree of this kind", temporary, lambda b, a: b["files"].pop(root + "root")),
                    ("another kind", root + "home.8VWW03", lambda b, a: a["files"].update({root + "home.8VWW03": a["files"].pop(temporary)})),
                    ("another name", root + "root.backup1", lambda b, a: a["files"].update({root + "root.backup1": a["files"].pop(temporary)})),
                    ("mode", temporary, lambda b, a: a["files"][temporary].update(mode="0644")),
                    ("owner", temporary, lambda b, a: a["files"][temporary].update(uid=0)),
                    ("directory", temporary, lambda b, a: a["files"].update({temporary: dir_record(uid=1000, gid=1000, mode="0600")})),
                    ("changed daemon", temporary, lambda b, a: a["files"][daemon].update(sha256="edited"))):
                with self.subTest(profile=profile, change=name):
                    old, new = copy.deepcopy(before), copy.deepcopy(after)
                    mutate(old, new)
                    self.assertIn(key, self.unexpected_keys(old, new))

    def test_fwupd_metadata_and_pending_database_rules(self):
        before, after = self.pair()
        prefix = "/var/lib/fwupd/metadata"
        for path in (prefix, prefix + "/lvfs"):
            after["files"][path] = dir_record()
        for base in ("metadata", "firmware"):
            for ext in ("gz", "xz", "zst"):
                for suf in ("", ".jcat"):
                    after["files"][f"{prefix}/lvfs/{base}.xml.{ext}{suf}"] = file_record()
        for root in footprint.FWUPD_REMOTE_ROOTS:
            b, a = copy.deepcopy(before), copy.deepcopy(after)
            b["files"][root + "lvfs.conf"] = a["files"][root + "lvfs.conf"] = file_record()
            self.assertEqual(len(self.assertPasses(b, a)["expected"]), 14)
        self.assertEqual(self.result(before, after)["expected"], [])
        cfg = "/etc/fwupd/remotes.d/lvfs.conf"
        before["files"][cfg] = after["files"][cfg] = file_record()
        for path in (prefix + "/new/metadata.xml.gz", prefix + "/lvfs/firmware.cab", prefix + "/lvfs/metadata.xml.gz.bak",
                     prefix + "/lvfs/metadata.xml.gz/child", "/var/lib/fwupd/pending.db"):
            after["files"][path] = file_record()
        self.assertUnexpectedCount(before, after, 7)
        # Firmware metadata updates keep config, metadata, and non-matching leaves strict.
        b2, a2 = self.pair()
        leaf = prefix + "/lvfs/firmware.xml.zst"
        b2["files"][cfg] = a2["files"][cfg] = file_record()
        for p in (leaf, leaf + ".jcat"):
            b2["files"][p], a2["files"][p] = file_record(), file_record(sha256="refresh")
        self.assertEqual(len(self.assertPasses(b2, a2)["expected"]), 2)
        self._assert_mutations_fail(b2, a2, (
            lambda b, a: a["files"].__setitem__(cfg, file_record(sha256="changed-config")),
            *(lambda b, a, _m=m: a["files"][leaf].update(_m) for m in ({"type": "symlink"}, {"uid": 123}, {"mode": "0600"}, {"error": "denied"})),
        ))
        for name in ("firmware.xml.zst.bak", "firmware.xml.zst/child", "other.xml.zst", "firmware-testing.xml.zst"):
            a2["files"][prefix + "/lvfs/" + name] = file_record()
        a2["files"][prefix + "/seeddesk/firmware.xml.zst"] = file_record()
        b2["files"]["/etc/fwupd/remotes.d/seeddesk.conf"] = a2["files"]["/etc/fwupd/remotes.d/seeddesk.conf"] = file_record()
        self.assertUnexpectedCount(b2, a2, 5)
        # fwupd pending.db requires enabled timer and unchanged firmware table row counts.
        rows = {t: 0 for t in footprint.FWUPD_PENDING_TABLES}
        b3, a3 = self.pair()
        self.set_both(b3, a3, "system_units", "fwupd-refresh.timer", {"state": "enabled", "preset": "enabled"})
        b3["files"][footprint.FWUPD_PENDING] = file_record(fwupd_rows=rows)
        a3["files"][footprint.FWUPD_PENDING] = file_record(sha256="score", size=49152, fwupd_rows=dict(rows))
        self.assertPasses(b3, a3)
        self._assert_mutations_fail(b3, a3, (
            lambda b, a: a["files"][footprint.FWUPD_PENDING].update(fwupd_rows={**rows, "history": 1}),
            lambda b, a: a["files"][footprint.FWUPD_PENDING].update(fwupd_rows=None),
            lambda b, a: a["files"][footprint.FWUPD_PENDING].update(mode="0600"),
            lambda b, a: [d["system_units"].pop("fwupd-refresh.timer") for d in (b, a)],
        ), expected_key=footprint.FWUPD_PENDING)

    def test_anacron_plocate_group_backups_and_hints_kept_rules(self):
        text = "# comment\nSHELL=/bin/sh\nRANDOM_DELAY = 45\n1 5 cron.daily true\n7 10 cron.weekly true\n@monthly 15 cron.monthly true\n"
        self.assertEqual(footprint_collect.parse_anacron_jobs(text), ["cron.daily", "cron.monthly", "cron.weekly"])
        for bad in ("1 5 cron.daily", "1 x cron.daily true", "1 5 ../seeddesk true", "garbage"):
            with self.assertRaises(ValueError):
                footprint_collect.parse_anacron_jobs(bad)
        b_a, a_a = self.pair()
        b_a["anacron_jobs"] = ["cron.daily", "seeddesk"]
        apath = "/var/spool/anacron/cron.daily"
        a_a["files"][apath] = file_record(mode="0600")
        self.assertPasses(b_a, a_a)
        b_a["files"][apath] = file_record(mode="0600", sha256="previous-day")
        self.assertPasses(b_a, a_a)
        for name in ("new-job", "seeddesk", "cron.daily/child"):
            a_a["files"]["/var/spool/anacron/" + name] = file_record()
        a_a["files"]["/var/lib/anacron/cron.daily"] = file_record()
        self.assertUnexpectedCount(b_a, a_a, 4)
        a_a["files"][apath]["type"] = "symlink"
        self.assertUnexpectedCount(b_a, a_a, 5)
        # plocate.db requires timer, plocate group, and exact metadata.
        b_p, a_p = self.pair()
        ppath = "/var/lib/plocate/plocate.db"
        self.set_both(b_p, a_p, "system_units", "plocate-updatedb.timer", {"state": "enabled"})
        self.set_both(b_p, a_p, "groups", "plocate", {"gid": 110, "members": []})
        a_p["files"][ppath] = file_record(gid=110, mode="0640", sha256="rebuilt")
        self.assertPasses(b_p, a_p)
        b_p["files"][ppath] = file_record(gid=110, mode="0640")
        self.assertPasses(b_p, a_p)
        self._assert_mutations_fail(b_p, a_p, [
            *(lambda b, a, _m=m: a["files"][ppath].update(_m) for m in ({"uid": 1000}, {"gid": 0}, {"mode": "0644"}, {"type": "symlink"}, {"error": "denied"})),
            lambda b, a: b["system_units"].clear(),
            lambda b, a: b["groups"].pop("plocate"),
            lambda b, a: a["files"].clear(),
        ], expected_key=ppath)
        for name in ("plocate.db.seeddesk", "seeddesk.db", "plocate.db/child"):
            a_p["files"]["/var/lib/plocate/" + name] = dict(a_p["files"][ppath])
        self.assertUnexpectedCount(b_p, a_p, 3)
        # Group backups may hold only removed test-account device membership.
        for path in footprint.GROUP_BACKUPS:
            with self.subTest(path=path):
                b_g, a_g = self.pair()
                self.set_both(b_g, a_g, "files", path[:-1], file_record(sha256="baseline-primary"))
                b_g["files"][path] = file_record(sha256="baseline-backup")
                a_g["files"][path] = file_record(sha256="with-membership", without_test_membership_sha256="baseline-primary")
                self.assertPasses(b_g, a_g)
                a_g["files"][path]["without_test_membership_sha256"] = "baseline-backup"
                self.assertPasses(b_g, a_g)
                self._assert_mutations_fail(b_g, a_g, [
                    lambda b, a, _m=m: a["files"][path].update(_m)
                    for m in ({"without_test_membership_sha256": "another-change"}, {"without_test_membership_sha256": None}, {"mode": "0666"}, {"uid": 1000})
                ], expected_key=path)
        b_h, a_h = self.pair()
        a_h["packages"]["ffmpeg:amd64"] = {"state": "installed", "wanted": "install", "version": "7", "error": "ok"}
        a_h["apt_auto"]["ffmpeg"] = True
        a_h["files"].update({"/usr/bin/ffmpeg": file_record(), "/usr/share/info/ffmpeg.info.gz": file_record()})
        for p in footprint.INFO_INDEX:
            b_h["files"][p], a_h["files"][p] = file_record(), file_record(sha256="indexed")
        a_h["autoremove_hints_kept"] = {"packages": ["ffmpeg:amd64"], "files": ["/usr/bin/ffmpeg", "/usr/share/info/ffmpeg.info.gz"]}
        self.assertPasses(b_h, a_h)
        a_h["autoremove_hints_kept"] = {"packages": [], "files": []}
        self.assertUnexpectedCount(b_h, a_h, 6)
        a_h["autoremove_hints_kept"] = {"packages": ["ffmpeg:amd64"], "files": ["/usr/bin/ffmpeg"]}
        self.assertUnexpectedKeys(b_h, a_h, {"/usr/share/info/dir", "/usr/share/info/dir.old", "/usr/share/info/ffmpeg.info.gz"})
        pkg = "/usr/lib/python3/dist-packages/setuptools"
        b_py, a_py = self.pair()
        a_py["autoremove_hints_kept"] = {"packages": [], "files": [pkg, pkg + "/dist.py"]}
        for p in (pkg + "/__pycache__", pkg + "/__pycache__/dist.cpython-312.pyc"):
            a_py["files"][p] = file_record()
        self.assertPasses(b_py, a_py)
        for p in (pkg + "/__pycache__/other.cpython-312.pyc", "/usr/lib/python3/dist-packages/elsewhere/__pycache__",
                  pkg + "/__pycache__/dist.cpython-312.pyc.extra"):
            a_py["files"][p] = file_record()
            self.assertUnexpectedKeys(b_py, a_py, [p])
            del a_py["files"][p]
        for setup_pair, exp_key in (
            (lambda b, a: (b["packages"].__setitem__("ffmpeg:amd64", {"state": "installed", "version": "6"}),
                           a["packages"].__setitem__("ffmpeg:amd64", {"state": "installed", "version": "7"}),
                           a.__setitem__("autoremove_hints_kept", {"packages": ["ffmpeg:amd64"], "files": []})), "ffmpeg:amd64"),
            (lambda b, a: (a["packages"].__setitem__("seeddesk-host-install", {"state": "installed"}),
                           a.__setitem__("autoremove_hints_kept", {"packages": ["seeddesk-host-install"], "files": []})), "seeddesk-host-install"),
        ):
            bx, ax = self.pair()
            setup_pair(bx, ax)
            self.assertUnexpectedKeys(bx, ax, [exp_key])

    def test_session_scopes_stock_units_modprobe_and_pid_scopes(self):
        b, a = self.pair()
        for data, name, preset in ((b, "session-1.scope", None), (a, "session-9.scope", "-")):
            data["system_units"][name] = {"state": "transient", "preset": preset}
            data["runtime_system_units"][name] = dict(footprint.HEALTHY_SCOPE)
        self.assertEqual(len(self.assertPasses(b, a)["expected"]), 4)
        self._assert_mutations_fail(b, a, (
            lambda b, a: a["runtime_system_units"].__setitem__("session-9.scope", {"load": "loaded", "active": "failed", "sub": "failed"}),
            lambda b, a: a["runtime_system_units"].__setitem__("session-9.scope", {}),
            lambda b, a: a["runtime_system_units"].__setitem__("session-9.scope", {"load": "not-found", "active": "active", "sub": "running"}),
            lambda b, a: a["system_units"]["session-9.scope"].__setitem__("state", "enabled"),
            lambda b, a: a["system_units"].__setitem__("session-9.scope", {"state": "transient", "preset": "enabled"}),
            lambda b, a: b["system_units"].__setitem__("session-9.scope", {"state": "disabled", "preset": None}),
        ), expected_key="session-9.scope")
        for name in ("session-seeddesk.scope", "session-0.scope", "session-9.scope/child", "new.timer"):
            a["system_units"][name], a["runtime_system_units"][name] = {"state": "transient", "preset": "-"}, dict(footprint.HEALTHY_SCOPE)
        self.assertUnexpectedCount(b, a, 8)
        # All STOCK_UNITS (including anacron.service and fwupd.service) require baseline state & section.
        dead = {"load": "loaded", "active": "inactive", "sub": "dead"}
        for unit, (listing, state) in footprint.STOCK_UNITS.items():
            runtime = "runtime_user_units" if listing == "global_user_units" else "runtime_system_units"
            other = "runtime_system_units" if runtime == "runtime_user_units" else "runtime_user_units"
            healthy = footprint.STOCK_UNIT_STATES[unit.rsplit(".", 1)[1]]
            with self.subTest(unit=unit):
                bu, au = self.pair()
                self.set_both(bu, au, listing, unit, {"state": state, "preset": "-"})
                bu[runtime][unit], au[runtime][unit] = healthy[1], healthy[0]
                self.assertPasses(bu, au)
                del bu[runtime][unit]
                self.assertPasses(bu, au)
                bu[runtime][unit], au[runtime] = healthy[0], {}
                self.assertPasses(bu, au)
                bu[runtime], au[runtime] = {}, {unit: healthy[0]}
                for broken in ({"load": "loaded", "active": "failed", "sub": "failed"},
                               {"load": "not-found", "active": "active", "sub": "running"},
                               {"load": "loaded", "active": "active", "sub": "exited"},
                               *(() if unit.endswith(".service") else (dead,))):
                    au[runtime][unit] = broken
                    self.assertUnexpectedKeys(bu, au, [unit])
                au[runtime][unit] = {"load": "loaded", "active": "activating", "sub": "start"}
                self.assertUnexpectedKeys(bu, au, [] if unit in footprint.STOCK_SLOW_STARTERS else [unit])
                au[runtime][unit] = healthy[0]
                self.set_both(bu, au, listing, unit, {"state": "masked" if state != "masked" else "static", "preset": "-"})
                self.assertUnexpectedKeys(bu, au, [unit])
                self.set_both(bu, au, listing, unit, {"state": state, "preset": "-"})
                au[other][unit] = healthy[0]
                self.assertUnexpectedKeys(bu, au, [unit])
                del au[other][unit]
                au[runtime]["seeddesk-" + unit] = healthy[0]
                self.assertUnexpectedKeys(bu, au, ["seeddesk-" + unit])
        bm, am = self.pair()
        munit = "modprobe@sd_mod.service"
        self.set_both(bm, am, "system_units", "modprobe@.service", {"state": "static", "preset": "-"})
        am["runtime_system_units"][munit] = dead
        self.assertPasses(bm, am)
        bm["runtime_system_units"][munit], am["runtime_system_units"] = dead, {}
        self.assertPasses(bm, am)
        bm["runtime_system_units"], am["runtime_system_units"] = {}, {munit: dead}
        self._assert_mutations_fail(bm, am, (
            lambda b, a: a["runtime_system_units"].__setitem__(munit, {"load": "loaded", "active": "failed", "sub": "failed"}),
            lambda b, a: a["runtime_system_units"].__setitem__(munit, {"load": "loaded", "active": "active", "sub": "exited"}),
            lambda b, a: a["runtime_system_units"].__setitem__(munit, {"load": "not-found", "active": "inactive", "sub": "dead"}),
            lambda b, a: [d["system_units"].pop("modprobe@.service") for d in (b, a)],
        ), expected_key=munit)
        am["runtime_system_units"] = {munit: dead, "modprobe@seeddesk.service": dead, "modprobe@uinput.service": dead}
        self.assertUnexpectedKeys(bm, am, {"modprobe@seeddesk.service", "modprobe@uinput.service"})
        bp, ap = self.pair()
        for did in ("nm-applet", "seeddesk-app", "cinnamon-settings"):
            self.set_both(bp, ap, "files", f"/usr/share/applications/{did}.desktop", file_record())
        bp["runtime_user_units"][r"app-glib-nm\x2dapplet-1234.scope"] = dict(footprint.HEALTHY_SCOPE)
        ap["runtime_user_units"][r"app-glib-nm\x2dapplet-5678.scope"] = dict(footprint.HEALTHY_SCOPE)
        for sec in ("runtime_system_units", "runtime_user_units"):
            bp[sec]["run-123.scope"] = dict(footprint.HEALTHY_SCOPE)
            ap[sec]["app-glib-cinnamon-settings-456.scope"] = dict(footprint.HEALTHY_SCOPE)
        self.assertEqual(len(self.assertPasses(bp, ap)["expected"]), 6)
        bad_scopes = (r"app-glib-seeddesk\x2dapp-1.scope", r"app-glib-unknown\x2dapp-2.scope",
                      r"app-glib-nm\x2Fapplet-3.scope", r"app-glib-nm\x2applet-4.scope",
                      r"app-glib-\x73eeddesk-5.scope", r"app-gnome-nm\x2dapplet-6.scope",
                      "run-deadbeef.scope", "app-glib-unknown-1.scope", "app-glib-seeddesk-1.scope",
                      "SeedDesk-42.scope", "run-0.scope")
        for name in bad_scopes:
            ap["runtime_user_units"][name] = dict(footprint.HEALTHY_SCOPE)
        ap["runtime_user_units"][r"app-glib-nm\x2dapplet-7.scope"] = {**footprint.HEALTHY_SCOPE, "active": "failed"}
        ap["runtime_user_units"]["run-999.scope"] = {**footprint.HEALTHY_SCOPE, "active": "failed"}
        self.assertUnexpectedCount(bp, ap, len(bad_scopes) + 2)
        bp["files"].clear()
        ap["files"].clear()
        self.assertEqual([e["key"] for e in self.result(bp, ap)["expected"]], ["run-123.scope", "run-123.scope"])

    def test_touchegg_ibus_sampling_rate_shared_parents_and_narrow_rules(self):
        tdir, tlock = footprint.TOUCHEGG_DIRECTORY, footprint.TOUCHEGG_DIRECTORY + "/.touchegg:0.lock"
        bt, at = self.pair()
        self.set_both(bt, at, "files", "/etc/xdg/autostart/touchegg.desktop", file_record())
        at["files"].update({tdir: dir_record(uid=1000, gid=1000),
                            tlock: file_record(uid=1000, gid=1000, mode="0640", size=0, sha256="empty")})
        self.assertPasses(bt, at)
        self._assert_mutations_fail(bt, at, (
            lambda b, a: a["files"].__setitem__(tdir + "/touchegg.conf", file_record(uid=1000, gid=1000)),
            lambda b, a: a["files"][tlock].__setitem__("size", 4),
            lambda b, a: [d["files"].pop("/etc/xdg/autostart/touchegg.desktop") for d in (b, a)],
        ))
        bi, ai = self.pair()
        sock = {"type": "socket", "uid": 1000, "gid": 1000, "mode": "0775", "size": 0, "sha256": None}
        self.set_both(bi, ai, "files", "/home/seedtest/.cache/ibus/dbus-2cgh8dF2", sock)
        ai["files"]["/home/seedtest/.cache/ibus/dbus-bOEQ7lvG"] = dict(sock)
        self.assertPasses(bi, ai)
        for key, rec in (("/home/seedtest/.cache/ibus/dbus-bOEQ7lvG", {**sock, "type": "file"}),
                         ("/home/seedtest/.cache/ibus/dbus-bOEQ7lvG", {**sock, "uid": 0}),
                         ("/home/seedtest/.cache/ibus/dbus-seeddesk", dict(sock)),
                         ("/home/seedtest/.cache/ibus/dbus-bOEQ7lvG/child", dict(sock))):
            trial = {k: v for k, v in ai["files"].items() if k != "/home/seedtest/.cache/ibus/dbus-bOEQ7lvG"}
            trial[key] = rec
            self.assertUnexpectedKeys(bi, {**ai, "files": trial}, [key])
        del bi["files"]["/home/seedtest/.cache/ibus/dbus-2cgh8dF2"]
        self.assertUnexpectedKeys(bi, ai, {"/home/seedtest/.cache/ibus/dbus-2cgh8dF2", "/home/seedtest/.cache/ibus/dbus-bOEQ7lvG"})
        # Sampling rate: reductions and reboot-only reset to 100000.
        key = "kernel.perf_event_max_sample_rate"
        self.assertIsNone(footprint.filter_index("sysctl", key))
        br, ar = self.pair("after-control-reboot")
        for old, new, boot, ok in (
            ("100000", "50000", BOOT_ID, True), ("100000", "200000", BOOT_ID, False),
            ("100000", "0", BOOT_ID, False), ("100000", "invalid", BOOT_ID, False),
            ("50000", "100000", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", True),
            ("50000", "100000", BOOT_ID, False), ("50000", "100000", None, False),
            ("50000", "100000", "", False), ("50000", "100000", "invalid", False),
            ("50000", "75000", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", False),
            ("50000", "100001", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", False),
            ("0", "100000", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", False),
            ("invalid", "100000", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", False),
        ):
            with self.subTest(old=old, new=new, boot=boot):
                br["sysctl"][key], ar["sysctl"][key], ar["boot_id"] = {"value": old}, {"value": new}, boot
                self.assertEqual(self.result(br, ar)["verdict"], "passed" if ok else "failed")
        br["sysctl"][key], ar["sysctl"][key], ar["boot_id"] = {"value": "100000"}, {"value": "50000"}, BOOT_ID
        for other in ("kernel.perf_event_paranoid", "kernel.task_delayacct", "fs.inotify.max_user_instances"):
            ar["sysctl"][other] = {"value": "1"}
        self.assertUnexpectedCount(br, ar, 3)
        # A stock kernel warning in the baseline boot: only its exact flag, and only cleared by a reboot.
        key, rebooted = "kernel.tainted", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
        for profile in footprint.EXPECTED_BY_PROFILE:
            bk, ak = self.pair("after-control-reboot", profile=profile)
            for old, new, boot, ok in (
                ("512", "0", rebooted, True), ("512", "0", BOOT_ID, False), ("512", "0", None, False),
                ("0", "512", rebooted, False), ("0", "512", BOOT_ID, False), ("512", "4096", rebooted, False),
                ("512", "4608", rebooted, False), ("4608", "512", rebooted, False), ("4608", "0", rebooted, False),
                ("128", "0", rebooted, False),
            ):
                with self.subTest(profile=profile, old=old, new=new, boot=boot):
                    bk["sysctl"][key], ak["sysctl"][key], ak["boot_id"] = {"value": old}, {"value": new}, boot
                    self.assertEqual(self.result(bk, ak)["verdict"], "passed" if ok else "failed")
            # A baseline that already held SeedDesk's package proves nothing about the stock kernel.
            bk["sysctl"][key], ak["sysctl"][key], ak["boot_id"] = {"value": "512"}, {"value": "0"}, rebooted
            self.set_both(bk, ak, "packages", footprint.HOST_CLAIMS[0], {"state": "installed", "version": "1"})
            self.assertUnexpectedKeys(bk, ak, {key})
        # Shared parent directories + profile-scoped 0775 umask on gstreamer-1.0.
        for path, uid in (("/root/.cache", 0), ("/home/seedtest/.local/share/icons", 1000),
                          ("/home/seedtest/.cache/gstreamer-1.0", 1000)):
            bs, as_ = self.pair()
            as_["files"][path] = dir_record(uid=uid, gid=uid)
            self.assertPasses(bs, as_)
            as_["files"][path + "/seeddesk-leftover"] = file_record()
            self.assertUnexpectedCount(bs, as_, 2)
            as_["files"].pop(path + "/seeddesk-leftover")
            as_["files"][path]["type"] = "symlink"
            self.assertUnexpectedCount(bs, as_, 1)
        bs, as_ = self.pair()
        as_["files"]["/root/.cache"] = dir_record(mode="0700")
        as_["filtered_entries"]["/root/.cache/mesa_shader_cache/cache"] = {"filter": "/root/.cache/mesa_shader_cache"}
        self.assertPasses(bs, as_)
        self._assert_mutations_fail(bs, as_, (lambda b, a: a["files"]["/root/.cache"].update(uid=1000),
                                              lambda b, a: a["files"]["/root/.cache"].update(mode="0775")))
        for profile, allowed in (("mint", True), ("ubuntu", True), ("arch", False)):
            bg, ag = self.pair(profile=profile)
            ag["files"]["/home/seedtest/.cache/gstreamer-1.0"] = dir_record(mode="0775", uid=1000, gid=1000)
            ag["files"]["/home/seedtest/.cache/gstreamer-1.0/registry.x86_64.bin"] = file_record(mode="0600", uid=1000, gid=1000)
            self.assertEqual(self.result(bg, ag)["verdict"], "passed" if allowed else "failed", profile)
        bg, ag = self.pair()
        ag["files"]["/home/seedtest/.cache/gstreamer-1.0"] = dir_record(mode="0777", uid=1000, gid=1000)
        self.assertFails(bg, ag)
        ba, aa = self.pair()
        ba["files"]["/etc/apparmor.d/disable"] = dir_record()
        self.assertFails(ba, aa)
        def verdict_ctx(b, a, ctx):
            d = footprint.compare(b, a)
            d["expectation_context"].update(ctx)
            return footprint.classify_uninstall(d)["verdict"]
        self.assertEqual(verdict_ctx(ba, aa, {"apparmor_disable_purgers": ["passt"]}), "passed")
        self.set_both(ba, aa, "files", "/etc/apparmor.d/disable/stock.profile", symlink_record("/etc/apparmor.d/stock", sha256=None))
        self.assertEqual(verdict_ctx(ba, aa, {"apparmor_disable_purgers": ["passt"]}), "failed")
        ba["files"].pop("/etc/apparmor.d/disable/stock.profile")
        aa["files"].pop("/etc/apparmor.d/disable/stock.profile")
        aa["label"] = "running"
        self.assertEqual(verdict_ctx(ba, aa, {"apparmor_disable_purgers": ["passt"]}), "failed")
        bi2, ai2 = self.pair()
        self.set_both(bi2, ai2, "files", "/usr/share/info/dir", file_record(sha256="stock-dir"))
        bi2["files"]["/usr/share/info/dir.old"], ai2["files"]["/usr/share/info/dir.old"] = file_record(sha256="older-dir"), file_record(sha256="installed-dir")
        self.assertFails(bi2, ai2)
        ctx_info = {"removed_installed_info_files": ["/usr/share/info/m4.info.gz"]}
        self.assertEqual(verdict_ctx(bi2, ai2, ctx_info), "passed")
        ai2["files"]["/usr/share/info/dir"] = file_record(sha256="stale-dir")
        self.assertEqual(verdict_ctx(bi2, ai2, ctx_info), "failed")
        ai2["files"]["/usr/share/info/dir"] = file_record(sha256="stock-dir")
        ai2["files"]["/usr/share/info/stray.info.gz"] = file_record()
        self.assertEqual(verdict_ctx(bi2, ai2, ctx_info), "failed")
        unit_text = "[Unit]\nDescription=Fingerprint\n[Service]\nStateDirectory=fprint\nStateDirectoryMode=0700\n"
        bf, af = self.pair()
        bf["files"]["/var/lib/fprint"], af["files"]["/var/lib/fprint"] = dir_record(), dir_record(mode="0700")
        self.assertFails(bf, af)
        self.set_both(bf, af, "files", footprint.FPRINTD_UNIT, content_record(unit_text))
        self.assertPasses(bf, af)
        self._assert_mutations_fail(bf, af, (
            lambda b, a: a["files"].__setitem__("/var/lib/fprint/enrolled", file_record()),
            lambda b, a: a["files"]["/var/lib/fprint"].__setitem__("mode", "0775"),
            lambda b, a: self.set_both(b, a, "files", footprint.FPRINTD_UNIT, content_record(unit_text.replace("0700", "0750"))),
        ))
        bv, av = self.pair()
        self.set_both(bv, av, "global_user_units", "gvfs-metadata.service", {"state": "static", "preset": "-"})
        bv["runtime_user_units"]["gvfs-metadata.service"] = dict(footprint.HEALTHY_SCOPE)
        bv["files"]["/home/seedtest/.local/share/gvfs-metadata/home"] = file_record(mode="0600", uid=1000, gid=1000, size=64, sha256="old-home")
        av["files"]["/home/seedtest/.local/share/gvfs-metadata/home"] = file_record(mode="0600", uid=1000, gid=1000, size=64, sha256="new-home")
        bv["files"]["/home/seedtest/.local/share/gvfs-metadata/home-36883184.log"] = file_record(mode="0664", uid=1000, gid=1000, size=32768, sha256="old-log")
        av["files"]["/home/seedtest/.local/share/gvfs-metadata/home-57fc61bd.log"] = file_record(mode="0664", uid=1000, gid=1000, size=32768, sha256="new-log")
        self.assertPasses(bv, av)
        self._assert_mutations_fail(bv, av, (
            lambda b, a: a["files"].__setitem__("/home/seedtest/.local/share/gvfs-metadata/root-57fc61bd.log", file_record(mode="0664", uid=1000, gid=1000, size=32768, sha256="r")),
            lambda b, a: a["files"]["/home/seedtest/.local/share/gvfs-metadata/home-57fc61bd.log"].__setitem__("mode", "0600"),
            lambda b, a: a["runtime_user_units"].__setitem__("gvfs-metadata.service", {"load": "loaded", "active": "failed", "sub": "failed"}),
        ))
        b_up, a_up = self.pair()
        b_up["packages"]["systemd:amd64"], a_up["packages"]["systemd:amd64"] = {"version": "old", "state": "installed"}, {"version": "new", "state": "installed"}
        for k in ("/usr/bin/systemctl", "/var/lib/dpkg/info/systemd.md5sums", "/boot/initrd.img", "/etc/ld.so.cache"):
            b_up["files"][k], a_up["files"][k] = file_record(), file_record(sha256="upgraded")
        self.assertUnexpectedCount(b_up, a_up, 5)


class BaseInstallerTests(FreshInstallTestCase):
    key = b"ssh-ed25519 AAAA-test comment with 'quotes' and $shell; syntax\n"

    def hooks(self):
        # Every hook is exercised as Ubiquity reads it back out of debconf.
        rendered = fresh_install.answers(self.key)
        return {line.split(None, 3)[1]: fresh_install.debconf_delivered(line.split(None, 3)[3])
                for line in rendered.splitlines() if "_command string " in line}

    def test_hooks_debconf_syntax_and_kernel_command_line(self):
        rendered = fresh_install.answers(self.key)
        values = [line.split(None, 3)[3] for line in rendered.splitlines() if "_command string " in line]
        self.assertEqual(len(values), 3)
        for value in values:
            self.assertEqual(fresh_install.debconf_delivered(value), value)
            self.assertNotIn("\\", value)
            self.assertNotIn("  ", value)
        self.assertEqual(fresh_install.debconf_delivered("sh -c 'printf \"a\\n\"; b'"), "sh -c 'printf \"a")
        self.assertEqual(fresh_install.debconf_delivered("  printf '%s  %s'\tx "), "printf '%s %s' x")
        for value in ("sh -c 'printf \"%s\\n\" x'", "echo 'a  b'", "echo 'a\\tb'"):
            with self.subTest(value=value), self.assertRaisesRegex(fresh_install.Failure, "would not reach Ubiquity intact"):
                fresh_install.debconf_safe("ubiquity/success_command", value)
        self.assertEqual(fresh_install.debconf_safe("hook", "echo ok"), "echo ok")
        hooks = self.hooks()
        self.assertEqual(set(hooks), {"ubiquity/success_command", "ubiquity/failure_command", "ubiquity/automation_failure_command"})
        for name, command in hooks.items():
            with self.subTest(hook=name):
                self.syntax(command)
                script = shlex.split(command)[2]
                self.syntax(script)
                tokens = shlex.split(script)
                self.syntax(tokens[tokens.index("trap") + 1])
                self.assertNotIn("/dev/ttyS0", script)
                self.assertIn("/dev/kmsg", script)
        self.syntax(fresh_install.FIRST_BOOT_SCRIPT)
        stop = next(line for line in fresh_install.FIRST_BOOT_SERVICE.splitlines() if line.startswith("ExecStopPost="))
        self.syntax(shlex.split(stop.split("=", 1)[1])[2].replace("$$", "$"))
        cmd = fresh_install.installer_arguments("linux /casper/vmlinuz boot=casper uuid=iso quiet splash --\n", 12345)
        cred = "systemd.set_credential=network.dns:10.0.2.3"
        self.assertEqual(cmd.count(cred), 1)
        self.assertLess(cmd.index(cred), cmd.index("--"))
        for token in ("url=http://10.0.2.2:12345/seeddesk.seed", "console=ttyS0,115200", "printk.devkmsg=on"):
            self.assertIn(token, cmd)
        self.assertNotIn("quiet", cmd)
        self.assertNotIn("early_command", rendered)

    def syntax(self, script):
        completed = subprocess.run(["sh", "-n"], input=script, text=True, capture_output=True)
        self.assertEqual(completed.returncode, 0, completed.stderr)

    stock_grub = 'GRUB_CMDLINE_LINUX_DEFAULT="quiet splash"\nGRUB_CMDLINE_LINUX=""\n'
    stock_grub_cfg = ("menuentry 'Linux Mint' {\n\tlinux\t/boot/vmlinuz root=UUID=x ro  quiet splash \n}\n"
                      "submenu 'Advanced' {\n\t\tlinux\t/boot/vmlinuz root=UUID=x ro recovery nomodeset\n}\n")

    def install_grub(self, root):
        write_tree(root / "target", {"etc/default/grub": self.stock_grub, "boot/grub/grub.cfg": self.stock_grub_cfg})

    def execute_hook(self, command, root, env=None, *, shell="sh"):
        # Only change paths for this scratch root and kernel-log sink. Privileged
        # commands are supplied as test doubles; file writes/decoding are real.
        script = shlex.split(command)[2].replace("/target", str(root / "target"))
        script = script.replace("/tmp/seeddesk-fresh-install-", str(root / "seeddesk-fresh-install-"))
        # A regular file needs append; kmsg's character device keeps each write.
        script = script.replace("> /dev/kmsg", ">> " + str(root / "kmsg"))
        return subprocess.run([shell, "-c", script], env=env, capture_output=True, text=True)

    def test_success_hook_writes_exact_bytes_modes_and_enable_link_without_network(self):
        root = self.temp_dir()
        binaries = write_stubs(root / "bin", {
            "chroot": f'#!/bin/sh\ncase "$3" in -u) echo {os.getuid()};; -g) echo {os.getgid()};; *) exit 1;; esac\n',
            "chown": '#!/bin/sh\nprintf "%s\\n" "$*" >> "$OWNERS"\n',  # atomic-write: exempt command trace is read only after the subprocess exits
        })
        env = {**os.environ, "PATH": str(binaries) + ":/usr/bin:/bin", "OWNERS": str(root / "owners")}
        with patch.object(fresh_install, "live_dns_diagnostics", return_value="echo fixture-dns"):
            hook = self.hooks()["ubiquity/success_command"]
        self.assertNotIn("wget", hook)
        self.assertNotIn("http://", hook)
        self.install_grub(root)
        completed = self.execute_hook(hook, root, env)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        for name, expected, mode in (
            (fresh_install.FIRST_BOOT_PROGRAM, fresh_install.FIRST_BOOT_SCRIPT.encode(), 0o755),
            ("/etc/systemd/system/" + fresh_install.FIRST_BOOT_UNIT, fresh_install.FIRST_BOOT_SERVICE.encode(), 0o644),
            ("/home/seedtest/.ssh/authorized_keys", self.key, 0o600),
        ):
            path = root / "target" / name.lstrip("/")
            self.assertEqual(path.read_bytes(), expected)
            self.assertEqual(path.stat().st_mode & 0o7777, mode)
        ssh = root / "target/home/seedtest/.ssh"
        self.assertEqual(ssh.stat().st_mode & 0o7777, 0o700)
        link = root / "target/etc/systemd/system/multi-user.target.wants" / fresh_install.FIRST_BOOT_UNIT
        self.assertEqual(os.readlink(link), "/etc/systemd/system/" + fresh_install.FIRST_BOOT_UNIT)
        owners = (root / "owners").read_text().splitlines()
        self.assertTrue(any(line.startswith("0:0 ") and fresh_install.FIRST_BOOT_PROGRAM in line for line in owners))
        self.assertTrue(any(line.startswith(f"{os.getuid()}:{os.getgid()} ") and "authorized_keys" in line for line in owners))
        kernel = (root / "kmsg").read_text()
        saved = (root / "target/var/log/installer/seeddesk-fresh-install-installer-setup.log").read_text()
        self.assertIn("verified and enabled", kernel)
        self.assertEqual(kernel, "".join("<3>" + line + "\n" for line in saved.splitlines()))
        self.assertEqual(saved.splitlines()[-1], fresh_install.INSTALLER_READY)
        console = fresh_install.SERIAL_CONSOLE
        self.assertEqual((root / "target/etc/default/grub").read_text(),
                         f'GRUB_CMDLINE_LINUX_DEFAULT="quiet splash"\nGRUB_CMDLINE_LINUX="{console} "\n')
        linux = [line for line in (root / "target/boot/grub/grub.cfg").read_text().splitlines() if "linux\t" in line]
        self.assertEqual(len(linux), 2)
        self.assertTrue(all(line.endswith(" " + console) for line in linux))
        self.assertTrue(console.endswith("console=ttyS0,115200"))
        with self.assertRaisesRegex(fresh_install.Failure, "public key is empty"):
            fresh_install.answers(b"")

    def test_success_hook_stops_and_reports_a_failed_write(self):
        root = self.temp_dir()
        atomic_file.write_text(root / "target", "cannot be a directory")
        with patch.object(fresh_install, "installer_diagnostics", return_value="echo fixture-diagnostics"), \
                patch.object(fresh_install, "live_dns_diagnostics", return_value="echo fixture-dns"):
            completed = self.execute_hook(self.hooks()["ubiquity/success_command"], root)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn(fresh_install.SERIAL_FAILURE + "installer-setup: writing embedded SSH setup files",
                      (root / "kmsg").read_text())

    def test_success_hook_records_resolver_and_both_mirror_lookup_statuses(self):
        for fail_dns in (False, True):
            with self.subTest(fail_dns=fail_dns):
                root = self.temp_dir()
                binaries = write_stubs(root / "bin", {
                    "chroot": f'#!/bin/sh\ncase "$3" in -u) echo {os.getuid()};; -g) echo {os.getgid()};; esac\n',
                    "chown": "#!/bin/sh\nexit 0\n",
                    "resolvectl": '#!/bin/sh\necho "resolvectl $*"; echo "DNS Servers: 10.0.2.3"\n',
                    "getent": '#!/bin/sh\necho "getent $*" >> "$TRACE"; ' + ("exit 2" if fail_dns else 'echo "192.0.2.1 STREAM mirror"') + "\n",  # atomic-write: exempt command trace is read only after the subprocess exits
                })
                env = {**os.environ, "PATH": str(binaries) + ":/usr/bin:/bin", "TRACE": str(root / "trace")}
                self.install_grub(root)
                completed = self.execute_hook(self.hooks()["ubiquity/success_command"], root, env)
                self.assertEqual(completed.returncode, 0, completed.stderr)
                trace = (root / "trace").read_text().splitlines()
                kernel = (root / "kmsg").read_text()
                saved = (root / "target/var/log/installer/seeddesk-fresh-install-installer-setup.log").read_text()
                self.assertIn("resolvectl status", saved)
                self.assertIn("DNS Servers: 10.0.2.3", saved)
                for mirror in ("archive.ubuntu.com", "packages.linuxmint.com"):
                    self.assertIn("getent ahostsv4 " + mirror, trace)
                    self.assertIn(f"Live DNS: getent ahostsv4 {mirror} (exit {2 if fail_dns else 0})", saved)
                self.assertIn("verified and enabled", kernel)
                self.assertNotIn(fresh_install.SERIAL_FAILURE, kernel)

    def test_installer_trap_survives_unavailable_output_sinks(self):
        # /bin/sh is required; named shells add coverage where installed. Do
        # not run a sh symlink and its target twice or require another shell.
        shells = [Path("/bin/sh"), *(Path(name) for name in ("/bin/dash", "/bin/bash")
                                   if Path(name).is_file())]
        seen = set()
        for shell in shells:
            resolved = shell.resolve(strict=True)
            if resolved in seen:
                continue
            seen.add(resolved)
            with self.subTest(shell=os.fspath(shell), resolved=os.fspath(resolved)):
                self.check_installer_trap_survives_unavailable_output_sinks(os.fspath(shell))

    def check_installer_trap_survives_unavailable_output_sinks(self, shell):
        for failed_sink in ("kmsg", "live-log", "target"):
            with self.subTest(sink=failed_sink):
                root = self.temp_dir()
                if failed_sink == "kmsg":
                    (root / "kmsg").mkdir()
                elif failed_sink == "live-log":
                    (root / "seeddesk-fresh-install-fixture.log").mkdir()
                else:
                    atomic_file.write_text(root / "target", "not a directory")
                with patch.object(fresh_install, "installer_diagnostics", return_value="echo diagnostic evidence"):
                    command = fresh_install.installer_command("stage='fixture body'; echo output; exit 7", "fixture")
                self.syntax(command)
                completed = self.execute_hook(command, root, shell=shell)
                if failed_sink == "live-log":
                    # A failed shell redirection has no portable numeric status.
                    # Prove the body never started and the trap retained both
                    # its original failure and the diagnostic-custody failure.
                    self.assertNotEqual(completed.returncode, 0)
                    self.assertEqual(completed.stdout, "")
                else:
                    self.assertEqual(completed.returncode, 7)
                evidence = completed.stderr if failed_sink == "kmsg" else (root / "kmsg").read_text()
                stage = "fixture" if failed_sink == "live-log" else "fixture body"
                marker = fresh_install.SERIAL_FAILURE + f"fixture: {stage} (exit {completed.returncode})"
                self.assertIn(marker, evidence)
                target_log = root / "target/var/log/installer/seeddesk-fresh-install-fixture.log"
                if failed_sink == "kmsg":
                    saved = target_log.read_text()
                    self.assertIn("diagnostic evidence", saved)
                    self.assertEqual(saved.splitlines()[-1], marker)
                else:
                    self.assertIn(f"Installer: could not save diagnostics to {target_log}", evidence)
                    self.assertFalse(target_log.exists())
                    self.assertEqual(evidence.splitlines()[-1], "<3>" + marker)
                    if failed_sink == "target":
                        self.assertIn("diagnostic evidence", evidence)

    def test_failure_hooks_save_diagnostics_and_put_failure_marker_last(self):
        for name in ("ubiquity/failure_command", "ubiquity/automation_failure_command"):
            with self.subTest(hook=name):
                root = self.temp_dir()
                with patch.object(fresh_install, "installer_diagnostics", return_value="echo diagnostic evidence"):
                    completed = self.execute_hook(self.hooks()[name], root)
                self.assertEqual(completed.returncode, 1)
                kernel = (root / "kmsg").read_text()
                saved = (root / "target/var/log/installer/seeddesk-fresh-install-installer.log").read_text()
                self.assertIn("diagnostic evidence", kernel)
                self.assertIn(fresh_install.SERIAL_FAILURE, kernel.splitlines()[-1])
                self.assertEqual(kernel, "".join("<3>" + line + "\n" for line in saved.splitlines()))

    def test_first_boot_progress_completion_and_failure(self):
        for failure in ("none", "update", "install", "service"):
            with self.subTest(failure=failure):
                root = self.temp_dir()
                write_stubs(root, {
                    "apt-get": '#!/bin/sh\necho "apt $*" >> "$TRACE"; case "$*" in *update) [ "$FAIL" != update ];; *install*) [ "$FAIL" != install ];; esac\n',  # atomic-write: exempt command trace is read only after the subprocess exits
                    "systemctl": '#!/bin/sh\necho "systemctl $*" >> "$TRACE"; [ "$FAIL" != service ]\n',  # atomic-write: exempt command trace is read only after the subprocess exits
                    "sleep": "#!/bin/sh\nexit 0\n",
                })
                env = {**os.environ, "PATH": str(root) + ":/usr/bin:/bin", "TRACE": str(root / "trace"), "FAIL": failure}
                drop_in = guest_profiles.sshd_login_drop_in_command()
                self.assertEqual(fresh_install.FIRST_BOOT_SCRIPT.count(drop_in), 1)
                script = fresh_install.FIRST_BOOT_SCRIPT.replace(drop_in, guest_profiles.sshd_login_drop_in_command(str(root)))
                completed = subprocess.run(["sh"], input=script, env=env, capture_output=True, text=True)
                trace = (root / "trace").read_text()
                written = root / guest_profiles.SSHD_LOGIN_DROP_IN.lstrip("/")
                if failure == "none":
                    self.assertEqual(completed.returncode, 0, completed.stderr)
                    # Written before the SSH server is installed, so sshd never starts taking passwords.
                    self.assertLess(completed.stdout.index("First boot: refusing SSH passwords"),
                                    completed.stdout.index("First boot: installing openssh-server"))
                    self.assertEqual(written.read_text(), guest_profiles.SSHD_LOGIN_DROP_IN_TEXT)
                    self.assertEqual(written.stat().st_mode & 0o777, 0o644)
                    self.assertIn(fresh_install.FIRST_BOOT_READY, completed.stdout)
                    self.assertIn("systemctl disable " + fresh_install.FIRST_BOOT_UNIT, trace)
                else:
                    self.assertNotEqual(completed.returncode, 0)
                    stage = {"update": "refreshing package lists", "install": "installing openssh-server", "service": "starting SSH"}[failure]
                    self.assertIn(fresh_install.SERIAL_FAILURE + "first-boot: " + stage, completed.stdout)
                    self.assertNotIn(fresh_install.FIRST_BOOT_READY, completed.stdout)
                    if failure == "update":
                        self.assertEqual(trace.count("Error-Mode=any update"), 6)
                        self.assertNotIn("install --yes", trace)
                self.assertIn("StandardOutput=tty\nStandardError=tty\nTTYPath=/dev/ttyS0", fresh_install.FIRST_BOOT_SERVICE)
                # The installed console's getty would hang the shared port up.
                self.assertIn("\nBefore=serial-getty@ttyS0.service\n", fresh_install.FIRST_BOOT_SERVICE)

    def test_machine_command_devices_serial_logs_and_ssh_port_guards(self):
        for name in ("installer-serial.log", "first-boot-serial.log", "serial.log"):
            cmd = fresh_install.Machine(Path("disk"), Path("artifacts"), 4096, 2, False,
                                        serial_name=name, monitor_directory=Path("monitor")).command()
            self.assertEqual(cmd[cmd.index("-chardev") + 1], f"file,id=serial0,path=artifacts/{name},append=on")
            self.assertEqual(cmd[cmd.index("-serial") + 1], "chardev:serial0")
        devices = [cmd[i + 1] for i, v in enumerate(cmd) if v == "-device"]
        for dev in ("virtio-blk-pci,drive=systemdisk,addr=0x4", "virtio-net-pci,netdev=net0,addr=0x1",
                    "virtio-gpu-pci,addr=0x2", "qemu-xhci,addr=0x3", "virtio-keyboard-pci"):
            self.assertIn(dev, devices)
        self.assertEqual([cmd[i + 1] for i, v in enumerate(cmd) if v == "-drive"],
                         ["file=disk,if=none,id=systemdisk,format=qcow2,discard=unmap"])
        own, other = os.geteuid(), os.geteuid() + 7
        mine, theirs = (self.LISTEN, own), (self.LISTEN, other)
        for four, six in (((theirs,), ()), ((mine, theirs), ()), ((mine,), (theirs,))):
            with self.subTest(four=four, six=six):
                g = self.forwarded_guest(self.temp_dir(), *four, six=six)
                with patch.object(fresh_install.Machine, "running", return_value=True), \
                        patch.object(fresh_install.subprocess, "run") as ssh, \
                        patch.object(fresh_install.time, "sleep") as sleep:
                    for connect in (lambda: g.wait_for_ssh(600), lambda: g.argv("true"), lambda: g.privileged_output("true")):
                        with self.assertRaisesRegex(fresh_install.Failure, rf"another account .*UID {other};"):
                            connect()
                    ssh.assert_not_called()
                    sleep.assert_not_called()
        root = self.temp_dir()
        g_wait = self.forwarded_guest(root, (self.TIME_WAIT, 0))
        def qemu_listens(_):
            ssh_w.assert_not_called()
            self.forwarded_guest(root, (self.TIME_WAIT, 0), (self.LISTEN, own))
        with patch.object(fresh_install.Machine, "running", return_value=True), \
                patch.object(fresh_install, "host_tool", side_effect=lambda n: n), \
                patch.object(fresh_install.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=self.KEY_ONLY_SSHD, stderr="")) as ssh_w, \
                patch.object(fresh_install.time, "sleep", side_effect=qemu_listens) as sleep_w:
            with self.assertRaisesRegex(fresh_install.Failure, "nothing of this run listens"):
                g_wait.argv("true")
            g_wait.wait_for_ssh(600)
            sleep_w.assert_called_once()
            self.assertEqual(ssh_w.call_count, 2)
        g_stop = self.forwarded_guest(self.temp_dir(), mine)
        with patch.object(fresh_install.Machine, "running", side_effect=[True, False]), \
                patch.object(fresh_install, "host_tool", side_effect=lambda n: n):
            self.assertEqual(g_stop.argv("true")[0], "ssh")
            with self.assertRaisesRegex(fresh_install.Failure, "nothing more is sent to port 41234"):
                g_stop.argv("true")
        troot = self.temp_dir()
        g_tab = self.forwarded_guest(troot, mine)
        with patch.object(fresh_install.Machine, "running", return_value=True):
            (troot / "tcp6").unlink()
            self.assertTrue(g_tab.machine.ssh_forward_is_own())
            (troot / "tcp").unlink()
            with self.assertRaisesRegex(fresh_install.Failure, "cannot read /proc/net/tcp or /proc/net/tcp6"):
                g_tab.argv("true")

    def unanswering_guest(self, answer):
        """A running guest that never answers SSH; `answer(key)` is what its kernel prints for one SysRq key."""
        machine = fresh_install.Machine(Path("disk"), self.temp_dir(), 4096, 2, False)
        atomic_file.write_bytes(machine.serial_log, b"Starting initrd-switch-root.service\n")
        clock = SimpleNamespace(now=0.0, keys=[])

        def sleep(seconds):
            clock.now += seconds

        def qmp(operation, payload=None):
            if operation == "input-send-event":
                codes = [event["data"]["key"]["data"] for event in payload["events"]]
                if payload["events"][0]["data"]["down"]:
                    self.assertEqual(codes[:2], ["alt", "sysrq"])
                    clock.keys.append(codes[2])
                    with machine.serial_log.open("ab") as stream:
                        stream.write(answer(codes[2]))

        for patcher in (patch.object(fresh_install.Machine, "running", return_value=True),
                        patch.object(fresh_install.Machine, "ssh_forward_is_own", return_value=False),
                        patch.object(fresh_install.Machine, "screenshot"),
                        patch.object(machine, "qmp", side_effect=qmp),
                        patch.object(fresh_install, "time", SimpleNamespace(monotonic=lambda: clock.now, sleep=sleep))):
            patcher.start()
            self.addCleanup(patcher.stop)
        return fresh_install.Guest(machine, Path("key")), clock

    ANSWERS = {"9": b"sysrq: Changing Loglevel\n", "w": b"sysrq: Show Blocked State\n", "t": b"task:plymouthd       state:S stack:0 n_tty_read\n",
               "l": b"sysrq: Show backtrace of all active CPUs\n"}

    def test_a_guest_that_never_answers_ssh_leaves_its_kernels_task_states(self):
        guest, clock = self.unanswering_guest(self.ANSWERS.get)
        with self.assertRaisesRegex(fresh_install.Failure, "within 10 minutes.*no-ssh-tasks.log"):
            guest.wait_for_ssh(600)
        self.assertEqual(clock.keys, ["9", "w", "t", "l"])
        self.assertEqual((guest.machine.artifacts / "no-ssh-tasks.log").read_bytes(), b"".join(self.ANSWERS.values()))

    def test_a_key_the_guest_lost_is_pressed_again(self):
        lost = ["t"]
        guest, clock = self.unanswering_guest(lambda key: b"" if key in lost and not lost.remove(key) else self.ANSWERS[key])
        self.assertIn(b"n_tty_read", guest.machine.keep_task_states("tasks").read_bytes())
        self.assertEqual(clock.keys, ["9", "w", "t", "t", "l"])

    def test_task_states_are_bounded_and_their_absence_is_said(self):
        guest, clock = self.unanswering_guest(lambda key: b"")
        with self.assertRaisesRegex(fresh_install.Failure, "within 10 minutes.*did not say what its tasks waited for"):
            guest.wait_for_ssh(600)
        self.assertEqual(clock.now, 600 + len(fresh_install.TASK_STATE_KEYS) * fresh_install.TASK_STATE_KEY_SECONDS)
        self.assertFalse((guest.machine.artifacts / "no-ssh-tasks.log").exists())
        guest, _ = self.unanswering_guest(lambda key: self.ANSWERS[key] + b"x" * 100)
        with patch.object(fresh_install, "TASK_STATE_BYTES", 150):
            self.assertEqual(guest.machine.keep_task_states("tasks").stat().st_size, 150)
        with patch.object(guest.machine, "qmp", side_effect=OSError("the monitor is gone")), patch.object(fresh_install, "log"):
            self.assertIsNone(guest.machine.keep_task_states("tasks"))

    def test_a_console_that_never_falls_silent_does_not_hold_the_task_states(self):
        guest, clock = self.unanswering_guest(self.ANSWERS.get)
        sleep = fresh_install.time.sleep

        def chatter(seconds):
            sleep(seconds)
            with guest.machine.serial_log.open("ab") as stream:
                stream.write(b"more\n")

        with patch.object(fresh_install.time, "sleep", chatter):
            self.assertIsNotNone(guest.machine.keep_task_states("tasks"))
        self.assertEqual(clock.now, len(fresh_install.TASK_STATE_KEYS) * fresh_install.TASK_STATE_KEY_SECONDS)

    def test_only_installed_systems_may_be_asked_for_their_tasks(self):
        def arguments(**options):
            command = fresh_install.Machine(Path("disk"), Path("artifacts"), 4096, 2, False,
                                            monitor_directory=Path("monitor"), **options).command()
            return [command[i + 1] for i, word in enumerate(command) if word == "-smbios"]
        self.assertEqual(arguments(), ["type=11,value=io.systemd.credential:sysctl.extra=kernel.sysrq=186"])
        self.assertEqual(arguments(task_states=False), [])
        for profile in guest_profiles.PROFILES.values():
            self.assertIn(guest_profiles.TASK_STATE_DIFFERENCE, profile.differs_from_stock)
        self.assertEqual(len(guest_profiles.FEDORA.differs_from_stock), 2)

    def test_ssh_wait_serial_markers_and_password_refusal(self):
        root = self.temp_dir()
        machine = fresh_install.Machine(Path("disk"), root, 4096, 2, False, serial_name="first-boot-serial.log")
        guest = fresh_install.Guest(machine, Path("key"))
        atomic_file.write_text(machine.serial_log, "apt output\n" + fresh_install.SERIAL_FAILURE + "first-boot: installing openssh-server (exit 100)\n")
        with patch.object(fresh_install.subprocess, "run") as ssh, patch.object(fresh_install.time, "sleep") as sleep:
            with self.assertRaisesRegex(fresh_install.Failure, "installing openssh-server.*exit 100"):
                guest.wait_for_ssh(2700, first_boot=True)
            ssh.assert_not_called()
            sleep.assert_not_called()
        for line, expected in (
            ("not a marker: " + fresh_install.SERIAL_FAILURE + "noise\n" + fresh_install.SERIAL_FAILURE, (False, None)),
            ("[  123.456789] " + fresh_install.SERIAL_FAILURE + "installer: fixture (exit 7)\r\n", (False, "installer: fixture (exit 7)")),
        ):
            atomic_file.write_text(machine.serial_log, line)
            self.assertEqual(machine.serial_status(), expected)
        atomic_file.write_text(machine.serial_log, "First boot: starting SSH\n")
        with patch.object(fresh_install.Machine, "running", return_value=True), \
                patch.object(fresh_install.Machine, "ssh_forward_is_own", return_value=True), \
                patch.object(fresh_install.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=self.KEY_ONLY_SSHD, stderr="")) as ssh, \
                patch.object(fresh_install.time, "sleep", side_effect=lambda _: atomic_file.write_text(machine.serial_log, fresh_install.FIRST_BOOT_READY + "\n")):
            guest.wait_for_ssh(2700, first_boot=True)
            self.assertEqual((ssh.call_count, ssh.call_args.kwargs["input"]), (3, fresh_install.PASSWORD + "\n"))
            self.assertIn("-T", ssh.call_args.args[0][-1])
        atomic_file.write_text(machine.serial_log, fresh_install.FIRST_BOOT_READY + "\n" + fresh_install.SERIAL_FAILURE + "first-boot: service result=exit-code\n")
        with self.assertRaisesRegex(fresh_install.Failure, "service result=exit-code"):
            machine.check_serial_failure()
        atomic_file.write_text(machine.serial_log, "")
        for effective in (self.KEY_ONLY_SSHD.replace("passwordauthentication no", "passwordauthentication yes"),
                          self.KEY_ONLY_SSHD.replace("kbdinteractiveauthentication no\n", ""),
                          self.KEY_ONLY_SSHD + "PasswordAuthentication no\n"):
            with self.subTest(effective=effective), \
                    patch.object(fresh_install.Machine, "running", return_value=True), \
                    patch.object(fresh_install.Machine, "ssh_forward_is_own", return_value=True), \
                    patch.object(fresh_install.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=effective, stderr="")), \
                    patch.object(fresh_install.time, "sleep") as sleep:
                with self.assertRaisesRegex(fresh_install.Failure, "does not refuse password logins"):
                    guest.wait_for_ssh(600)
                sleep.assert_not_called()
        im = fresh_install.Machine(Path("disk"), self.temp_dir(), 4096, 2, False,
                                   serial_name="installer-serial.log", ready_marker=fresh_install.INSTALLER_READY)
        for line, expected in (
            ("[  401.9] reboot: Restarting system\n", (False, None)),
            (fresh_install.FIRST_BOOT_READY + "\n", (False, None)),
            ("[  399.12] " + fresh_install.INSTALLER_READY + "\r\n", (True, None)),
        ):
            atomic_file.write_text(im.serial_log, line)
            self.assertEqual(im.serial_status(), expected)
        for term in ("\x07", "\x1b\\"):
            prefix = "\x1b]3008;end=59dd2e0b6dc040a68d17b7d58ce78983" + term
            for text, expected in (
                (prefix + fresh_install.INSTALLER_READY + "\r\n", (True, None)),
                (prefix + "\x1b[31m" + fresh_install.SERIAL_FAILURE + "archinstall: fixture (exit 1)\x1b[0m\r\n", (False, "archinstall: fixture (exit 1)")),
                (prefix + fresh_install.INSTALLER_READY, (False, None)),
                ("ordinary text " + prefix + fresh_install.INSTALLER_READY + "\n", (False, None)),
                ("\x1b]0;" + fresh_install.INSTALLER_READY + term + "\n", (False, None)),
            ):
                atomic_file.write_text(im.serial_log, text)
                self.assertEqual(im.serial_status(), expected)
        marker = b"Proceed with installation? [Y/n]"
        self.assertEqual(fresh_install.prompt_response(b"\x1b]3008;end=fixture\x1b\\" + marker, [], {marker: [b"y\n", 1]}), b"y\n")
        atomic_file.write_text(im.serial_log, fresh_install.SERIAL_FAILURE + "installer: Ubiquity reported an installation failure (exit 1)\n")
        im.process = Mock(returncode=0)
        im.process.poll.return_value = 0
        with self.assertRaisesRegex(fresh_install.Failure, "Ubiquity reported"):
            im.wait_until_off(100)

    KEY_ONLY_SSHD = "port 22\npasswordauthentication no\npubkeyauthentication yes\nkbdinteractiveauthentication no\n"
    SSH_PORT = 41234
    LISTEN, TIME_WAIT = "0A", "06"

    def forwarded_guest(self, root, *sockets, six=()):
        """A guest whose kernel socket tables hold `(state, uid)` sockets on its SSH port."""
        machine = fresh_install.Machine(Path("disk"), root, 4096, 2, False, ssh_port=self.SSH_PORT)
        header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
        tables = []
        for name, address, rows in (("tcp", "0100007F", sockets), ("tcp6", "0" * 32, six)):
            table = root / name
            atomic_file.write_text(table, header + "".join(
                f"   {i}: {address}:{self.SSH_PORT:04X} 00000000:0000 {st} 00000000:00000000 00:00000000 00000000 {uid:5}        0 {i} 1\n"
                for i, (st, uid) in enumerate(rows)))
            tables.append(table)
        machine.socket_tables = tuple(tables)
        return fresh_install.Guest(machine, Path("key"))

    def test_every_recipe_writes_the_harness_drop_in_before_its_ssh_server_starts(self):
        import arch_install, fedora_install, ubuntu_install
        drop_in = guest_profiles.sshd_login_drop_in_command
        arch = arch_install.setup_script(b"ssh-ed25519 AAAA fixture")
        self.assertLess(arch.index(drop_in()), arch.index("systemctl enable sshd.service"))
        self.assertLess(ubuntu_install.setup_script().index(drop_in('"$target_root"')),
                        ubuntu_install.setup_script().index("-- systemctl enable ssh.service"))
        self.assertLess(fedora_install.setup_script().index(drop_in('"$target_root"')),
                        fedora_install.setup_script().index("SEEDDESK_FRESH_INSTALL_READY"))
        self.assertIn("/root/seeddesk-fresh-setup.sh", arch_install.installer_script({}, 1).decode())
        root = self.temp_dir()
        subprocess.run(["sh", "-c", drop_in(shlex.quote(str(root)))], check=True)
        written = root / guest_profiles.SSHD_LOGIN_DROP_IN.lstrip("/")
        self.assertEqual((written.read_text(), sorted(p.name for p in written.parent.iterdir())),
                         (guest_profiles.SSHD_LOGIN_DROP_IN_TEXT, [written.name]))

    def test_base_keeps_failed_disk_and_stops_when_setup_never_reported(self):
        root, created = self.temp_dir(), []
        def new_machine(*args, **kwargs):
            m = Mock(artifacts=root, serial_log=root / kwargs["serial_name"])
            created.append((m, kwargs))
            return m
        arguments = SimpleNamespace(cache=root, rebuild=False, iso=None, disk_gib=256, display=False)
        with base_install_env(root, key_bytes=self.key, machine_factory=new_machine, extra=(
                patch.object(fresh_install.Guest, "wait_for_ssh", side_effect=fresh_install.Failure("setup failed")),)) as env:
            with self.assertRaisesRegex(fresh_install.Failure, "setup failed"):
                fresh_install.base(arguments)
        self.assertEqual([kw["serial_name"] for _, kw in created], ["installer-serial.log", "first-boot-serial.log"])
        extra = created[0][1]["extra"]
        self.assertIn("systemd.set_credential=network.dns:10.0.2.3", extra[extra.index("-append") + 1])
        self.assertNotIn("partman/early_command", (root / "seeddesk.seed").read_text())
        self.assertEqual(set(env.serve.call_args.args[0]), {"seeddesk.seed"})
        for m, _ in created:
            m.stop.assert_called_once()
        self.assertTrue(env.building.exists() and not (root / fresh_install.BASE_NAME).exists())
        advice = (root / "disk-inspection.txt").read_text()
        for token in (str(env.building), "qemu-nbd --read-only", "mount -o ro,noload"):
            self.assertIn(token, advice)
        self.assertTrue(any(str(env.building) in call.args[0] for call in env.log.call_args_list))
        root2, created2 = self.temp_dir(), []
        def new_unreported(*args, **kwargs):
            m = Mock(artifacts=root2, serial_log=root2 / kwargs["serial_name"])
            m.check_serial_failure.return_value = False
            created2.append((m, kwargs))
            return m
        with base_install_env(root2, key_bytes=self.key, machine_factory=new_unreported) as env2:
            with self.assertRaisesRegex(fresh_install.Failure, "setup step never reported completion.*success_command.*installer-serial.log"):
                fresh_install.base(SimpleNamespace(cache=root2, rebuild=False, iso=None, disk_gib=256, display=False))
        self.assertEqual(([kw["serial_name"] for _, kw in created2], created2[0][1]["ready_marker"]),
                         (["installer-serial.log"], fresh_install.INSTALLER_READY))
        self.assertTrue(env2.building.exists())

    def test_all_modes_keep_host_high_priority_pool_admission(self):
        for argv, tail in ((["base"], ["base"]), (["run"], ["run"]), (["control"], ["control"]),
                           (["--distro", "arch", "base"], ["--distro", "arch", "base"])):
            with self.subTest(argv=argv), admitted_sds() as (admitted, _):
                self.assertEqual(fresh_install.main(argv), 0)
            self.assertEqual(admitted.call_args.kwargs["priority"],
                             (fresh_install.execution.sds.APP_TIER_MUTATOR, fresh_install.execution.sds.TIER_HIGH_PRIORITY))
            self.assertEqual(shlex.split(admitted.call_args.args[1])[-len(tail):], tail)


class MachineExitTests(FreshInstallTestCase):
    def machine(self, root):
        machine = fresh_install.Machine(root / "disk", root, 4096, 2, False, ssh_port=12345)
        write_tree(root, {"proc/self/cgroup": "0::/job\n", "cgroups/job/memory.events": "high 1\noom 0\noom_kill 0\n"})
        return machine, root / "proc", root / "cgroups", root / "cgroups/job"

    def test_immediate_signal_exit_keeps_prior_counters_and_does_not_request_quit(self):
        root = self.temp_dir()
        machine, proc, cgroups, group = self.machine(root)
        process = Mock(pid=42)
        process.poll.return_value = -9
        original = machine.prepare_exit_evidence

        def spawn(*args, **kwargs):
            # Publication must precede even an immediately exiting child.
            self.assertEqual(machine._memory_before['counts']['oom_kill'], 0)
            atomic_file.write_text(group / "memory.events", "high 4\noom 1\noom_kill 1\n")
            return process

        with patch.object(machine, "prepare_exit_evidence", side_effect=lambda: original(proc=proc, cgroups=cgroups)), \
                patch.object(machine, "command", return_value=['qemu-fixture']), \
                patch.object(fresh_install.subprocess, "Popen", side_effect=spawn), \
                patch.object(machine, "qmp") as qmp:
            machine.start()
            monitor = machine.monitor_directory
            machine.stop()
        record = json.loads((root / "serial-qemu-exit-42.json").read_text())
        self.assertEqual(record['returncode'], -9)
        self.assertEqual(record['signal'], 9)
        self.assertFalse(record['stop_requested'])
        self.assertFalse(record['forced_kill'])
        self.assertEqual(record['memory_events']['before']['counts'], {'high': 1, 'oom': 0, 'oom_kill': 0})
        self.assertEqual(record['memory_events']['after']['counts'], {'high': 4, 'oom': 1, 'oom_kill': 1})
        qmp.assert_not_called()
        process.kill.assert_not_called()
        self.assertFalse(monitor.exists())

    def test_requested_shutdown_and_forced_kill_are_distinguished(self):
        for force in (False, True):
            with self.subTest(force=force):
                root = self.temp_dir()
                machine, proc, cgroups, _ = self.machine(root)
                machine.prepare_exit_evidence(proc=proc, cgroups=cgroups)
                machine.process = Mock(pid=43)
                machine.process.poll.side_effect = [None, -9 if force else 0]
                if force:
                    machine.process.wait.side_effect = [subprocess.TimeoutExpired('qemu-fixture', 60), -9]
                with patch.object(machine, "qmp") as qmp:
                    machine.stop()
                record = json.loads((root / "serial-qemu-exit-43.json").read_text())
                self.assertEqual(record['returncode'], -9 if force else 0)
                self.assertEqual(record['signal'], 9 if force else None)
                self.assertTrue(record['stop_requested'])
                self.assertEqual(record['forced_kill'], force)
                self.assertEqual(machine.process.kill.call_count, int(force))
                qmp.assert_called_once_with('quit')
                self.assertEqual(machine.process.wait.call_args_list[0].kwargs, {'timeout': 60})
                machine.process.poll.side_effect = None
                machine.process.poll.return_value = -9 if force else 0
                machine.stop()
                self.assertEqual(json.loads((root / "serial-qemu-exit-43.json").read_text()), record)

    def test_unavailable_counters_and_failed_publication_do_not_change_cleanup(self):
        root = self.temp_dir()
        machine, proc, cgroups, group = self.machine(root)
        for data in ('', 'oom_kill invalid\n', 'oom_kill 1\noom_kill 2\n', 'x' * 4097):
            atomic_file.write_text(group / 'memory.events', data)
            machine.prepare_exit_evidence(proc=proc, cgroups=cgroups)
            self.assertFalse(machine._memory_before['available'])
            self.assertNotIn('counts', machine._memory_before)
        (group / 'memory.events').unlink()
        machine.prepare_exit_evidence(proc=proc, cgroups=cgroups)
        machine.process = Mock(pid=44)
        machine.process.poll.return_value = 0
        machine.stop()
        record = json.loads((root / 'serial-qemu-exit-44.json').read_text())
        self.assertFalse(record['memory_events']['before']['available'])
        self.assertFalse(record['memory_events']['after']['available'])
        machine.monitor_directory = root / 'monitor'
        machine.monitor_directory.mkdir()
        with patch.object(atomic_file, 'write_text', side_effect=OSError('diagnostic fixture refusal')), \
                patch.object(fresh_install, 'log') as printed:
            machine.stop()
        self.assertFalse(machine.monitor_directory.exists())
        printed.assert_called_once()
        machine.process.kill.assert_not_called()

    def test_hidden_or_outside_cgroup_membership_is_explicitly_unavailable(self):
        root = self.temp_dir()
        machine, proc, cgroups, _ = self.machine(root)
        for membership in ('0::/../../outside\n', '0::relative\n', '1:memory:/job\n', '0::/one\n0::/two\n', 'x' * 4097):
            atomic_file.write_text(proc / 'self/cgroup', membership)
            machine.prepare_exit_evidence(proc=proc, cgroups=cgroups)
            self.assertIsNone(machine._memory_group)
            self.assertFalse(machine._memory_before['available'])


class InstallerStallTests(FreshInstallTestCase):
    active = fresh_install.ScreenState("active", False)
    changed = fresh_install.ScreenState("changed", False)
    blank = fresh_install.ScreenState("blank", True)

    def test_screen_watch_stall_progress_and_blanking_scenarios(self):
        third = fresh_install.ScreenState("third", False)
        cases = (
            ("identical", [(self.active, "first.png", 0), (self.active, "still.png", 599)],
             (self.active, "last.png", 600), "installer stopped changing.*waiting on a dialog.*last.png"),
            ("progress-resets", [(self.active, "first.png", 0), (self.changed, "progress.png", 599), (self.changed, "still.png", 1198)],
             (self.changed, "stalled.png", 1199), ""),
            ("blank-preserves-active", [(self.active, "dialog.png", 0), (self.active, "last-dialog.png", 540), (self.blank, "blank.png", 590)],
             (fresh_install.ScreenState("inactive notice", True), "inactive.png", 600), "last screenshot: inactive.png.*last active screen: last-dialog.png"),
            ("blank-from-start", [(self.blank, "first.png", 0)],
             (fresh_install.ScreenState("other blank", True), "last.png", 600), ""),
            ("progress-after-blank", [(self.active, "first.png", 0), (self.blank, "blank.png", 590), (self.changed, "progress.png", 600), (self.changed, "still.png", 1199)],
             (self.changed, "stalled.png", 1200), ""),
            ("a-blinking-cursor-is-no-progress", [(self.active, "on.png", 0), (self.changed, "off.png", 60), (self.active, "on.png", 120),
                                                  (self.changed, "off.png", 600)],
             (self.active, "on.png", 660), "installer stopped changing"),
            ("three-pictures-in-turn-are", [((self.active, self.changed, third)[turn % 3], "slide.png", turn * 60) for turn in range(30)],
             ((self.active, self.changed, third)[29 % 3], "slide.png", 29 * 60 + 600), "installer stopped changing"),
        )
        for name, ok_steps, fail_step, pattern in cases:
            with self.subTest(case=name):
                watch = fresh_install.InstallerScreenWatch()
                for st, fname, now in ok_steps:
                    watch.observe(st, Path(fname), now)
                with self.assertRaisesRegex(fresh_install.Failure, pattern):
                    watch.observe(fail_step[0], Path(fail_step[1]), fail_step[2])

    def test_ppm_black_screen_with_small_inactive_notice_is_blank(self):
        header, pixels = b"P6\n100 100\n255\n", bytes(100 * 100 * 3)
        black = fresh_install.ScreenState.from_ppm(header + pixels)
        notice = fresh_install.ScreenState.from_ppm(header + bytes([255]) * 60 + pixels[60:])
        active = fresh_install.ScreenState.from_ppm(header + bytes([255]) * len(pixels))
        self.assertTrue(black.blank and notice.blank and not active.blank and black.digest != notice.digest)
        for data, pat in ((header + pixels[:-1], "incomplete pixels"), (b"P6\n100 ", "incomplete PPM header")):
            with self.assertRaisesRegex(fresh_install.Failure, pat):
                fresh_install.ScreenState.from_ppm(data)

    def test_machine_screenshot_and_stall_stop_handling(self):
        root = self.temp_dir()
        machine = fresh_install.Machine(Path("disk"), root, 4096, 2, False, monitor_directory=root)
        machine.process = Mock()
        machine.process.poll.return_value = None
        clock, pictures = [0.0], []
        def waiting(*, timeout):
            clock[0] += timeout
            raise subprocess.TimeoutExpired("fixture", timeout)
        def capture(name):
            pictures.append(name)
            machine.screen_state = self.blank if len(pictures) == 11 else self.active
            return root / (name + ".png")
        machine.process.wait.side_effect = waiting
        with patch.object(fresh_install.time, "monotonic", side_effect=lambda: clock[0]), \
                patch.object(machine, "screenshot", side_effect=capture):
            with self.assertRaisesRegex(fresh_install.Failure, "last screenshot: .*install-011.png.*install-010.png"):
                machine.wait_until_off(fresh_install.INSTALL_SECONDS, screens="install")
        self.assertEqual((clock[0], len(pictures)), (660, 11))
        with patch.object(machine, "qmp", side_effect=lambda c, a: atomic_file.write_bytes(Path(a["filename"]), b"P6\n1 1\n255\n\xff\xff\xff")):
            self.assertEqual(machine.screenshot("screen"), root / "screen.png")
            self.assertFalse(machine.screen_state.blank)
        with patch.object(machine, "qmp", side_effect=fresh_install.Failure("unavailable")):
            self.assertIsNone(machine.screenshot("missing"))
            self.assertIsNone(machine.screen_state)


def observation(*windows, completed=True):
    return json.dumps({"outputs": [{"name": "Virtual-1", "rendering": {"completed": {"submission": 1} if completed else None}}],
                       "windows": list(windows)})


def probe_invocation(command):
    arguments = shlex.split(command)
    if arguments[:3] == ["python3", "-B", "-c"] and len(arguments) == 4:
        # Both probes embed the entire module, including each other's source.
        return arguments[3].strip().splitlines()[-1]
    return ""


def ready_desktop_answer(command):
    invocation = probe_invocation(command)
    if invocation.startswith("print(json.dumps(session_events("):
        return json.dumps({"events": [], "source": None, "reason": "fixture journal carries full events"})
    if command == runtime_probe.ROOT_MODE_QUERY:
        return "account-v1\n"
    if invocation.endswith("print(json.dumps(discover()))"):
        return json.dumps({"path": fresh_install.CONTROLLER, "account_controller": False, "uid": 1000})
    if command.startswith("systemctl show seeddesk.service"):
        return "ActiveState=active\nStatusText=ready: 1 outputs completed first page flip\n"
    if "tty0/active" in command:
        return "tty9\n"
    if "observe-desktop" in command:
        return observation()
    return "abc"


class HarnessFlowTests(FreshInstallTestCase):
    def prompt_flow(self, launch="run-fast", *, output=None, failure=None, profile=guest_profiles.MINT):
        events = []
        with tempfile.TemporaryDirectory() as temporary:
            artifacts = Path(temporary)
            guest = Mock(machine=SimpleNamespace(artifacts=artifacts))
            if output is None:
                output = ("Requirements were installed successfully. SeedDesk has not started.\n"
                          "The new group memberships take effect only after a reboot or a new login.\n"
                          f"Reboot now so every login and user service acquires them, then run sudo make {launch}.\n")

            def answer(name, command, prompts, *, confirmations=()):
                events.append("install-from-prompt")
                self.assertEqual(confirmations, profile.dependency_confirmations)
                self.assertEqual(command, f"cd SeedDesk && sudo -kS -p 'SeedDesk fresh-install sudo password: ' make {launch} REPLACE_CRASH_HANDLER=1")
                self.assertEqual(prompts, [(b"SeedDesk fresh-install sudo password: ", fresh_install.PASSWORD.encode() + b"\n"),
                                           (b"Install SeedDesk's package claims and any missing requirements now? [Y/n]", b"y\n")])
                atomic_file.write_text(artifacts / f"{name}.log", output)
                if failure == "install":
                    raise fresh_install.Failure("installation failed")

            def reboot(label):
                events.append("reboot:" + label)
                if failure == "reboot":
                    raise fresh_install.Failure("reboot failed")

            guest.answer.side_effect = answer
            guest.run.side_effect = lambda *args, **kwargs: events.append("launch")
            try:
                fresh_install.launch_from_prompt(guest, launch, lambda name, action: action(), reboot, profile)
            except fresh_install.Failure:
                return False, events, guest.run.call_args_list
            return True, events, guest.run.call_args_list

    def test_prompt_install_success_incomplete_output_and_failures(self):
        for profile in guest_profiles.PROFILES.values():
            for launch in ("run-fast", "run"):
                with self.subTest(profile=profile.name, launch=launch):
                    passed, events, commands = self.prompt_flow(launch, profile=profile)
                    self.assertTrue(passed)
                    self.assertEqual(events, ["install-from-prompt", "reboot:dependencies-reboot", "launch"])
                    self.assertEqual(commands, [unittest.mock.call("launch", profile.launch_command.format(launch=launch), sudo=True)])
            for output in ("", "Reboot now, then start SeedDesk with sudo make run-fast.\n",
                           "Requirements were installed successfully. SeedDesk has not started.\n",
                           "Requirements were installed successfully. SeedDesk has not started.\n"
                           "The new group memberships take effect only after a reboot or a new login.\n"
                           "Reboot now so every login and user service acquires them, then run sudo make run.\n"):
                with self.subTest(profile=profile.name, output=output):
                    passed, events, _ = self.prompt_flow(output=output, profile=profile)
                    self.assertEqual((passed, events), (False, ["install-from-prompt"]))
            for failure in ("install", "reboot"):
                with self.subTest(profile=profile.name, failure=failure):
                    passed, events, _ = self.prompt_flow(failure=failure, profile=profile)
                    self.assertFalse(passed)
                    self.assertNotIn("launch", events)

    def test_reboot_waits_for_old_machine_exit_before_reconnecting(self):
        root = self.temp_dir()
        atomic_file.write_text(root / "serial.log", "old boot")
        events = []
        machine = Mock(artifacts=root)
        machine.wait_until_off.side_effect = lambda seconds: events.append("off")
        machine.stop.side_effect = lambda: events.append("stop")
        machine.start.side_effect = lambda: events.append("start")
        machine.screenshot.side_effect = lambda name: events.append("screen:" + name)
        guest = Mock(machine=machine)
        guest.wait_for_ssh.side_effect = lambda seconds: events.append("ssh")
        guest.wait_for_desktop.side_effect = lambda seconds: events.append("desktop")
        with patch.object(fresh_install.subprocess, "run", side_effect=lambda *args, **kwargs: events.append("request")):
            fresh_install.reboot_guest(guest, "updated-stock")
        self.assertEqual(events, ["request", "off", "stop", "start", "ssh", "desktop", "screen:updated-stock"])
        self.assertEqual((root / "serial-before-updated-stock.log").read_text(), "old boot")
        events.clear()
        atomic_file.write_text(root / "serial.log", "forked boot")
        with patch.object(fresh_install.subprocess, "run"):
            fresh_install.reboot_guest(guest, "after-reboot", powered_off=lambda: events.append("fork"))
        self.assertEqual(events, ["off", "stop", "fork", "start", "ssh", "desktop", "screen:after-reboot"])
        events.clear()
        machine.wait_until_off.side_effect = fresh_install.Failure("did not exit")
        with patch.object(fresh_install.subprocess, "run"), self.assertRaises(fresh_install.Failure):
            fresh_install.reboot_guest(guest, "never-new", powered_off=lambda: events.append("fork"))
        self.assertEqual(events, [])

    def exercise(self, mode, failure=None, distro="mint", dependency_output="", footprint=True, control_revision=None, *,
                 relative_cache=False, account_controller=False, root_controller_present=True,
                 installation_results=None, with_uninstall=True, desktop_checks_branch=False, keep=False):
        import guest_profiles
        profile = guest_profiles.PROFILES[distro]
        events = []
        # What a caller may check beyond the returned evidence: every machine as built, the order in which machines
        # started and stopped, the disks created, and the working disks left behind.
        self.machines, self.power, self.overlays = [], [], []
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cwd = root / "cwd"
            if relative_cache:
                cwd.mkdir()
            cache = cwd / "diagnostic-cache" if relative_cache else root
            cache.mkdir(exist_ok=True)
            (cache / profile.base_name).touch()
            atomic_file.write_bytes(cache / (profile.base_name + ".vars.fd"), b"firmware")
            machine = Mock(artifacts=root)
            machine.stop.side_effect = lambda: self.power.append("stop measured guest")
            guest = Mock(machine=machine, command_results=[])
            def output(command):
                if command == runtime_probe.ROOT_MODE_QUERY:
                    return "account-v1\n"
                if account_controller and probe_invocation(command).endswith("print(json.dumps(discover()))"):
                    return json.dumps({"path": "/account/artifact/seeddeskctl", "account_controller": True, "uid": 1000})
                return ready_desktop_answer(command)
            guest.output.side_effect = output
            guest.argv.side_effect = lambda command, **options: ["ssh", command]
            guest.privileged_output.side_effect = lambda command: (
                ready_desktop_answer(command) if probe_invocation(command) else
                "absent\n" if account_controller and not root_controller_present and "then echo absent" in command else
                '{"event":"desktop_generation_activated","initial":true}\n')

            def command(name, *args, **kwargs):
                events.append(name)
                if account_controller and not root_controller_present and name in ("stop", "uninstall-dry-run"):
                    raise fresh_install.CommandFailure("No such file", 127)
                if name == "install-host-dependencies":
                    atomic_file.write_text(root / f"{name}.log", dependency_output)
                if name == "stock-holds-check":
                    atomic_file.write_text(root / f"{name}.log", '{"active_timers": {"system": [], "user": []}}\n')
                if name == failure:
                    raise fresh_install.Failure("synthetic command failure")
                if (name, "interrupt") == failure:
                    raise KeyboardInterrupt("synthetic cancellation")
            guest.run.side_effect = command
            guest.answer.side_effect = lambda name, *args, **kwargs: command(name, *args, **kwargs)
            recorder = SimpleNamespace(records=[], uninstall_results=[], installation_results=installation_results or [], complete=True, prepare=lambda: events.append("tools"), guest_directory="/var/tmp/fixture", baseline={}, probe_before={}, probe_transaction={})

            def capture(label):
                events.append(label)
                recorder.records.append({"label": label, "complete": True, "snapshot": label + ".json.gz"})
                if label in (*fresh_install.CONTROL_LABELS, "after-uninstall", "after-uninstall-reboot"):
                    recorder.uninstall_results.append({"verdict": "passed"})
            recorder.capture = capture

            def build_machine(disk, artifacts, memory_mib, cpus, display, *, firmware, extra):
                built = machine if not self.machines else Mock(artifacts=artifacts)
                built.disk, built.firmware, built.extra = disk, firmware, extra
                if built is not machine:
                    built.start.side_effect = lambda: self.power.append("start desktop checks")
                    built.stop.side_effect = lambda: self.power.append("stop desktop checks")
                self.machines.append(built)
                return built

            def build_guest(built, key):
                if built is machine:
                    return guest
                branch = Mock(machine=built, command_results=[])
                branch.output.side_effect, branch.privileged_output.side_effect = output, guest.privileged_output.side_effect
                branch.run.side_effect = lambda name, *args, **kwargs: command("desktop:" + name)
                return branch

            def firmware(variables, *, template=None):
                atomic_file.write_bytes(variables, template.read_bytes())
                return ["firmware", str(variables)]

            def reboot(unused, label, *, powered_off=None):
                if powered_off is not None:
                    powered_off()
                events.append("reboot:" + label)
                if label == failure:
                    raise fresh_install.Failure("synthetic reboot failure")

            archive = Mock(stdout=io.BytesIO(b"synthetic archive"))
            archive.wait.return_value = 0
            options = ["--admitted", "--distro", distro, "--cache",
                       "diagnostic-cache" if relative_cache else str(cache), mode]
            if mode == "control":
                options += ["--idle-seconds", "0"]
                if control_revision is not None:
                    options += ["--revision", control_revision]
            elif footprint:
                options += ["--footprint", "--footprint-reboot"]
                if profile.supports_uninstall and with_uninstall:
                    options.append("--uninstall")
                if desktop_checks_branch:
                    options.append("--desktop-checks-after-footprint")
            if keep:
                options.append("--keep")

            def process(argv, *args, **kwargs):
                if relative_cache and "-b" in argv:
                    backing = Path(argv[argv.index("-b") + 1])
                    self.assertEqual(backing, cache / profile.base_name)
                    self.assertTrue(backing.is_file())
                if "-b" in argv:
                    self.overlays.append((Path(argv[argv.index("-b") + 1]).name, Path(argv[-1]).name))
                    atomic_file.write_bytes(Path(argv[-1]), b"disk")
                if any("install_report.py" in str(part) for part in argv):
                    events.append("install-report")
                    return SimpleNamespace(stdout=b"report archive", returncode=0)
                return SimpleNamespace(stdout="abc", returncode=0)
            with ExitStack() as patches:
                patches.enter_context(chdir(cwd) if relative_cache else nullcontext())
                for replacement in (
                        patch.dict(os.environ, {}, clear=True), patch.object(fresh_install.execution, "require_admission"), patch.object(fresh_install.execution, "disk_preflight", return_value=[]),
                        patch.object(fresh_install, "require_host"), patch.object(fresh_install, "ensure_key", return_value=root / "key"),
                        patch.object(fresh_install, "artifacts_for", return_value=root), patch.object(fresh_install, "uefi_drives", side_effect=firmware),
                        patch.object(fresh_install, "Machine", side_effect=build_machine), patch.object(fresh_install, "Guest", side_effect=build_guest),
                        patch.object(fresh_install, "log_in_at_login_screen", side_effect=lambda *args: command("desktop:login")),
                        patch.object(fresh_install, "record_screen_with_sound", side_effect=lambda *args: command("desktop:recording")),
                        patch.object(fresh_install, "FootprintRecorder", return_value=recorder),
                        patch.object(probe_packages, "prepare", side_effect=lambda *args: events.append("portal-prerequisites")),
                        patch.object(probe_packages, "cleanup", side_effect=lambda *args: events.append("probe-cleanup")),
                        patch.object(fresh_install, "reboot_guest", side_effect=reboot),
                        patch.object(fresh_install, "desktop_stages", side_effect=lambda *args: events.append("desktop-stages")),
                        patch.object(fresh_install, "post_install_stages", side_effect=lambda *args: events.append("post-install-stages")),
                        patch.object(package_scenarios, "prepare", side_effect=lambda *args: events.append("package-prepare")),
                        patch.object(package_scenarios, "run", side_effect=lambda *args: events.append("package-scenarios")),
                        patch.object(package_scenarios, "finish", side_effect=lambda *args, **kwargs: events.append("package-cleanup")),
                        patch.object(fresh_install.time, "sleep")):
                    patches.enter_context(replacement)
                processes = patches.enter_context(patch.object(fresh_install.subprocess, "run", side_effect=process))
                archives = patches.enter_context(patch.object(fresh_install.subprocess, "Popen", return_value=archive))
                status = fresh_install.main(options)
            self.left_disks = sorted(path.name for path in root.iterdir() if path.name in fresh_install.execution.WORKING_DISK_FILES)
            summary = json.loads((root / "summary.json").read_text())
            report = root / "install-report.tar.gz"
            if report.exists():
                events.append("report:" + report.read_bytes().decode())
            return status, events, summary, processes.call_args_list, archives.call_count, guest.run.call_args_list

    def test_manual_packages_mode_and_failure_cleanup(self):
        status, events, summary, _, _, commands = self.exercise("packages", distro="arch", footprint=False)
        self.assertEqual((status, summary["launch"]), (0, None))
        self.assertLess(events.index("package-prepare"), events.index("install-host-dependencies"))
        self.assertLess(events.index("install-host-dependencies"), events.index("package-scenarios"))
        self.assertIn("package-cleanup", events)
        for skipped in ("launch", "portal-prerequisites", "desktop-stages"):
            self.assertNotIn(skipped, events)
        self.assertIn("--tier development", next(c.args[1] for c in commands if c.args[0] == "installer-requirements"))
        st2, ev2, sum2, _, _, _ = self.exercise("packages", failure="install-host-dependencies", distro="arch", footprint=False)
        self.assertEqual((st2, sum2["verdict"]), (1, "failed"))
        self.assertIn("package-cleanup", ev2)
        self.assertNotIn("package-scenarios", ev2)

    def test_relative_cache_names_the_created_base_from_a_separate_overlay_directory(self):
        for mode in ("control", "run"):
            with self.subTest(mode=mode):
                status, _, _, processes, _, _ = self.exercise(mode, relative_cache=True)
                self.assertEqual(status, 0)
                [create] = [call.args[0] for call in processes if "-b" in call.args[0]]
                backing = Path(create[create.index("-b") + 1])
                overlay = Path(create[-1])
                self.assertTrue(backing.is_absolute())
                self.assertEqual(backing.name, guest_profiles.MINT.base_name)
                self.assertEqual(backing.parent.name, "diagnostic-cache")
                self.assertTrue(overlay.is_absolute())
                self.assertNotEqual(backing.parent, overlay.parent)

    def test_installation_failure_reaches_terminal_summary_and_keeps_cleanup(self):
        row = {"available": True, "verdict": "failed", "stage": "installed"}
        for uninstall in (False, True):
            with self.subTest(uninstall=uninstall):
                status, events, summary, _, _, _ = self.exercise(
                    "run", installation_results=[row], with_uninstall=uninstall)
                self.assertEqual(status, 1)
                self.assertEqual(summary['verdict'], 'failed')
                self.assertEqual(summary['exit_status'], 1)
                self.assertEqual(summary['installation'], [row])
                self.assertIn('unexplained changes', summary['error'])
                for event in ('stop', 'after-reboot', 'install-report'):
                    self.assertIn(event, events)
                if uninstall:
                    self.assertIn('probe-cleanup', events)

    def test_both_modes_upgrade_and_reboot_before_baseline(self):
        for mode in ("run", "control"):
            status, events, summary, processes, archives, commands = self.exercise(mode)
            self.assertEqual(status, 0)
            self.assertEqual(events[:7], ["stock-package-service", "apt-update", "apt-full-upgrade", "git-and-make", "stock-holds",
                                          "reboot:updated-stock", "stock-holds-check"])
            self.assertLess(events.index("stock-holds-check"), events.index("before-dependencies"))
            self.assertTrue(summary["stock_holds"]["verified"])
            self.assertEqual({job["name"] for job in summary["stock_holds"]["held"]},
                             {job.name for job in guest_profiles.MINT.stock_holds.held})
            upgrade = next(call for call in commands if call.args[0] == "apt-full-upgrade")
            self.assertIn("DEBIAN_FRONTEND=noninteractive", upgrade.args[1])
            self.assertIn("DPkg::Lock::Timeout=600", upgrade.args[1])
            self.assertIn("-o Acquire::Retries=5", upgrade.args[1])
            self.assertIn("full-upgrade --yes", upgrade.args[1])
            self.assertTrue(upgrade.kwargs["sudo"])
            if mode == "control":
                self.assertEqual(events[events.index("before-dependencies") + 1:], ["stock-gstreamer-registry", "stock-idle", fresh_install.CONTROL_LABELS[0],
                    "reboot:" + fresh_install.CONTROL_LABELS[1], fresh_install.CONTROL_LABELS[1],
                    "reboot:" + fresh_install.CONTROL_LABELS[2], fresh_install.CONTROL_LABELS[2]])
                self.assertLess(events.index("portal-prerequisites"), events.index("before-dependencies"))
                self.assertEqual(archives, 0)
                self.assertFalse(any(call.args[0][0] == "git" for call in processes))
                self.assertIsNone(summary["revision"])
                self.assertIsNone(summary["launch"])
                self.assertEqual(len(summary["control"]), 3)
                self.assertIsNone(summary["uninstall"])
            else:
                self.assertLess(events.index("after-dependencies"), events.index("portal-prerequisites"))
                self.assertLess(events.index("installer-requirements"), events.index("portal-prerequisites"))
                self.assertLess(events.index("portal-prerequisites"), events.index("after-probe-prerequisites"))
                self.assertEqual(archives, 1)
                self.assertLess(events.index("before-dependencies"), events.index("install-host-dependencies"))
                deps = next(call.args[1] for call in commands if call.args[0] == "install-host-dependencies")
                self.assertIn("--install-only --development", deps)
                self.assertIn("--replace-crash-handler", deps)
                requirement = next(call.args[1] for call in commands if call.args[0] == "installer-requirements")
                self.assertIn("--tier development", requirement)
                self.assertEqual(len(summary["uninstall"]), 2)
                self.assertLess(events.index("user-purge"), events.index("probe-cleanup"))
                self.assertLess(events.index("probe-cleanup"), events.index("after-uninstall"))

    def test_desktop_checks_use_their_own_disk_after_the_measured_guest_ended(self):
        for profile in seeddesk_profiles():
            with self.subTest(profile=profile.name):
                _, plain, _, _, _, _ = self.exercise("run", distro=profile.name)
                self.assertEqual((self.overlays, len(self.machines)), ([(profile.base_name, "guest.qcow2")], 1))
                status, events, summary, _, _, _ = self.exercise("run", distro=profile.name, desktop_checks_branch=True)
                self.assertEqual((status, summary["verdict"]), (0, "passed"))
                self.assertEqual(self.overlays, [(profile.base_name, "guest.qcow2"), ("guest.qcow2", "guest-footprint.qcow2"),
                                                 ("guest.qcow2", "guest-desktop-checks.qcow2")])
                # The measured guest does exactly what it does without the checks, with the same hardware.
                self.assertEqual([event for event in events if not event.startswith("desktop:")], plain)
                measured, checked = self.machines
                self.assertEqual((measured.disk.name, measured.extra), ("guest-footprint.qcow2", []))
                self.assertEqual((checked.disk.name, checked.extra),
                                 ("guest-desktop-checks.qcow2", list(fresh_install.RECORDING_AUDIO_DEVICES) if profile.recording_evidence else []))
                self.assertEqual([Path(built.firmware[-1]).name if built.firmware else None for built in self.machines],
                                 ["guest-footprint.qcow2.vars.fd", "guest-desktop-checks.qcow2.vars.fd"] if profile.uefi else [None, None])
                # One guest at a time: no second guest's memory on top of the first.
                self.assertEqual(self.power, ["stop measured guest", "start desktop checks", "stop desktop checks"])
                expected = ["login", *(name for _, name, _, _ in (*profile.login_evidence_steps, *profile.installed_evidence_steps)),
                            *(["recording"] if profile.recording_evidence else []),
                            *(["access-denials-desktop-checks"] if profile.access_denials_command else [])]
                self.assertEqual([event.removeprefix("desktop:") for event in events if event.startswith("desktop:")], expected)
                self.assertEqual(self.left_disks, [])
                branches = summary["branches"]
                self.assertEqual({name: branch["outcome"] for name, branch in branches.items()},
                                 {"footprint": "passed", "desktop-checks": "passed"})
                self.assertEqual({name: branch["sound_card"] for name, branch in branches.items()},
                                 {"footprint": False, "desktop-checks": profile.recording_evidence})
                self.assertTrue(all(branch["disk_usage"]["apparent_bytes"] == 4 for branch in branches.values()))
                steps = {name: [step["name"] for step in summary["steps"] if step.get("branch") == name] for name in branches}
                self.assertEqual((steps["footprint"][0], steps["footprint"][-1]), ("footprint after-reboot", "footprint after uninstall reboot"))
                self.assertEqual(steps["desktop-checks"][:2], ["boot the desktop-checks branch",
                                                               "log in to SeedDesk at the login screen after a reboot"])

    def test_either_branch_fails_the_run_without_hiding_the_other_or_leaking_disks(self):
        fedora = {"distro": "fedora", "desktop_checks_branch": True}
        for failure, outcomes, error in (
                ("user-purge", ("failed", "passed"), "synthetic command failure"),
                ("after-uninstall-reboot", ("failed", "passed"), "synthetic reboot failure"),
                ("desktop:login", ("passed", "failed"), "desktop checks: synthetic command failure"),
                ("desktop:openh264-provider", ("passed", "failed"), "desktop checks: synthetic command failure"),
                ("desktop:recording", ("passed", "failed"), "desktop checks: synthetic command failure"),
                ("launch", ("not run", "not run"), "synthetic command failure")):
            with self.subTest(failure=failure):
                status, events, summary, _, _, _ = self.exercise("run", failure=failure, **fedora)
                self.assertEqual((status, summary["verdict"], summary["error"]), (1, "failed", error))
                self.assertEqual(tuple(branch["outcome"] for branch in summary["branches"].values()), outcomes)
                self.assertEqual(self.left_disks, [])
                # The denials of a failed login or recording are the ones worth reading.
                self.assertEqual("desktop:access-denials-desktop-checks" in events, outcomes[1] != "not run")
                self.assertEqual(self.power.count("start desktop checks"), self.power.count("stop desktop checks"))
                if failure == "launch":
                    self.assertEqual(len(self.overlays), 1)
        for failure, checked in ((("user-purge", "interrupt"), False), (("desktop:login", "interrupt"), True)):
            with self.subTest(failure=failure):
                status, _, summary, _, _, _ = self.exercise("run", failure=failure, **fedora)
                self.assertEqual((status, summary["verdict"]), (130, "interrupted"))
                self.assertEqual(self.left_disks, [])
                self.assertEqual("stop desktop checks" in self.power, checked)
        _, _, _, _, _, _ = self.exercise("run", keep=True, **fedora)
        self.assertEqual(self.left_disks, sorted(fresh_install.execution.WORKING_DISK_FILES))

    def test_forked_disks_leave_the_closed_parent_and_its_firmware_untouched(self):
        root = write_tree(self.temp_dir(), {"guest.qcow2": b"closed disk", "guest.qcow2.vars.fd": b"boot entries", "code": b"", "stock": b""})
        overlay = root / "guest.qcow2"
        for profile in (guest_profiles.MINT, guest_profiles.FEDORA):
            branches = {name: fresh_install.DiskBranch(root / f"{profile.name}-{name}.qcow2") for name in ("one", "two")}
            with self.subTest(profile=profile.name), \
                    patch.object(fresh_install.host_tools, "find_firmware", return_value=(root / "code", root / "stock")), \
                    patch.object(fresh_install, "host_tool", side_effect=str), \
                    patch.object(fresh_install.subprocess, "run") as created:
                fresh_install.fork_disk(overlay, branches, profile)
                self.assertEqual([call.args[0][-3:] for call in created.call_args_list],
                                 [["-b", str(overlay), str(branch.disk)] for branch in branches.values()])
                variables = [Path(str(branch.disk) + ".vars.fd") for branch in branches.values()]
                self.assertEqual([path.exists() for path in variables], [profile.uefi] * 2)
                if profile.uefi:
                    self.assertEqual([path.read_bytes() for path in variables], [b"boot entries"] * 2)
                    atomic_file.write_bytes(variables[0], b"changed by one guest")
                    self.assertEqual(variables[1].read_bytes(), b"boot entries")
                self.assertEqual((overlay.read_bytes(), Path(str(overlay) + ".vars.fd").read_bytes()), (b"closed disk", b"boot entries"))

    def test_release_gate_fresh_installs_check_the_desktop_after_the_footprint(self):
        checks = {check["id"]: check for check in json.loads((fresh_install.ROOT / "config/release_checks.json").read_text())["checks"]}
        for profile in seeddesk_profiles():
            with self.subTest(profile=profile.name), admitted_sds(env={}) as (call, _):
                command = checks["fresh-install-" + profile.name]["steps"][-1]
                self.assertEqual(command[:2], ["make", "fresh-install-test"])
                self.assertEqual(fresh_install.main(shlex.split(command[2].removeprefix("ARGS="))), 0)
                self.assertEqual(call.call_args.kwargs["history_key"], f"fresh-install-{profile.name}-run-uninstall-desktop")
        for options in ([], ["--footprint"]):
            self.assertMainRefused(["run", *options, "--desktop-checks-after-footprint"],
                                   "--desktop-checks-after-footprint requires --footprint --footprint-reboot", env={})

    def test_account_controller_round_trip_and_root_refusals(self):
        status, events, summary, _, _, _ = self.exercise("run", account_controller=True, root_controller_present=False)
        self.assertEqual((status, summary["verdict"], [r["operation"] for r in summary["root_operation_refusals"]]),
                         (1, "failed", ["stop", "uninstall --dry-run"]))
        self.assertLess(events.index("stop"), events.index("stop-login-unit"))
        self.assertLess(events.index("after-reboot-via-login-unit"), events.index("uninstall-dry-run"))
        self.assertIn("after-stop-via-login-unit", events)
        for forbidden in ("uninstall", "user-purge", "probe-cleanup", "after-uninstall", "after-uninstall-reboot"):
            self.assertNotIn(forbidden, events)
        st2, ev2, sum2, _, _, commands = self.exercise("run", account_controller=True)
        self.assertEqual((st2, sum2["root_operation_refusals"]), (0, []))
        ctl = runtime_probe.MAINTENANCE_CONTROLLER
        self.assertIn(unittest.mock.call("stop", ctl + " stop", sudo=True), commands)
        self.assertIn(unittest.mock.call("uninstall", ctl + " uninstall --purge --yes", sudo=True), commands)
        stopping = next(c.args[1] for c in commands if c.args[0] == "stop-before-uninstall")
        self.assertTrue("seeddesk-login@seedtest.service" in stopping and ctl + " stop" in stopping)
        self.assertLess(ev2.index("uninstall"), ev2.index("after-system-uninstall"))
        self.assertLess(ev2.index("after-system-uninstall"), ev2.index("user-purge"))
        self.assertLess(ev2.index("probe-cleanup"), ev2.index("after-uninstall"))
        for fallback in ("stop-login-unit", "uninstall-dry-run", "after-stop-via-login-unit"):
            self.assertNotIn(fallback, ev2)

    def test_installer_missing_requirement_fails_before_probe_packages_can_supply_it(self):
        for profile in seeddesk_profiles():
            status, events, _, _, _, _ = self.exercise("run", distro=profile.name, failure="installer-requirements")
            self.assertEqual(status, 1)
            self.assertIn("after-dependencies", events)
            self.assertNotIn("portal-prerequisites", events)
            self.assertNotIn("launch", events)

    def test_run_reboots_after_dependencies_only_when_the_script_asks(self):
        import guest_profiles
        # The launch refuses until every login has the groups the script added.
        for profile in seeddesk_profiles():
            with self.subTest(profile=profile.name):
                for output in ("SeedDesk added seedtest to render; recorded for uninstall.\n"
                               "Reboot now, then start SeedDesk with sudo make run-fast.\n",
                               "Reboot before starting the updated SeedDesk: every login and user service must acquire the new groups.\n"):
                    status, events, summary, _, _, _ = self.exercise("run", distro=profile.name, dependency_output=output)
                    self.assertEqual(status, 0)
                    at = events.index("after-dependencies")
                    self.assertEqual(events[at:at + 7], ["after-dependencies", "installer-requirements",
                        "packages-after-installer", "portal-prerequisites", "after-probe-prerequisites",
                        "reboot:dependencies-reboot", "launch"])
                    self.assertIn("reboot after dependencies", [step["name"] for step in summary["steps"]])
                status, events, _, _, _, _ = self.exercise("run", distro=profile.name, dependency_output="Start SeedDesk with sudo make run-fast.\n")
                self.assertEqual(status, 0)
                self.assertNotIn("reboot:dependencies-reboot", events)
                status, events, summary, _, _, _ = self.exercise(
                    "run", distro=profile.name, failure="dependencies-reboot",
                    dependency_output="Reboot now, then start SeedDesk with sudo make run-fast.\n")
                self.assertEqual(status, 1)
                self.assertNotIn("launch", events)

    def test_upgrade_and_reboot_failures_stop_before_any_baseline_or_install(self):
        for mode in ("control", "run"):
            for failure in ("apt-full-upgrade", "stock-holds", "updated-stock", "stock-holds-check"):
                status, events, summary, _, archives, _ = self.exercise(mode, failure)
                self.assertEqual(status, 1)
                self.assertEqual(summary["verdict"], "failed")
                self.assertNotIn("before-dependencies", events)
                self.assertNotIn("install-host-dependencies", events)
                self.assertEqual(archives, 0)

    def test_control_options_are_bounded_and_use_the_worker_pool(self):
        report = self.temp_dir() / "report"
        with admitted_main_env(extra=(patch.object(fresh_install.execution, "cache_lock"),)) as env:
            self.assertEqual(fresh_install.main(["--admitted", "--artifacts", str(report), "control"]), 0)
        defaults = env.run.call_args.args[0]
        self.assertEqual(defaults.idle_seconds, 1800)
        self.assertEqual(defaults.free_gib, 40)
        with admitted_sds() as (admitted, _):
            self.assertEqual(fresh_install.main(["control", "--keep"]), 0)
        self.assertIn("control", shlex.split(admitted.call_args.args[1]))
        self.assertEqual(admitted.call_args.kwargs["kind"], "vm")
        for options in (["--idle-seconds", "-1"], ["--idle-seconds", "86401"], ["--uninstall"]):
            self.assertMainRefusedAdhoc(["control", *options])

    def test_matched_control_copies_frozen_source_before_baseline_and_never_installs_or_launches(self):
        status, events, summary, processes, archives, commands = self.exercise("control", control_revision="frozen-source")
        self.assertEqual(status, 0)
        self.assertEqual(archives, 1)
        self.assertEqual(summary["revision"], "abc")
        self.assertIsNone(summary["launch"])
        self.assertNotIn("install-host-dependencies", events)
        self.assertNotIn("launch", events)
        self.assertNotIn("post-install-stages", events)
        names = [row["name"] for row in summary["steps"]]
        self.assertLess(names.index("checkout"), names.index("footprint before dependencies"))
        self.assertTrue(any("frozen-source^{commit}" in row.args[0] for row in processes))


class RecordingTests(FreshInstallTestCase):
    def _recorder(self, labels=None):
        guest = make_guest(self.temp_dir(), mock=False, run=lambda *args, **kwargs: None, argv=lambda command: [command])
        return fresh_install.FootprintRecorder(guest, labels) if labels is not None else fresh_install.FootprintRecorder(guest)

    def _capture(self, recorder, label, data, *, patch_log=False):
        downloaded = SimpleNamespace(returncode=0, stdout=gzip.compress(json.dumps(data).encode()))
        with patch.object(fresh_install.subprocess, "run", return_value=downloaded), \
                (patch.object(fresh_install, "log") if patch_log else nullcontext()) as printed:
            recorder.capture(label)
        return printed

    def test_control_classifies_every_capture_and_prints_all_unexpected_differences(self):
        recorder = self._recorder(fresh_install.CONTROL_LABELS)
        for label in ("before-dependencies", *fresh_install.CONTROL_LABELS):
            data = snapshot(label)
            if label == fresh_install.CONTROL_LABELS[0]:
                for name in ("/etc/seeddesk-residual", "/var/lib/unexplained"):
                    data["files"][name] = file_record()
            printed = self._capture(recorder, label, data, patch_log=True)
            if label == fresh_install.CONTROL_LABELS[0]:
                unexpected = [call.args[0] for call in printed.call_args_list if call.args[0].startswith("Unexpected: ")]
                self.assertEqual(len(unexpected), 2)
                self.assertIn("/etc/seeddesk-residual", unexpected[0])
        self.assertEqual(fresh_install.measurement_verdict(recorder, True, 3), "failed")
        recorder.uninstall_results[0]["verdict"] = "passed"
        self.assertEqual(fresh_install.measurement_verdict(recorder, True, 3), "passed")
        recorder.uninstall_results.pop()
        self.assertEqual(fresh_install.measurement_verdict(recorder, True, 3), "failed")
        index = json.loads((recorder.directory / "index.json").read_text())
        self.assertIsNone(index["uninstall"])
        self.assertEqual(len(index["comparisons"]), 3)
        self.assertEqual(index["comparisons"][0]["verdict"], "failed")
        # The run keeps findings and counts; expectations stay in each file.
        first = index["comparisons"][0]
        self.assertNotIn("expected", first)
        self.assertEqual(len(first["unexpected"]), 2)
        details = json.loads((recorder.directory / first["details"]).read_text())
        self.assertEqual(len(details["expected"]), first["expected_count"])
        self.assertEqual(details["unexpected"], first["unexpected"])
        for label in fresh_install.CONTROL_LABELS:
            self.assertTrue((recorder.directory / (label + "-verdict.txt")).exists())

    def test_arbitrary_future_step_gets_both_consecutive_and_baseline_diffs(self):
        recorder = self._recorder()
        for label in ("before-dependencies", "after-dependencies", "running", "after-stop", "after-reboot", "after-uninstall"):
            data = snapshot(label)
            if label not in ("before-dependencies", "after-uninstall"):
                data["files"]["/var/lib/seeddesk/artifact/seeddeskctl"] = file_record()
            self._capture(recorder, label, data)
        index = json.loads((recorder.directory / "index.json").read_text())
        self.assertEqual(len(index["snapshots"]), 6)
        self.assertEqual(index["snapshots"][-1]["diffs"], ["after-reboot--after-uninstall", "before-dependencies--after-uninstall"])
        diff = json.loads((recorder.directory / "before-dependencies--after-uninstall.json").read_text())
        self.assertTrue(diff["complete"])
        self.assertFalse(any(any(changes.values()) for changes in diff["changes"].values()))
        self.assertTrue((recorder.directory / "before-dependencies--after-uninstall.txt").is_file())

    def test_options_and_measurement_verdicts(self):
        for options in (("--footprint-reboot",), ("--uninstall",), ("--footprint", "--uninstall"), ("--footprint", "--answer-prompt")):
            self.assertMainRefusedAdhoc(["run", *options])
        with admitted_sds() as (admitted, _):
            self.assertEqual(fresh_install.main(["run", "--footprint", "--footprint-reboot", "--uninstall"]), 0)
        self.assertIn("--uninstall", shlex.split(admitted.call_args.args[1]))
        failure, passing = dict(available=True, verdict="failed"), dict(available=True, verdict="passed")
        rec = SimpleNamespace(complete=True, provider_checks=[], installation_results=[failure],
                              uninstall_results=[dict(verdict="passed"), dict(verdict="passed")])
        for uninstall in (False, True):
            self.assertEqual(fresh_install.measurement_verdict(rec, uninstall), "failed")
            rec.installation_results = [failure, passing]
            self.assertEqual(fresh_install.measurement_verdict(rec, uninstall), "failed")
        rec.installation_results = [dict(available=False, verdict="failed")]
        self.assertEqual(fresh_install.measurement_verdict(rec, False), "passed")
        rec.complete, rec.installation_results = False, [failure]
        self.assertEqual(fresh_install.measurement_verdict(rec, False), "incomplete")
        recorder = self._recorder()
        for label in ("before-dependencies", "after-uninstall", "after-uninstall-reboot"):
            self._capture(recorder, label, snapshot(label))
        self.assertEqual(fresh_install.measurement_verdict(recorder, True), "passed")
        for label in ("after-uninstall", "after-uninstall-reboot"):
            self.assertEqual(json.loads((recorder.directory / f"{label}-verdict.json").read_text())["verdict"], "passed")
        recorder.uninstall_results.pop()
        self.assertEqual(fresh_install.measurement_verdict(recorder, True), "failed")
        recorder.records[0]["complete"] = False
        self.assertEqual((fresh_install.measurement_verdict(recorder, False), fresh_install.measurement_verdict(recorder, True)),
                         ("incomplete", "incomplete"))


class GuestProfileTests(FreshInstallTestCase):
    def test_stock_preparation_and_profile_identities(self):
        profile = guest_profiles.selected(SimpleNamespace())
        self.assertIs(profile, guest_profiles.MINT)
        self.assertEqual((profile.base_name, profile.iso_sha256),
                         ("linuxmint-22.3-cinnamon-key-ssh-installed.qcow2",
                          "a081ab202cfda17f6924128dbd2de8b63518ac0531bcfe3f1a1b88097c459bd4"))
        events, guest = [], Mock()
        fresh_install.prepare_stock(guest, lambda title, action: (events.append(title), action()),
                                    lambda label: events.append(label))
        self.assertEqual(events, ["quiet apt's background jobs", "apt update", "apt full upgrade", "git and make", "reboot updated stock", "updated-stock"])
        self.assertEqual([call.args[0] for call in guest.run.call_args_list], ["stock-package-service", "apt-update", "apt-full-upgrade", "git-and-make"])
        self.assertTrue(all(call.kwargs == {"sudo": True} for call in guest.run.call_args_list))
        arch_events, arch_guest = [], Mock()
        arch_guest.run.side_effect = lambda *args, **kw: arch_events.append((args, kw))
        fresh_install.prepare_stock(arch_guest, lambda title, action: action(),
                                    lambda label: arch_events.append(label), guest_profiles.ARCH)
        self.assertEqual(arch_events, [(("pacman-upgrade", "pacman --color never -Syu --needed --noconfirm git make"),
                                        {"sudo": True}), "updated-stock"])

    def test_holds_apply_before_the_reboot_and_are_proven_and_recorded_after_it(self):
        for profile in guest_profiles.PROFILES.values():
            with self.subTest(profile=profile.name):
                root, events, holds = self.temp_dir(), [], {}
                guest = Mock()
                guest.machine.artifacts = root
                def run(name, command, *, sudo, _root=root, _events=events):
                    self.assertTrue(sudo)
                    _events.append(name)
                    if name == "stock-holds-check":
                        atomic_file.write_text(_root / "stock-holds-check.log", 'earlier line\n{"active_timers": {"system": [], "user": []}}\n')
                guest.run.side_effect = run
                fresh_install.prepare_stock(guest, lambda title, action: action(), events.append, profile, holds=holds)
                self.assertEqual(events[-3:], ["stock-holds", "updated-stock", "stock-holds-check"])
                self.assertEqual((holds["verified"], holds["active_timers"]), (True, {"system": [], "user": []}))
                self.assertEqual([job["name"] for job in holds["held"]], [job.name for job in profile.stock_holds.held])
                self.assertTrue(holds["held"] and all(job["reason"] for group in ("held", "left_alone") for job in holds[group]))
        failed, holds = Mock(), {}
        failed.run.side_effect = lambda name, *args, **kw: (_ for _ in ()).throw(fresh_install.Failure(name)) if name == "stock-holds-check" else None
        with self.assertRaisesRegex(fresh_install.Failure, "stock-holds-check"):
            fresh_install.prepare_stock(failed, lambda title, action: action(), Mock(), holds=holds)
        self.assertIs(holds["verified"], False)

    def test_holds_name_triggers_only_and_never_a_service_seeddesk_may_ask(self):
        for profile in guest_profiles.PROFILES.values():
            with self.subTest(profile=profile.name):
                held = [(job.manager, job.name) for job in profile.stock_holds.held]
                alone = [(job.manager, job.name) for job in profile.stock_holds.left_alone]
                self.assertEqual(len(set(held + alone)), len(held + alone))
                self.assertLessEqual({name for manager, name in held if manager != "setting" and not name.endswith(".timer")},
                                     {"anacron.service"})
                self.assertLessEqual({("system", "fwupd.service"), ("system", "packagekit.service"),
                                      ("system", "systemd-tmpfiles-clean.timer"), ("user", "systemd-tmpfiles-clean.timer")}, set(alone))
                for job in profile.stock_holds.held:
                    self.assertEqual(bool(job.apply and job.check and job.refused), job.manager == "setting")

    def test_the_guest_program_applies_each_hold_and_refuses_a_moving_system(self):
        plan = dataclasses_asdict(guest_profiles.StockHolds((
            guest_profiles.StockJob("daily.timer", "reason"), guest_profiles.StockJob("cache.timer", "reason", "user"),
            guest_profiles.StockJob("updates", "reason", "setting", apply=("set", "off"), check=("get",), refused=("true", ""), account=True),
        ), (guest_profiles.StockJob("clean.timer", "reason"),)))
        states = {"daily.timer": "masked", "cache.timer": "masked"}
        answers = {"setting": "false\n", "system": "clean.timer loaded active waiting Clean\n", "user": ""}
        calls = []
        def execute(argv, *, account=False):
            calls.append((" ".join(argv), account))
            if "is-enabled" in argv:
                output = states.get(argv[-1], "")
            elif argv[0] == "get":
                output = answers["setting"]
            elif "list-units" in argv:
                output = answers["user" if "--user" in argv else "system"]
            else:
                output = ""
            return SimpleNamespace(returncode=0, stdout=output, stderr="")
        stock_holds.apply(plan, run=execute)
        self.assertEqual([call for call in calls if "is-enabled" not in call[0]],
                         [("systemctl mask daily.timer", False), ("systemctl --global mask cache.timer", False), ("set off", True)])
        self.assertEqual(stock_holds.verify(plan, run=execute), {"system": ["clean.timer"], "user": []})
        for change, where, value, message in (
                ("unit", states, ("daily.timer", "enabled"), "system unit daily.timer is enabled"),
                ("user unit", states, ("cache.timer", "enabled"), "user unit cache.timer is enabled"),
                ("setting", answers, ("setting", "true\n"), "setting updates is not in effect"),
                ("unknown system timer", answers, ("system", "new.timer loaded active waiting New\n"), "system timer new.timer is active"),
                ("timer of the other manager", answers, ("user", "clean.timer loaded active waiting Clean\n"), "user timer clean.timer is active")):
            with self.subTest(change=change), patch.dict(where, dict([value])), self.assertRaisesRegex(RuntimeError, message):
                stock_holds.verify(plan, run=execute)
        with patch.dict(states, {"daily.timer": "not-found"}), self.assertRaisesRegex(RuntimeError, "no system unit daily.timer"):
            stock_holds.apply(plan, run=execute)

    def test_apts_background_jobs_are_masked_and_awaited_before_the_first_package_step(self):
        for profile in (guest_profiles.MINT, guest_profiles.UBUNTU):
            self.assertEqual(profile.stock_steps[0][1:], ("stock-package-service", guest_profiles.QUIET_APT_BACKGROUND_JOBS))
            # The same timers stay off after the reboot that drops the runtime mask.
            self.assertLessEqual({job + ".timer" for job in guest_profiles.APT_BACKGROUND_JOBS},
                                 {job.name for job in profile.stock_holds.held})
        for mask_status in (0, 1):
            with self.subTest(mask_status=mask_status):
                tools = self.temp_dir()
                record = f"#!/bin/sh\necho \"${{0##*/}} $*\" >> {shlex.quote(str(tools / 'calls'))}\n"  # atomic-write: exempt the recorder is read after the command exits
                write_stubs(tools, {"systemctl": record + f"exit {mask_status}\n", "systemd-run": record})
                result = subprocess.run(["/bin/sh", "-c", guest_profiles.QUIET_APT_BACKGROUND_JOBS],
                                        env={"PATH": f"{tools}:/usr/bin:/bin"}, capture_output=True, text=True)
                self.assertEqual(result.returncode, mask_status, result.stderr)
                # Masked first, so no new run can start while the last one is awaited; nothing stops or kills a run.
                self.assertEqual((tools / "calls").read_text().splitlines(), [
                    "systemctl mask --runtime --now apt-daily.timer apt-daily-upgrade.timer",
                    "systemd-run --quiet --wait --property=After=apt-daily.service "
                    "--property=After=apt-daily-upgrade.service true"][:1 if mask_status else 2])

    def test_apt_update_retries_bounded_times_only_on_mirror_sync(self):
        mirror_sync = (
            "Err:1 http://archive.ubuntu.com/ubuntu noble-updates/main amd64 Packages\n"
            "  File has unexpected size (12345 != 67890). Mirror sync in progress? [IP: 127.0.0.1 80]\n"
            "E: Some index files failed to download.\n"
        )
        other_100 = "E: Could not resolve 'archive.ubuntu.com'\n"
        for replies, expected_status, expected_attempts in (
            (["ok"], 0, 1),
            (["mirror-sync", "ok"], 0, 2),
            (["mirror-sync"] * 3, 100, 3),
            (["other-100"], 100, 1),
            (["other-1"], 1, 1),
        ):
            with self.subTest(replies=replies):
                tools = self.temp_dir()
                log_path = tools / "apt-update.log"
                atomic_file.write_text(tools / "replies", "\n".join(replies) + "\n")
                write_stubs(tools, {
                    "apt-get": (
                        "#!/bin/sh\n"
                        f"echo \"$@\" >> {shlex.quote(str(tools / 'calls'))}\n"  # atomic-write: exempt the fake apt-get's recorder and replies are read after it exits
                        f"reply=$(head -n1 {shlex.quote(str(tools / 'replies'))}); "
                        f"sed -i 1d {shlex.quote(str(tools / 'replies'))}\n"  # atomic-write: exempt the fake apt-get's recorder and replies are read after it exits
                        "case \"$reply\" in\n"
                        f"  mirror-sync) printf %s {shlex.quote(mirror_sync)} >&2; exit 100;;\n"
                        f"  other-100) printf %s {shlex.quote(other_100)} >&2; exit 100;;\n"
                        "  other-1) echo 'unexpected failure' >&2; exit 1;;\n"
                        "  ok) echo 'Reading package lists...'; exit 0;;\n"
                        "esac\n"
                    ),
                })
                command = guest_profiles.apt_update_waiting_for_mirror_sync(wait_seconds=0, attempts=3)
                command = command.replace("/tmp/seeddesk-apt-update.log", str(log_path))
                result = subprocess.run(["/bin/sh", "-c", command],
                                        env={"PATH": f"{tools}:/usr/bin:/bin"},
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, expected_status, result.stdout + result.stderr)
                self.assertEqual((tools / "calls").read_text().splitlines(),
                                 ["-o DPkg::Lock::Timeout=600 update"] * expected_attempts)
                self.assertFalse(log_path.exists())
        self.assertGreater(guest_profiles.APT_MIRROR_SYNC_ATTEMPTS, 1)
        self.assertGreater(guest_profiles.APT_MIRROR_SYNC_WAIT_SECONDS, 0)
        expected_command = guest_profiles.apt_update_waiting_for_mirror_sync()
        self.assertEqual(guest_profiles.MINT.stock_steps[1][2], expected_command)
        self.assertEqual(guest_profiles.UBUNTU.stock_steps[1][2], expected_command)

    def test_apt_transactions_retry_a_stale_index_404_and_stop_on_other_errors(self):
        stale_404 = (
            "Err:1 http://security.ubuntu.com/ubuntu noble-security/main amd64 python3.12 3.12.3-1ubuntu0.19\n"
            "  404  Not Found [IP: 185.125.190.82 80]\n"
            "E: Failed to fetch http://security.ubuntu.com/ubuntu/pool/main/p/python3.12/python3.12_amd64.deb  404  Not Found\n"
            "E: Unable to fetch some archives, maybe run apt-get update or try with --fix-missing?\n"
        )
        other_403 = (
            "E: Failed to fetch http://security.ubuntu.com/ubuntu/pool/main/p/python3.12/python3.12_amd64.deb  403  Forbidden\n"
            "E: Unable to fetch some archives, maybe run apt-get update or try with --fix-missing?\n"
        )
        only_404 = "E: Failed to fetch http://security.ubuntu.com/ubuntu/dists/noble/InRelease  404  Not Found\n"
        cases = (
            (["ok"], 0, ["transaction"]),
            (["stale-404", "update-ok", "ok"], 0, ["transaction", "update", "transaction"]),
            (["stale-404", "update-ok", "stale-404", "update-ok", "stale-404"], 100,
             ["transaction", "update", "transaction", "update", "transaction"]),
            (["stale-404", "update-fail"], 100, ["transaction", "update"]),
            (["other-403"], 100, ["transaction"]),
            (["only-404"], 100, ["transaction"]),
            (["other-1"], 1, ["transaction"]),
        )
        builders = (("full-upgrade", "upgrade", guest_profiles.apt_full_upgrade_retrying_stale_index),
                    ("install", "install", lambda **options: guest_profiles.apt_install_retrying_stale_index("git", "make", **options)))
        for (operation, log_name, build), (replies, expected_status, calls) in itertools.product(builders, cases):
            expected_calls = [operation if call == "transaction" else call for call in calls]
            with self.subTest(operation=operation, replies=replies):
                tools = self.temp_dir()
                transaction_log = tools / "apt-transaction.log"
                update_log = tools / "apt-update.log"
                atomic_file.write_text(tools / "replies", "\n".join(replies) + "\n")
                write_stubs(tools, {
                    "apt-get": (
                        "#!/bin/sh\n"
                        "subcmd='other'\n"
                        "for arg in \"$@\"; do\n"
                        "  case \"$arg\" in update|full-upgrade|install) subcmd=\"$arg\";; esac\n"
                        "done\n"
                        f"echo \"$subcmd\" >> {shlex.quote(str(tools / 'calls'))}\n"  # atomic-write: exempt stub recorder read after process exits
                        f"reply=$(head -n1 {shlex.quote(str(tools / 'replies'))}); "
                        f"sed -i 1d {shlex.quote(str(tools / 'replies'))}\n"  # atomic-write: exempt stub queue read after process exits
                        "case \"$reply\" in\n"
                        f"  stale-404) printf %s {shlex.quote(stale_404)} >&2; exit 100;;\n"
                        f"  other-403) printf %s {shlex.quote(other_403)} >&2; exit 100;;\n"
                        f"  only-404) printf %s {shlex.quote(only_404)} >&2; exit 100;;\n"
                        "  update-fail) echo 'E: Failed to fetch mirror' >&2; exit 100;;\n"
                        "  update-ok) echo 'Reading package lists...'; exit 0;;\n"
                        "  other-1) echo 'unexpected failure' >&2; exit 1;;\n"
                        "  ok) echo '0 upgraded, 0 newly installed.'; exit 0;;\n"
                        "esac\n"
                    ),
                })
                command = build(wait_seconds=0, attempts=3)
                command = command.replace(f"/tmp/seeddesk-apt-{log_name}.log", str(transaction_log))
                command = command.replace("/tmp/seeddesk-apt-update.log", str(update_log))
                result = subprocess.run(["/bin/sh", "-c", command],
                                        env={"PATH": f"{tools}:/usr/bin:/bin"},
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, expected_status, result.stdout + result.stderr)
                self.assertEqual((tools / "calls").read_text().splitlines(), expected_calls)
                self.assertFalse(transaction_log.exists())
                self.assertFalse(update_log.exists())
        expected_upgrade = guest_profiles.apt_full_upgrade_retrying_stale_index()
        self.assertEqual(guest_profiles.MINT.stock_steps[2][2], expected_upgrade)
        self.assertEqual(guest_profiles.UBUNTU.stock_steps[2][2], expected_upgrade)
        for profile in (guest_profiles.MINT, guest_profiles.UBUNTU):
            self.assertEqual(profile.stock_steps[3][1:], ("git-and-make", guest_profiles.apt_install_retrying_stale_index("git", "make")))
        guest = Mock()
        probe_packages.DpkgProbeBackend().install(guest, ["probe-binding"])
        self.assertEqual(guest.run.call_args_list[0], unittest.mock.call("portal-prerequisites", guest_profiles.apt_install_retrying_stale_index(
            "probe-binding", options="-o DPkg::Lock::Timeout=600 -o Acquire::Retries=5"), sudo=True))

    def test_control_uses_one_flow_for_every_profile(self):
        import guest_profiles
        for profile in guest_profiles.PROFILES.values():
            with self.subTest(profile=profile.name):
                status, events, summary, processes, archives, commands = HarnessFlowTests().exercise("control", distro=profile.name)
                self.assertEqual(status, 0)
                self.assertEqual(archives, 0)
                self.assertEqual(summary["image"], profile.base_name)
                self.assertEqual(len(summary["control"]), 3)
                self.assertEqual([event for event in events if event.startswith("reboot:")],
                                 ["reboot:updated-stock", "reboot:stock-session-2", "reboot:stock-session-3",
                                  "reboot:after-control-reboot", "reboot:after-control-final-reboot"])
                self.assertEqual([event for event in events if event in (*footprint.STOCK_LABELS, "before-dependencies", *fresh_install.CONTROL_LABELS)],
                                 [*footprint.STOCK_LABELS, "before-dependencies", *fresh_install.CONTROL_LABELS])
                self.assertEqual(summary["stock_measurement"]["first_writes"], dict.fromkeys(profile.stock_first_writes, False))
                stock_names = {step[1] for step in profile.stock_steps}
                self.assertEqual([call.args[0] for call in commands if call.args[0] in stock_names],
                                 [step[1] for step in profile.stock_steps])
                self.assertNotIn("install-host-dependencies", events)
                self.assertNotIn("launch", events)

    def test_base_phases_and_sealing_are_shared_for_every_profile(self):
        for profile in guest_profiles.PROFILES.values():
            for ready in (True, False):
                with self.subTest(profile=profile.name, ready=ready):
                    root = self.temp_dir()
                    machines = []
                    guest = Mock()
                    guest.output.return_value = "fixture\n"
                    guest.wait_for_desktop.return_value = "Name=seedtest Type=wayland Active=yes"

                    def extract(iso, boot, members):
                        atomic_file.write_text(boot / "grub.cfg", "linux /casper/vmlinuz boot=casper quiet splash --\n" + (
                            "linux /images/pxeboot/vmlinuz inst.stage2=hd:LABEL=Fedora-E-dvd-x86_64-44 quiet\n"
                            if profile.installer == "anaconda" else ""))
                        if profile.installer_source:
                            atomic_file.write_text(boot / "install-sources.yaml", "- id: " + profile.installer_source + "\n")

                    def new_machine(*args, **kwargs):
                        machine = Mock()
                        machine.check_serial_failure.return_value = ready
                        machine.serial_log = root / kwargs["serial_name"]
                        machines.append(machine)
                        return machine

                    def firmware(path):
                        atomic_file.write_bytes(path, b"firmware")
                        return ["fixture-firmware"]

                    arguments = SimpleNamespace(cache=root, rebuild=False, iso=None, disk_gib=256, display=False, distro=profile.name)
                    with base_install_env(
                        root, base_name=profile.base_name, extract=extract, machine_factory=new_machine,
                        serve_port=1234, extra=(
                            patch.object(fresh_install, "Guest", return_value=guest),
                            patch.object(fresh_install, "uefi_drives", side_effect=firmware),
                        ),
                    ):
                        if ready:
                            self.assertEqual(fresh_install.base(arguments), 0)
                        else:
                            with self.assertRaises(fresh_install.Failure):
                                fresh_install.base(arguments)
                    self.assertEqual((root / profile.base_name).exists(), ready)
                    self.assertEqual(len(machines), 2 if ready else 1)
                    for machine in machines:
                        machine.stop.assert_called_once()
                    if ready:
                        guest.wait_for_ssh.assert_called_once_with(fresh_install.FIRST_BOOT_SECONDS, first_boot=profile.wait_first_boot_marker)
                        guest.power_off.assert_called_once()
                        self.assertEqual((root / profile.base_name).stat().st_mode & 0o7777, 0o444)
                    else:
                        guest.wait_for_ssh.assert_not_called()

    def test_arch_configuration_payloads_and_schema(self):
        import arch_install
        from uuid import UUID
        profile, fixture = guest_profiles.ARCH, ARCHINSTALL_309
        self.assertTrue(profile.run_expected)
        self.assertEqual((profile.first_installation[0], profile.first_installation[-1]),
                         ("sudo pacman --color never -Syu --needed --noconfirm git make", "sudo make run-fast"))
        self.assertNotEqual(profile.base_name, guest_profiles.MINT.base_name)
        with self.assertRaises(ValueError):
            arch_install.configuration(16)
        for disk_gib in (32, 64, 256):
            files = arch_install.payloads(b"ssh-ed25519 fixture\n", disk_gib)
            config = json.loads(files["archinstall.json"])
            self.assertEqual(set(config), set(fixture["scalars"]) | {
                "bootloader", "disk_config", "locale_config", "mirror_config",
                "network_config", "audio_config", "profile_config"})
            for key, expected in fixture["scalars"].items():
                self.assertEqual(config[key], expected, key)
                self.assertIs(type(config[key]), type(expected), key)
            self.assertIn(config["bootloader"], fixture["bootloader"])
            # set_locale in 3.0.9 accepts language with or without .UTF-8.
            self.assertEqual((config["locale_config"], config["mirror_config"]),
                             (fixture["locale_config"], fixture["mirror_config"]))
            self.assertEqual((set(config["network_config"]), set(config["audio_config"])), ({"type"}, {"audio"}))
            self.assertIn(config["network_config"]["type"], fixture["network_type"])
            self.assertIn(config["audio_config"]["audio"], fixture["audio"])
            pconf = config["profile_config"]
            self.assertEqual((set(pconf), pconf["greeter"], pconf["profile"]),
                             ({"gfx_driver", "greeter", "profile"}, "sddm", fixture["profile"]))
            self.assertIn(pconf["gfx_driver"], fixture["gfx_driver"])
            layout = config["disk_config"]
            self.assertEqual(set(layout), {"config_type", "device_modifications"})
            self.assertIn(layout["config_type"], fixture["config_type"])
            self.assertEqual(len(layout["device_modifications"]), 1)
            device = layout["device_modifications"][0]
            self.assertEqual((set(device), device["device"], device["wipe"]),
                             ({"device", "wipe", "partitions"}, "/dev/vda", True))
            self.assertEqual(len(device["partitions"]), 2)
            esp, root = device["partitions"]
            self.assertEqual((esp["fs_type"], esp["mountpoint"], esp["flags"]), ("fat32", "/boot", ["boot", "esp"]))
            self.assertEqual(root["start"]["value"] + root["size"]["value"], disk_gib * 1024 - 1)
            identities, end = set(), 1
            for part in device["partitions"]:
                self.assertEqual(set(part), {"obj_id", "status", "type", "dev_path", "start", "size",
                                             "fs_type", "mountpoint", "mount_options", "flags", "btrfs"})
                identities.add(UUID(part["obj_id"]))
                for key in ("status", "type", "fs_type"):
                    self.assertIn(part[key], fixture[key])
                self.assertEqual((part["status"], part["dev_path"], part["mount_options"], part["btrfs"]),
                                 ("create", None, [], []))
                self.assertTrue(set(part["flags"]) <= fixture["flags"])
                self.assertIn(part["mountpoint"], {"/boot", "/"})
                for key in ("start", "size"):
                    sz = part[key]
                    self.assertEqual((set(sz), type(sz["value"]), sz["unit"], sz["sector_size"]),
                                     ({"value", "unit", "sector_size"}, int, "MiB", {"value": 512, "unit": "B"}))
                    self.assertGreater(sz["value"], 0)
                    self.assertIn(sz["unit"], fixture["units"])
                self.assertGreaterEqual(part["start"]["value"], end)
                end = part["start"]["value"] + part["size"]["value"]
            self.assertEqual(len(identities), 2)
            creds = json.loads(files["archinstall-credentials.json"])
            self.assertEqual(creds, fixture["credentials"])
            self.assertEqual(creds["users"][0]["!password"], fresh_install.PASSWORD)
        body = arch_install.installer_script(files, 1234)
        for name, data in files.items():
            self.assertIn(f"{hashlib.sha256(data).hexdigest()}  /tmp/{name}".encode(), body)
        for content in (body, files["arch-setup.sh"]):
            completed = subprocess.run(["bash", "-n"], input=content, capture_output=True)
            self.assertEqual(completed.returncode, 0, completed.stderr)

    def test_image_disk_usage_distinguishes_allocation_and_refuses_symlinks(self):
        import execution
        import stat
        image = Path("fixture.qcow2")
        info = SimpleNamespace(st_mode=stat.S_IFREG | 0o444, st_size=1024 * 1024, st_blocks=8)
        with patch.object(Path, "lstat", return_value=info):
            self.assertEqual(execution.disk_usage({"base": image}), {
                "base": {"apparent_bytes": 1024 * 1024, "allocated_bytes": 4096}})
        with patch.object(Path, "lstat", side_effect=FileNotFoundError):
            self.assertEqual(execution.disk_usage({"base": image}), {"base": None})
        info.st_mode = stat.S_IFLNK | 0o777
        with patch.object(Path, "lstat", return_value=info):
            with self.assertRaisesRegex(OSError, "non-regular diagnostic image"):
                execution.disk_usage({"base": image})

    def test_arch_dry_run_failure_stops_before_keyring_and_installation(self):
        import arch_install
        root = self.temp_dir()
        (root / "etc/pacman.d").mkdir(parents=True)
        (root / "tmp").mkdir()
        files = arch_install.payloads(b"ssh-ed25519 fixture\n", 256)
        write_tree(root, files)
        binaries = write_stubs(root / "bin", {
            "curl": '#!/bin/sh\nfor last; do :; done; cp "$FIXTURE/${last##*/}" "$last"\n',
            "python": "#!/bin/sh\nexit 0\n",
            "systemctl": '#!/bin/sh\ncase "$1" in show) echo success;; esac; exit 0\n',
            "sync": "#!/bin/sh\nexit 0\n",
            "pacman": '#!/bin/sh\necho unexpected-keyring >> "$FIXTURE/events"; exit 0\n',  # atomic-write: exempt command trace is read only after the subprocess exits
            "archinstall": '#!/bin/sh\nprintf "%s\\n" "$*" >> "$FIXTURE/events"; echo invalid-schema; exit 1\n',  # atomic-write: exempt command trace is read only after the subprocess exits
        })
        body = arch_install.installer_script(files, 1234).decode()
        for prefix in ("/tmp", "/etc/pacman.d", "/mnt"):
            body = body.replace(prefix, str(root) + prefix)
        body = body.replace("/dev/ttyS0", str(root / "serial.log"))
        completed = subprocess.run(["bash", "-c", body], capture_output=True, text=True,
                                   env={**os.environ, "FIXTURE": str(root), "PATH": str(binaries) + ":/usr/bin:/bin"})
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertTrue((root / "serial.log").exists(), completed.stderr)
        self.assertTrue((root / "events").exists(), (root / "serial.log").read_text())
        events = (root / "events").read_text().splitlines()
        self.assertEqual(len(events), 1)
        self.assertIn("--dry-run", events[0])
        self.assertIn("--silent --offline --skip-version-check", events[0])
        self.assertIn("invalid-schema", (root / "serial.log").read_text())
        self.assertIn("validating archinstall configuration (exit 1)", (root / "serial.log").read_text())
        self.assertFalse((root / "etc/pacman.d/mirrorlist").exists())

    def test_arch_setup_executes_into_fixture_with_modes_login_and_console(self):
        import arch_install
        key = b"ssh-ed25519 fixture-key\n"
        root = write_tree(self.temp_dir(), {
            "usr/share/wayland-sessions/plasma.desktop": "[Desktop Entry]\nName=Plasma\n",
            "boot/loader/entries/arch.conf": "title Arch\noptions root=UUID=fixture rw\n",
        })
        entry = root / "boot/loader/entries/arch.conf"
        binaries = write_stubs(root / "bin", {
            "chown": "#!/bin/sh\nexit 0\n", "systemctl": "#!/bin/sh\nexit 0\n",
            "id": "#!/bin/sh\necho seedtest wheel\n", "visudo": "#!/bin/sh\nexit 0\n",
        })
        script = arch_install.setup_script(key)
        for prefix in ("/home/seedtest", "/usr/share", "/etc/sddm.conf.d", "/etc/pacman.d", "/boot/loader"):
            script = script.replace(prefix, str(root) + prefix)
        completed = subprocess.run(["bash", "-c", script], capture_output=True, text=True,
                                   env={**os.environ, "PATH": str(binaries) + ":/usr/bin:/bin"})
        self.assertEqual(completed.returncode, 0, completed.stderr)
        saved = root / "home/seedtest/.ssh/authorized_keys"
        self.assertEqual(saved.read_bytes(), key)
        self.assertEqual(saved.stat().st_mode & 0o7777, 0o600)
        self.assertEqual(saved.parent.stat().st_mode & 0o7777, 0o700)
        login = (root / "etc/sddm.conf.d/seeddesk-fresh-install.conf").read_text()
        self.assertEqual(login, "[Autologin]\nUser=seedtest\nSession=plasma.desktop\nRelogin=true\n")
        self.assertEqual(entry.read_text(), "title Arch\noptions root=UUID=fixture rw console=tty0 console=ttyS0,115200\n")

    def test_discovery_probes_known_paths_and_paired_firmware_in_order(self):
        import host_tools
        wanted = Path("/bin/7zz")
        with patch.object(host_tools, "trusted_file", side_effect=lambda path, **kw: path if path == wanted else None) as check:
            self.assertEqual(host_tools.find_tool("7z", "7zz"), str(wanted))
        self.assertEqual(check.call_args_list[-1].args[0], wanted)
        # A chat sandbox's account-owned adapter at /usr/bin/git is skipped
        # for the root-owned native Git the sandbox pins.
        pinned = Path(host_tools.SANDBOX_PINNED["git"])
        with patch.object(host_tools, "pinned_tool", side_effect=lambda path: path if path == pinned else None), \
                patch.object(host_tools, "trusted_file", return_value=None):
            self.assertEqual(host_tools.find_tool("git"), str(pinned))
        with patch.object(host_tools, "pinned_tool", return_value=None), \
                patch.object(host_tools, "trusted_file", side_effect=lambda path, **kw: path if path == Path("/usr/bin/git") else None):
            self.assertEqual(host_tools.find_tool("git"), "/usr/bin/git")
        # The sandbox's own mountinfo: /run is the account's, the pin is a read-only bind.
        mountinfo = ("4253 4078 0:1439 / /run rw,nosuid,nodev,relatime - tmpfs tmpfs rw,uid=1000\n"
                     "4390 4253 252:0 /usr/bin/git /run/seeddesk-native-git ro,nosuid,nodev,relatime master:1 - ext4 /dev/root rw\n")
        self.assertTrue(host_tools.read_only_mount_point(pinned, mountinfo))
        self.assertFalse(host_tools.read_only_mount_point(pinned, mountinfo.replace(" ro,nosuid", " rw,nosuid")))
        self.assertFalse(host_tools.read_only_mount_point(pinned, mountinfo.splitlines()[0]))
        # A later writable mount over the pin replaces it.
        self.assertFalse(host_tools.read_only_mount_point(
            pinned, mountinfo + "4400 4253 0:9 / /run/seeddesk-native-git rw,relatime - tmpfs tmpfs rw\n"))
        code, variables = host_tools.FIRMWARE_PAIRS[1]
        with patch.object(host_tools, "trusted_file", side_effect=lambda path: path if str(path) in (code, variables) else None):
            self.assertEqual(host_tools.find_firmware(), (Path(code), Path(variables)))
        with patch.object(host_tools, "trusted_file", return_value=None):
            with self.assertRaises(RuntimeError):
                host_tools.find_firmware()

    def test_trusted_file_checks_metadata_modes_and_namespace_ownership(self):
        import host_tools
        tool = Path("/usr/bin/tool")
        initial, sandbox = "0 0 4294967295\n", "1000 1000 1\n"
        cases = (
            (0, 0, 0o755, 0o755, True, initial, 65534, True),
            (65534, 65534, 0o755, 0o755, True, sandbox, 65534, True),
            (4242, 4242, 0o755, 0o755, True, sandbox, 4242, True),
            (0, 0, 0o775, 0o755, True, initial, 65534, False),
            (1000, 0, 0o755, 0o755, True, initial, 65534, False),
            (0, 0, 0o755, 0o777, True, initial, 65534, False),
            (65534, 0, 0o755, 0o755, True, initial, 65534, False),
            (0, 65534, 0o755, 0o755, True, initial, 65534, False),
            (65534, 65534, 0o755, 0o755, True, "65534 65534 1\n", 65534, False),
            (1000, 65534, 0o755, 0o755, True, sandbox, 65534, False),
            (65534, 1000, 0o755, 0o755, True, sandbox, 65534, False),
            (65534, 65534, 0o755, 0o755, True, None, 65534, False),
            (65534, 65534, 0o775, 0o755, True, sandbox, 65534, False),
            (65534, 65534, 0o755, 0o775, True, sandbox, 65534, False),
            (65534, 65534, 0o755, 0o755, False, sandbox, 65534, False),
        )
        for f_uid, p_uid, f_mode, p_mode, executable, mapping, overflow, expected in cases:
            with self.subTest(f_uid=f_uid, p_uid=p_uid, f_mode=oct(f_mode), p_mode=oct(p_mode),
                              executable=executable, mapping=mapping, overflow=overflow):
                def info(path):
                    return SimpleNamespace(st_mode=(stat.S_IFREG | f_mode) if path == tool else (stat.S_IFDIR | p_mode),
                                           st_uid=f_uid if path == tool else p_uid)
                def kernel_text(path, *args, **kwargs):
                    if str(path) == "/proc/sys/kernel/overflowuid":
                        return str(overflow)
                    if str(path) == "/proc/self/uid_map" and mapping is not None:
                        return mapping
                    raise OSError("mapping unavailable")
                with host_trusted_file_env(tool, info, read_text=kernel_text, access=executable):
                    self.assertEqual(host_tools.trusted_file(tool, executable=True), tool if expected else None)

    def test_uefi_overlay_copies_template_without_changing_it(self):
        import host_tools
        root = self.temp_dir()
        template = root / "sealed-vars.fd"
        atomic_file.write_bytes(template, b"sealed")
        output = root / "overlay-vars.fd"
        with patch.object(host_tools, "find_firmware", return_value=(root / "code.fd", root / "stock.fd")):
            command = fresh_install.uefi_drives(output, template=template)
        self.assertEqual(output.read_bytes(), b"sealed")
        self.assertEqual(output.stat().st_mode & 0o7777, 0o600)
        atomic_file.write_bytes(output, b"changed")
        self.assertEqual(template.read_bytes(), b"sealed")
        self.assertIn("readonly=on", command[1])


class PacmanFootprintTests(FootprintTestCase):
    default_profile = "arch"

    def seat_snapshots(self):
        before, after = self.snapshot("before-dependencies"), self.snapshot("after-uninstall-reboot")
        group = {"gid": 962, "members": []}
        after["groups"]["seat"] = group
        after["stock_group_origins"] = {"seat": {"source": footprint.STOCK_SYSUSERS_GROUPS["arch"]["seat"], "group": group}}
        for path, row in (("/etc/group", "seat:x:962:\n"), ("/etc/gshadow", "seat:!*::\n")):
            before["files"][path] = file_record(stock_group_content={"seat": {"sha256": "neutral", "rows": []}})
            after["files"][path] = file_record(sha256="new", stock_group_content={"seat": {"sha256": "neutral", "rows": [row]}})
        return before, after

    def test_baloo_content_policy_and_bounded_config_evidence(self):
        path, sample = Path("/home/seedtest/.local/share/baloo/index"), self.temp_dir() / "sample"
        atomic_file.write_bytes(sample, b"fixture")
        info = sample.stat()
        for profile, expected_calls in (("arch", 0), ("mint", 1)):
            collector = footprint_collect.Collector(backend="pacman", profile=profile)
            with patch.object(collector, "digest", return_value="hashed") as digest:
                collector.record(path, info, cgroup=False)
            record = collector.files[str(path)]
            self.assertEqual((digest.call_count, record["uid"], record["gid"], record["size"], record.get("content_policy")),
                             (expected_calls, info.st_uid, info.st_gid, 7, "metadata-only" if profile == "arch" else None))
        collector = footprint_collect.Collector(backend="pacman", profile="arch")
        with patch.object(collector, "digest", return_value="hashed") as digest:
            collector.record(path.with_name("index-lock"), info, cgroup=False)
        self.assertEqual(digest.call_count, 1)
        sample.unlink()
        sample.symlink_to("elsewhere")
        with patch.object(footprint_collect.os, "readlink", return_value="elsewhere"):
            collector.record(path, sample.lstat(), cgroup=False)
        self.assertEqual((collector.files[str(path)]["type"], collector.files[str(path)]["sha256"]),
                         ("symlink", hashlib.sha256(b"elsewhere").hexdigest()))
        cfg = self.temp_dir() / "config"
        atomic_file.write_bytes(cfg, b"[fixture]\nkey=1\n")
        c = footprint_collect.Collector()
        self.assertEqual(c.bounded_file(cfg, cfg.stat(), 64), "[fixture]\nkey=1\n")
        with self.assertRaisesRegex(ValueError, "bound"):
            c.bounded_file(cfg, cfg.stat(), 4)
        with patch.dict(footprint.BOUNDED_FILE_EVIDENCE, {"mint": {str(cfg): 4}}):
            c.walk(cfg)
        self.assertTrue("bound" in c.files[str(cfg)]["error"] and c.errors)
        before = cfg.stat()
        atomic_file.write_bytes(cfg, b"changed")
        with self.assertRaises(footprint_collect.FileChanged):
            c.bounded_file(cfg, before, 64)
        cfg.unlink()
        cfg.symlink_to("missing")
        with self.assertRaises(OSError):
            c.bounded_file(cfg, before, 64)

    def test_stock_seat_group_origin_rows_backups_and_hashes(self):
        self.assertPasses(*self.seat_snapshots())
        for change in (
            lambda d: d["stock_group_origins"].clear(),
            lambda d: d["groups"]["seat"].update(members=["seedtest"]),
            lambda d: d["groups"].update(other={"gid": 963, "members": []}),
            lambda d: d["packages"].update(seatd={"version": "0.9.3-1", "state": "installed"}),
            lambda d: d["files"]["/etc/group"]["stock_group_content"]["seat"].update(sha256="foreign"),
            lambda d: d["files"]["/etc/gshadow"]["stock_group_content"]["seat"].update(rows=["seat:!::\n"]),
        ):
            before, after = self.seat_snapshots()
            change(after)
            self.assertFails(before, after)
        before, after = self.seat_snapshots()
        before["files"]["/etc/group-"] = file_record(stock_group_content={"seat": {"sha256": "stale-backup", "rows": []}})
        after["files"]["/etc/group-"] = file_record(sha256="backup", stock_group_content={"seat": {
            "sha256": "membership", "without_test_membership_sha256": "neutral", "rows": ["seat:x:962:\n"]}})
        self.assertPasses(before, after)
        after["files"]["/etc/group-"]["stock_group_content"]["seat"]["without_test_membership_sha256"] = "foreign"
        self.assertFails(before, after)
        ob, oa = self.snapshot("before-dependencies"), self.snapshot("after-dependencies")
        rule = footprint.STOCK_SYSUSERS_GROUPS["arch"]["seat"]
        oa["files"][rule["path"]] = file_record(sha256=rule["sha256"])
        oa["package_owners"][rule["path"]] = {"package": "seatd", "version": "0.9.3-1"}
        oa["groups"]["seat"] = {"gid": 962, "members": []}
        collector = footprint_collect.Collector(ob, "pacman", "arch")
        self.assertEqual(collector.stock_group_origins(oa)["seat"]["group"], oa["groups"]["seat"])
        oa["files"][rule["path"]]["sha256"] = "foreign"
        self.assertEqual(collector.stock_group_origins(oa), {})
        oa["files"][rule["path"]]["sha256"] = rule["sha256"]
        ob["groups"]["seat"] = oa["groups"]["seat"]
        self.assertEqual(footprint_collect.Collector(ob, "pacman", "arch").stock_group_origins(oa), {})
        gpath, original = self.temp_dir() / "group", b"root:x:0:\nother:x:1000:seedtest\n"
        atomic_file.write_bytes(gpath, original + b"seat:x:962:\n")
        self.patch_object(footprint, "GROUP_DATABASES", (str(gpath),))
        self.patch_object(footprint, "ACCOUNT_DATABASES", (str(gpath),))
        hc = footprint_collect.Collector(backend="pacman", profile="arch")
        hc.walk(gpath)
        self.assertEqual(hc.files[str(gpath)]["stock_group_content"]["seat"],
                         {"sha256": hashlib.sha256(original).hexdigest(), "rows": ["seat:x:962:\n"]})

    def test_pacman_parsing_ownership_and_snapshot(self):
        packages = footprint_collect.parse_pacman_packages("systemd 257.8-2\nfixture 2:1.0-1\n")
        self.assertEqual(packages["fixture"], {"version": "2:1.0-1", "state": "installed"})
        index = footprint_collect.parse_pacman_file_list("systemd /usr/\nfixture /usr/\nfixture /usr/bin/fixture\n", packages)
        self.assertEqual((index["/usr"], index["/usr/bin/fixture"]), (["fixture", "systemd"], ["fixture"]))
        self.assertNotIn("/etc/unowned", index)
        self.assertEqual(footprint_collect.parse_pacman_file_list("", {"base": {"version": "3-3"}}), {})
        for text in ("bad\n", "fixture 1\nfixture 1\n"):
            with self.assertRaises(ValueError):
                footprint_collect.parse_pacman_packages(text)
        for output in ("unknown /usr/\n", "fixture relative\n", "fixture /usr/\nfixture /usr/\n"):
            with self.assertRaises(ValueError):
                footprint_collect.parse_pacman_file_list(output, packages)
        collector, commands = footprint_collect.Collector(backend="pacman", profile="arch"), []
        def command(*args):
            commands.append(args)
            return {("pacman", "--color", "never", "-Q"): "fixture 1.0-1\n", ("pacman", "--color", "never", "-Ql"): "fixture /usr/\n"}.get(args, "")
        with collector_snapshot_env(collector, command=command, extra=(patch.object(collector, "pacman_orphans", return_value={}),)):
            captures = [collector.snapshot(label) for label in ("before-dependencies", *footprint.UNINSTALL_LABELS)]
        for data in captures:
            self.assertTrue(data["complete"], data["errors"])
            self.assertEqual(data["autoremove_hints_kept"], {})
        self.assertEqual((data["packages"], data["autoremove_candidates"]),
                         ({"fixture": {"version": "1.0-1", "state": "installed"}}, {}))
        self.assertFalse(any(args[0] in ("apt-get", "apt-mark", "dpkg-query") for args in commands))
        self.assertNotIn("apt_auto", data)
        self.assertIn("/var/cache/pacman", data["coverage"]["roots"])
        with self.assertRaises(ValueError):
            footprint_collect.Collector(data)
        with self.assertRaises(ValueError):
            footprint.compare(snapshot("mint"), data)
        oc = footprint_collect.Collector(backend="pacman", profile="arch")
        oc.files = {"/usr/bin/fixture": file_record(), **{f"/home/seedtest/unowned-{n}": file_record() for n in range(1000)}}
        with patch.object(footprint_collect.subprocess, "run", return_value=SimpleNamespace(
                returncode=0, stdout="fixture /usr/bin/fixture\n", stderr="")) as call:
            owners = oc.pacman_owners({"fixture": {"version": "1"}})
        self.assertEqual((call.call_count, call.call_args.args[0], owners["/usr/bin/fixture"]),
                         (1, ("pacman", "--color", "never", "-Ql"), {"package": "fixture", "version": "1"}))
        self.assertNotIn("/home/seedtest/unowned-999", owners)
        self.assertIn("/home/seedtest/unowned-999", oc.files)
        with patch.object(footprint_collect.subprocess, "run", return_value=SimpleNamespace(returncode=1, stdout="", stderr="error: broken\n")), \
                self.assertRaises(RuntimeError):
            oc.pacman_owners({"fixture": {"version": "1"}})

    def test_unowned_files_empty_payload_dirs_and_arch_classification(self):
        before, after = self.snapshot("before-dependencies"), self.snapshot("after-uninstall")
        paths = ("/home/seedtest/SeedDesk/target/fixture", "/home/seedtest/.rustup/toolchains/fixture/bin/rustc",
                 "/etc/unowned-fixture", "/home/seedtest/unknown-content")
        after["files"] = {path: file_record() for path in paths}
        collector = footprint_collect.Collector(backend="pacman", profile="arch")
        collector.files = after["files"]
        with patch.object(collector, "command", return_value=""):
            after["package_owners"] = collector.pacman_owners({})
        self.assertUnexpectedKeys(before, after, set(paths[2:]))
        after["package_owners"][paths[0]] = {"package": "foreign", "version": "1"}
        self.assertIn(("package_owners", paths[0]), {(e["section"], e["key"]) for e in self.result(before, after)["unexpected"]})
        for label in footprint.UNINSTALL_LABELS:
            for path in ("/usr/lib/seeddesk", "/usr/share/seeddesk",
                         "/usr/lib/systemd/system/seeddesk.service.d",
                         "/usr/lib/systemd/system/sockets.target.d",
                         "/usr/lib/systemd/system/sysinit.target.d"):
                with self.subTest(label=label, path=path):
                    b, a = self.snapshot("before-dependencies"), self.snapshot(label)
                    a["files"][path] = dir_record()
                    self.assertEqual([e["key"] for e in self.assertFails(b, a)["unexpected"]], [path])
                    a["files"].clear()
                    self.assertPasses(b, a)
        cb, ca = self.snapshot("before-dependencies"), self.snapshot("after-control-reboot")
        cb["users"]["seedtest"] = ca["users"]["seedtest"] = {"uid": 1000, "gid": 1000}
        rc = "/home/seedtest/.config/plasmashellrc"
        cb["files"][rc] = file_record(uid=1000, gid=1000, mode="0600")
        ca["files"][rc] = file_record(uid=1000, gid=1000, mode="0600", sha256="new")
        ca["packages"]["unexpected"] = {"version": "1", "state": "installed"}
        ca["files"]["/etc/pam.d/sddm"] = ca["files"]["/home/seedtest/.config/seeddesk"] = file_record()
        ca["system_units"]["seeddesk.service"] = {"state": "enabled", "preset": "enabled"}
        res = self.assertUnexpectedKeys(cb, ca, {"unexpected", "/etc/pam.d/sddm", "/home/seedtest/.config/seeddesk", "seeddesk.service"})
        self.assertEqual([e["key"] for e in res["expected"]], [rc])
        ca["files"][rc]["mode"] = "0644"
        self.assertIn(rc, self.unexpected_keys(cb, ca))

    def test_pacman_ownership_includes_owned_directories_and_local_db_only(self):
        collector = footprint_collect.Collector(backend="pacman", profile="arch")
        snap = self.snapshot("running")
        snap["packages"] = {
            "base": {"version": "1-1", "state": "installed"},
            "cups": {"version": "2:2.4.19-1", "state": "installed"},
        }
        collector.files = {
            "/etc": dir_record(),
            "/etc/cups": dir_record(),
            "/etc/cups/ppd": dir_record(),
            "/usr/bin/cupsd": file_record(),
            "/var/lib/pacman/local/cups-2:2.4.19-1": dir_record(),
            "/var/lib/pacman/local/cups-2:2.4.19-1/desc": file_record(),
            "/var/lib/pacman/local/cups-2:2.4.19-1/files": file_record(),
            "/var/lib/pacman/local/cups-2:2.4.19-1/mtree": file_record(),
            "/var/lib/pacman/local/cups-2:2.4.19-1/install": file_record(),
            "/var/lib/pacman/local/cups-2:2.4.19-1/rogue": file_record(),
            "/var/lib/pacman/local/base-1-1/desc": file_record(),
        }
        ql = "base /etc/\ncups /etc/\ncups /etc/cups/\ncups /etc/cups/ppd/\ncups /usr/bin/cupsd\n"
        with patch.object(collector, "command", return_value=ql):
            collector.pacman_owners(snap["packages"])
        owned = collector.packages.ownership(collector, snap, ["cups"])
        self.assertEqual(owned["packages"], ["cups"])
        expected_paths = {
            "/etc/cups", "/etc/cups/ppd", "/usr/bin/cupsd",
            "/var/lib/pacman/local/cups-2:2.4.19-1",
            "/var/lib/pacman/local/cups-2:2.4.19-1/desc",
            "/var/lib/pacman/local/cups-2:2.4.19-1/files",
            "/var/lib/pacman/local/cups-2:2.4.19-1/mtree",
            "/var/lib/pacman/local/cups-2:2.4.19-1/install",
        }
        self.assertEqual(set(owned["owners"]), expected_paths)
        self.assertNotIn("/etc", owned["owners"])
        self.assertNotIn("/var/lib/pacman/local/cups-2:2.4.19-1/rogue", owned["owners"])
        self.assertNotIn("/var/lib/pacman/local/base-1-1/desc", owned["owners"])

    def test_dependency_sysusers_origins_install_and_uninstall(self):
        parsed = footprint_collect.parse_sysusers_config(
            '# comment\nu cups 209 "cups helper user"\nm cups lp\ng rdma\nm root wheel\nm seedtest wheel\n'
        )
        self.assertEqual(parsed["users"], {"cups"})
        self.assertEqual(parsed["groups"], {"cups", "rdma"})
        self.assertEqual(parsed["memberships"], [("cups", "lp")])

        before = self.snapshot("before-dependencies")
        before["users"]["seedtest"] = {"uid": 1000, "gid": 1000, "description": "", "home": "/home/seedtest", "shell": "/bin/bash"}
        before["groups"].update({
            "audio": {"gid": 995, "members": []},
            "lp": {"gid": 989, "members": []},
        })
        passwd_before = b"root:x:0:0:root:/root:/bin/bash\nseedtest:x:1000:1000::/home/seedtest:/bin/bash\n"
        shadow_before = b"root:!:20000:0:99999:7:::\nseedtest:!:20000:0:99999:7:::\n"
        group_before = b"root:x:0:root\naudio:x:995:\nlp:x:989:\n"
        gshadow_before = b"root:!*::root\naudio:!*::\nlp:!*::\n"
        for path, data in (("/etc/passwd", passwd_before), ("/etc/shadow", shadow_before),
                           ("/etc/group", group_before), ("/etc/group-", group_before),
                           ("/etc/gshadow", gshadow_before), ("/etc/gshadow-", gshadow_before)):
            digest = hashlib.sha256(data).hexdigest()
            before["files"][path] = file_record(size=len(data), sha256=digest, without_coredump_sha256=digest)

        cups_conf = 'u cups 209 "cups helper user"\nm cups lp\n'
        rdma_conf = "g rdma\n"
        cups_sha = hashlib.sha256(cups_conf.encode()).hexdigest()
        rdma_sha = hashlib.sha256(rdma_conf.encode()).hexdigest()

        after_deps = copy.deepcopy(before)
        after_deps["label"] = "after-dependencies"
        after_deps["packages"].update({
            "cups": {"version": "2:2.4.19-1", "state": "installed"},
            "rdma-core": {"version": "65.0-1", "state": "installed"},
        })
        after_deps["files"]["/usr/lib/sysusers.d/cups.conf"] = file_record(size=len(cups_conf), sha256=cups_sha)
        after_deps["files"]["/usr/lib/sysusers.d/rdma.conf"] = file_record(size=len(rdma_conf), sha256=rdma_sha)
        after_deps["package_owners"]["/usr/lib/sysusers.d/cups.conf"] = {"package": "cups", "version": "2:2.4.19-1"}
        after_deps["package_owners"]["/usr/lib/sysusers.d/rdma.conf"] = {"package": "rdma-core", "version": "65.0-1"}
        after_deps["installation_provenance"] = {"packages": ["cups", "rdma-core"], "owners": dict(after_deps["package_owners"])}
        after_deps["users"]["cups"] = {"uid": 209, "gid": 209, "description": "cups helper user", "home": "/", "shell": "/usr/bin/nologin"}
        after_deps["groups"]["cups"] = {"gid": 209, "members": []}
        after_deps["groups"]["rdma"] = {"gid": 961, "members": []}
        after_deps["groups"]["lp"] = {"gid": 989, "members": ["cups"]}
        collector = footprint_collect.Collector(before, backend="pacman", profile="arch")
        texts = {"/usr/lib/sysusers.d/cups.conf": cups_conf, "/usr/lib/sysusers.d/rdma.conf": rdma_conf}
        with patch.object(collector, "verified_text", side_effect=lambda p, limit=65536: texts[p]):
            origins = collector.stock_sysusers_origins(after_deps)
        self.assertEqual(set(origins["users"]), {"cups"})
        self.assertEqual(set(origins["groups"]), {"cups", "rdma"})
        self.assertEqual(set(origins["memberships"]["lp"]), {"cups"})

        running = copy.deepcopy(after_deps)
        running["label"] = "running"
        running["groups"]["audio"] = {"gid": 995, "members": ["seedtest"]}
        running["pacman_dependencies"] = {"cups": True, "rdma-core": True}
        running["installation_provenance"].update({
            "controller": {"schema": 1, "entries": []}, "unavailable": None, "user": [],
            "group_declaration": {"schema": 1, "groups": ["audio"], "record": "/var/lib/seeddesk/groups.json"},
            "group_records": [{"user": "seedtest", "uid": 1000, "group": "audio", "gid": 995, "state": "complete", "boot_id": "b"}],
        })
        passwd_after = passwd_before + b"cups:x:209:209:cups helper user:/:/usr/bin/nologin\n"
        shadow_after = shadow_before + b"cups:!*:20803::::::\n"
        group_inst = b"root:x:0:root\naudio:x:995:seedtest\nlp:x:989:cups\ncups:x:209:\nrdma:x:961:\n"
        gshadow_inst = b"root:!*::root\naudio:!*::seedtest\nlp:!*::cups\ncups:!*::\nrdma:!*::\n"
        running_texts = {
            "/etc/passwd": passwd_after.decode(), "/etc/shadow": shadow_after.decode(),
            "/etc/group": group_inst.decode(), "/etc/group-": group_inst.decode(),
            "/etc/gshadow": gshadow_inst.decode(), "/etc/gshadow-": gshadow_inst.decode(),
        }
        for path, text in running_texts.items():
            raw = text.encode()
            running["files"][path] = file_record(size=len(raw), sha256=hashlib.sha256(raw).hexdigest())
        running["stock_sysusers_origins"] = origins
        hash_collector = footprint_collect.Collector(backend="pacman", profile="arch")
        hash_collector.files = running["files"]
        with patch.object(hash_collector, "verified_text", side_effect=lambda p, limit=65536: running_texts[p]):
            running["sysusers_database_hashes"] = hash_collector.sysusers_database_hashes(origins)
        res = footprint.classify_install(before, running)
        self.assertEqual(res["verdict"], "passed", res["unexpected"])

        uninst = copy.deepcopy(before)
        uninst["label"] = "after-uninstall-reboot"
        uninst["users"]["cups"] = after_deps["users"]["cups"]
        uninst["groups"]["cups"] = after_deps["groups"]["cups"]
        uninst["groups"]["rdma"] = after_deps["groups"]["rdma"]
        uninst["groups"]["lp"] = after_deps["groups"]["lp"]
        group_uninst = b"root:x:0:root\naudio:x:995:\nlp:x:989:cups\ncups:x:209:\nrdma:x:961:\n"
        gshadow_uninst = b"root:!*::root\naudio:!*::\nlp:!*::cups\ncups:!*::\nrdma:!*::\n"
        uninst_texts = {
            "/etc/passwd": passwd_after.decode(), "/etc/shadow": shadow_after.decode(),
            "/etc/group": group_uninst.decode(), "/etc/group-": group_inst.decode(),
            "/etc/gshadow": gshadow_uninst.decode(), "/etc/gshadow-": gshadow_inst.decode(),
        }
        for path, text in uninst_texts.items():
            raw = text.encode()
            uninst["files"][path] = file_record(size=len(raw), sha256=hashlib.sha256(raw).hexdigest())
        uninst["stock_sysusers_origins"] = origins
        hash_collector.files = uninst["files"]
        with patch.object(hash_collector, "verified_text", side_effect=lambda p, limit=65536: uninst_texts[p]):
            uninst["sysusers_database_hashes"] = hash_collector.sysusers_database_hashes(origins)
        self.assertPasses(before, uninst)

        tampered = copy.deepcopy(uninst)
        tampered["sysusers_database_hashes"]["/etc/passwd"]["without_sysusers_sha256"] = "tampered"
        self.assertIn("/etc/passwd", self.unexpected_keys(before, tampered))
        still_member = copy.deepcopy(uninst)
        still_member["sysusers_database_hashes"]["/etc/group"] = dict(running["sysusers_database_hashes"]["/etc/group"])
        self.assertIn("/etc/group", self.unexpected_keys(before, still_member))
        still_pkg = copy.deepcopy(uninst)
        still_pkg["packages"]["cups"] = {"version": "2:2.4.19-1", "state": "installed"}
        self.assertIn("cups", self.unexpected_keys(before, still_pkg))

    def test_arch_install_hooks_quota_gvfs_plasma_and_login_mask(self):
        before = self.snapshot("before-dependencies")
        before["users"]["seedtest"] = {"uid": 1000, "gid": 1000, "description": "", "home": "/home/seedtest", "shell": "/bin/bash"}
        before["sysctl"].update({
            "fs.quota.allocated_dquots": {"value": "4"},
            "fs.quota.free_dquots": {"value": "1"},
            "net.ipv4.tcp_mem": {"value": "93681\t124911\t187362"},
            "net.ipv4.udp_mem": {"value": "187365\t249822\t374730"},
        })
        for path, mode, uid, gid in (
            ("/usr/lib/gio/modules/giomodule.cache", "0644", 0, 0),
            ("/usr/share/glib-2.0/schemas/gschemas.compiled", "0644", 0, 0),
            ("/usr/lib/udev/hwdb.bin", "0444", 0, 0),
            ("/boot/initramfs-linux.img", "0755", 0, 0),
            ("/usr/lib/qt6/plugins/kf6/kded/bluedevil.so", "0755", 0, 0),
            ("/home/seedtest/.config/gtk-3.0/gtk.css", "0644", 1000, 1000),
            ("/home/seedtest/.config/gtk-4.0/gtk.css", "0644", 1000, 1000),
            ("/home/seedtest/.config/kglobalshortcutsrc", "0600", 1000, 1000),
            ("/home/seedtest/.local/state/kglobalshortcutsstaterc", "0600", 1000, 1000),
            ("/home/seedtest/.local/state/kickerstaterc", "0600", 1000, 1000),
            ("/home/seedtest/.cache/ksycoca6_en_NYUWv7jDzDzKc261uTUuj4lJZbI=", "0644", 1000, 1000),
        ):
            before["files"][path] = file_record(mode=mode, uid=uid, gid=gid, sha256="old")

        running = copy.deepcopy(before)
        running["label"] = "running"
        running["packages"]["dep"] = {"version": "1-1", "state": "installed"}
        running["pacman_dependencies"]["dep"] = True
        owned_inputs = [
            "/usr/share/fontconfig/conf.default/57-dejavu-sans.conf",
            "/usr/lib/gio/modules/libgvfsdbus.so",
            "/usr/share/glib-2.0/schemas/org.gnome.system.gvfs.enums.xml",
            "/usr/lib/udev/hwdb.d/20-gphoto.hwdb",
            "/usr/lib/modprobe.d/mlx4.conf",
        ]
        owners = {path: {"package": "dep", "version": "1-1"} for path in owned_inputs}
        for path in owned_inputs:
            running["files"][path] = file_record(sha256="input")
            running["package_owners"][path] = owners[path]
        running["files"]["/etc/fonts/conf.d/57-dejavu-sans.conf"] = {
            "type": "symlink", "mode": "0777", "uid": 0, "gid": 0, "size": 54,
            "target": "/usr/share/fontconfig/conf.default/57-dejavu-sans.conf", "sha256": "link",
        }
        for path in ("/usr/lib/gio/modules/giomodule.cache", "/usr/share/glib-2.0/schemas/gschemas.compiled",
                     "/usr/lib/udev/hwdb.bin", "/boot/initramfs-linux.img",
                     "/home/seedtest/.config/gtk-3.0/gtk.css", "/home/seedtest/.config/gtk-4.0/gtk.css",
                     "/home/seedtest/.config/kglobalshortcutsrc", "/home/seedtest/.local/state/kglobalshortcutsstaterc",
                     "/home/seedtest/.local/state/kickerstaterc",
                     "/home/seedtest/.cache/ksycoca6_en_NYUWv7jDzDzKc261uTUuj4lJZbI="):
            running["files"][path]["sha256"] = "new"
        running["files"][footprint.BLUEDEVIL_CONFIG] = file_record(uid=1000, gid=1000, mode="0600", size=28, sha256="bt")
        running["sysctl"]["fs.quota.free_dquots"] = {"value": "0"}
        running["installation_provenance"] = {
            "packages": ["dep"], "owners": owners, "controller": {"schema": 1, "entries": []},
            "unavailable": None, "user": [],
        }
        res = footprint.classify_install(before, running)
        self.assertEqual(res["verdict"], "passed", res["unexpected"])

        no_inputs = copy.deepcopy(running)
        no_inputs["installation_provenance"]["owners"] = {}
        no_inputs["sysctl"]["fs.quota.free_dquots"] = {"value": "5"}
        bad_keys = {row["key"] for row in footprint.classify_install(before, no_inputs)["unexpected"]}
        self.assertTrue({
            "/etc/fonts/conf.d/57-dejavu-sans.conf", "/usr/lib/gio/modules/giomodule.cache",
            "/usr/share/glib-2.0/schemas/gschemas.compiled", "/usr/lib/udev/hwdb.bin",
            "/boot/initramfs-linux.img", "fs.quota.free_dquots",
        } <= bad_keys)

        uninst = copy.deepcopy(before)
        uninst["label"] = "after-uninstall"
        uninst["system_units"]["seeddesk-login@.service"] = {"state": "masked-runtime", "preset": "disabled"}
        uninst["runtime_user_units"]["gvfs-daemon.service"] = {"load": "not-found", "active": "active", "sub": "running"}
        uninst["runtime_user_units"]["run-user-1000-gvfs.mount"] = {"load": "loaded", "active": "active", "sub": "mounted"}
        uninst["runtime_system_units"]["run-user-1000-gvfs.mount"] = {"load": "loaded", "active": "active", "sub": "mounted"}
        uninst["files"]["/home/seedtest/.local/share/flatpak"] = dir_record(uid=1000, gid=1000, mode="0755")
        uninst["files"]["/home/seedtest/.local/share/flatpak/db"] = dir_record(uid=1000, gid=1000, mode="0755")
        self.assertPasses(before, uninst)

        for mutate, expected_key in (
            (lambda s: s.update(label="after-uninstall-reboot"), "seeddesk-login@.service"),
            (lambda s: s["system_units"].update({"seeddesk-login@.service": {"state": "masked", "preset": "disabled"}}),
             "seeddesk-login@.service"),
            (lambda s: s["files"].update({"/home/seedtest/.local/share/flatpak/db/camera": file_record(uid=1000, gid=1000)}),
             "/home/seedtest/.local/share/flatpak/db"),
            (lambda s: s["runtime_user_units"].update({"run-user-999-gvfs.mount": {"load": "loaded", "active": "active", "sub": "mounted"}}),
             "run-user-999-gvfs.mount"),
        ):
            bad = copy.deepcopy(uninst)
            mutate(bad)
            self.assertIn(expected_key, self.unexpected_keys(before, bad))

        # Reboot: Arch inherits boot-network-rounding for 1-page udp_mem rounding.
        reboot = copy.deepcopy(before)
        reboot["label"] = "after-uninstall-reboot"
        reboot["boot_id"] = "22222222-2222-2222-2222-222222222222"
        reboot["sysctl"]["net.ipv4.udp_mem"] = {"value": "187365\t249823\t374730"}
        self.assertPasses(before, reboot)


class RuntimeProbeTests(FreshInstallTestCase):
    def test_startup_wait_requires_an_observation_before_reading_live_broker_output(self):
        guest = Mock()
        guest.output.side_effect = ["ActiveState=inactive", "tty9", "ActiveState=inactive", "tty9"]
        controller = {"path": "/controller", "uid": 1000, "account_controller": True}
        with patch.object(fresh_install, "installed_probe_controller", return_value=controller), \
                patch.object(fresh_install, "observe_desktop", side_effect=["control socket is unavailable", "{}"]), \
                patch.object(fresh_install, "seeddesk_journal", return_value='{"event":"desktop_generation_activated"}') as journal:
            self.assertIn("control socket is unavailable", fresh_install.seeddesk_readiness(guest, "tty9"))
            journal.assert_not_called()
            self.assertEqual(fresh_install.seeddesk_readiness(guest, "tty9"), "SeedDesk observes no display")
            journal.assert_called_once_with(guest)

    def test_full_output_events_require_this_session_and_a_complete_structured_line(self):
        valid = {"fields": {"event": "session_authentication_prompt", "style": "masked"},
                 "span": {"run_id": "current"}}
        rows = ["partial", json.dumps(dict(valid, span={"run_id": "previous"})),
                json.dumps({"fields": valid["fields"]}), json.dumps(dict(valid, fields={"event": "other"})),
                json.dumps(valid), json.dumps(dict(valid, span=None, spans=[{"run_id": "current"}]))]
        self.assertEqual(runtime_probe.event_lines("\n".join(rows).encode(), "current", desktop_checks.JOURNAL_EVENTS),
                         rows[-2:])

    def test_session_event_reader_pins_live_broker_image_run_and_regular_stderr(self):
        root = self.temp_dir()
        image, log = root / "image", root / "log"
        row = json.dumps({"fields": {"event": "session_authentication_answered", "outcome": "accepted"},
                          "spans": [{"run_id": "current"}]})
        write_tree(root, {"image": b"broker", "log": row + "\n"})
        proc = root / "proc"
        uid_status = "Uid:\t" + "\t".join([str(os.getuid())] * 4) + "\n"
        process = make_proc_entry(
            proc, 42, comm="broker", state="0", ppid=0, start_ticks=123,
            cmdline=b"broker\0", environ=b"SEEDDESK_RUN_ID=current\0", status=uid_status,
            exe_target=image, fd_links={"1": "/dev/null", "2": log},
        )
        make_proc_entry(
            proc, 43, comm="broker", state="0", ppid=0, start_ticks=124,
            cmdline=b"broker\0", environ=b"SEEDDESK_RUN_ID=current\0", exe_target=image,
        )
        controller = {"path": "/controller", "uid": os.getuid(), "account_controller": True}
        peer = Mock()
        peer.getsockopt.return_value = struct.pack("3i", 42, os.getuid(), os.getgid())
        with runtime_locations_env(
            {"BROKER_PATH": str(image), "GENERATION_CONTROL_PATH": "/fixture/control.sock"},
            uid=None,
            extra=(
                patch.object(runtime_probe, "discover", return_value=controller),
                patch.object(runtime_probe.subprocess, "check_output", return_value='{"session_id":"current"}'),
                patch.object(runtime_probe.os, "geteuid", return_value=0),
                patch.object(runtime_probe.socket, "socket"),
            ),
        ):
            observe = runtime_probe.subprocess.check_output
            runtime_probe.socket.socket.return_value.__enter__.return_value = peer
            result = runtime_probe.session_events(desktop_checks.JOURNAL_EVENTS, proc=proc)
            observe.assert_called_once_with(["runuser", "--user", "seedtest", "--", "/controller", "observe-desktop"],
                                            text=True)
            self.assertEqual(result["events"], [row])
            self.assertEqual(result["source"]["start_ticks"], "123")
            self.assertEqual(result["source"]["pid"], 42)
            self.assertEqual(result["source"]["descriptor"], 2)
            self.assertEqual(result["source"]["target"], str(log))
            peer.connect.assert_called_once_with("/fixture/control.sock")
            peer.getsockopt.assert_called_once_with(runtime_probe.socket.SOL_SOCKET,
                                                    runtime_probe.socket.SO_PEERCRED, 12)
            atomic_file.write_bytes(process / "environ", b"SEEDDESK_RUN_ID=previous\0")
            with self.assertRaisesRegex(ValueError, "broker does not match"):
                runtime_probe.session_events(desktop_checks.JOURNAL_EVENTS, proc=proc)
            atomic_file.write_bytes(process / "environ", b"SEEDDESK_RUN_ID=current\0")
            atomic_file.write_text(process / "status", "Uid:\t1001\t1002\t1001\t1002\n")
            with self.assertRaisesRegex(ValueError, "broker does not match"):
                runtime_probe.session_events(desktop_checks.JOURNAL_EVENTS, proc=proc)
            atomic_file.write_text(process / "status", uid_status)
            (process / "fd/2").unlink()
            fifo = root / "fifo"
            os.mkfifo(fifo)
            (process / "fd/2").symlink_to(fifo)
            result = runtime_probe.session_events(desktop_checks.JOURNAL_EVENTS, proc=proc)
            self.assertEqual(result["events"], [])
            self.assertEqual(result["reason"], "stderr is not a regular file")
            self.assertEqual(result["source"]["target"], str(fifo))
            self.assertEqual(result["source"]["file_type"], stat.S_IFIFO)

    def test_controller_discovery_and_safety(self):
        source = Path("/fixture/SeedDesk/scripts/seeddesk_locations.py")
        candidate = Path("/nss/home/runtime/artifact/seeddeskctl")
        with runtime_locations_env(
            candidate,
            is_file=lambda path: path == source,
            lstat=SimpleNamespace(st_uid=1000, st_mode=stat.S_IFREG | 0o700),
            env={"HOME": "/untrusted/home"},
        ) as (product, layout):
            controller = runtime_probe.discover("/fixture/SeedDesk")
        self.assertEqual(controller, {"path": str(candidate), "account_controller": True, "uid": 1000})
        product.RuntimeLocations.for_uid.assert_called_once_with(1000)
        layout.resolve.assert_called_once_with("TRUSTED_CONTROLLER_PATH")
        self.assertEqual(runtime_probe.command(controller, "observe-desktop"), [str(candidate), "observe-desktop"])
        self.assertEqual(runtime_probe.command(controller, "installation-footprint", privileged=True),
                         ["runuser", "--user", "seedtest", "--", str(candidate), "installation-footprint"])
        with self.assertRaisesRegex(ValueError, "only read-only"):
            runtime_probe.command(controller, "uninstall", privileged=True)
        with patch.object(runtime_probe.pwd, "getpwnam", return_value=SimpleNamespace(pw_uid=1000)):
            for side in (lambda path: str(path) == "/var/lib/seeddesk/artifact/seeddeskctl", lambda path: False):
                with patch.object(Path, "is_file", side_effect=side, autospec=True):
                    self.assertIsNone(runtime_probe.discover())
        with runtime_locations_env("/fixture/account-controller", is_file=True):
            for uid, mode in ((0, stat.S_IFREG | 0o700), (1000, stat.S_IFLNK | 0o777),
                              (1000, stat.S_IFREG | 0o770), (1000, stat.S_IFREG | 0o600)):
                with self.subTest(uid=uid, mode=mode), \
                        patch.object(Path, "lstat", return_value=SimpleNamespace(st_uid=uid, st_mode=mode)), \
                        self.assertRaisesRegex(ValueError, "unsafe"):
                    runtime_probe.discover()

    def test_root_collector_discovers_and_invokes_account_controller_as_account(self):
        collector = footprint_collect.Collector()
        controller = {"path": "/account/artifact/seeddeskctl", "account_controller": True, "uid": 1000}
        table = {"schema": 1, "entries": []}
        declarations = {"files": [], "groups": {"schema": 1, "groups": ["audio", "render"],
                        "record": "/var/lib/seeddesk/host-device-groups-v1.json"}}
        with patch.object(collector.packages, "installation", return_value={}), \
                patch.object(collector, "command", side_effect=map(json.dumps, (controller, table, declarations))) as command, \
                patch.object(collector, "installation_derivations"):
            result = collector.installation_provenance({})
        self.assertEqual((result["controller"], result["controller_source"]), (table, controller))
        self.assertEqual(command.call_args_list[0].args[:7], ("runuser", "--user", "seedtest", "--", "python3", "-B", "-c"))
        self.assertEqual(command.call_args_list[1].args, ("runuser", "--user", "seedtest", "--", controller["path"], "installation-footprint"))

    def test_account_readiness_uses_installed_unprivileged_controller_and_rejects_blank_screen(self):
        desktop = SimulatedDesktop(self.temp_dir(), drawn=False)
        controller = {"path": "/account/artifact/seeddeskctl", "account_controller": True, "uid": 1000}
        original = desktop.output
        commands = []
        def output(command):
            commands.append(command)
            if probe_invocation(command).endswith("print(json.dumps(discover()))"):
                return json.dumps(controller)
            if "systemctl show seeddesk.service" in command:
                return "ActiveState=inactive\n"
            return original(command)
        desktop.guest.output = output
        with patch.object(fresh_install, "log"), self.assertRaisesRegex(fresh_install.Failure, "screen shows nothing drawn"):
            fresh_install.seeddesk_ready_on_vt9(desktop.guest)
        self.assertIn("/account/artifact/seeddeskctl observe-desktop 2>&1 || true", commands)
        self.assertFalse(any(command.startswith("runuser") for command in commands))

    def test_root_controller_stop_and_absent_refusals(self):
        guest = Mock()
        guest.output.return_value = "account-v1\n"
        self.assertFalse(fresh_install.stop_for_footprint(guest, lambda name, action: action(), []))
        guest.output.assert_called_once_with(runtime_probe.ROOT_MODE_QUERY)
        guest.run.assert_called_once_with("stop", runtime_probe.MAINTENANCE_CONTROLLER + " stop", sudo=True)
        for mode in ("unknown-v2", "legacy-v1", "legacy", ""):
            with self.subTest(mode=mode):
                g = Mock()
                g.output.return_value = mode + "\n"
                with self.assertRaisesRegex(fresh_install.Failure, "unknown launch mode"):
                    fresh_install.stop_for_footprint(g, lambda name, action: action(), [])
                g.run.assert_not_called()
        with patch.object(fresh_install, "installed_root_controller", return_value=runtime_probe.MAINTENANCE_CONTROLLER):
            for status, absent in ((127, True), (1, True), (127, False)):
                with self.subTest(status=status, absent=absent):
                    g, refusals, steps = Mock(), [], []
                    g.privileged_output.return_value = "absent\n" if absent else ""
                    g.run.side_effect = lambda name, command, **o: (_ for _ in ()).throw(
                        fresh_install.CommandFailure("No such file", status)) if name in ("stop", "uninstall-dry-run") else None
                    step = lambda name, action: (steps.append(name), action())
                    if status == 127 and absent:
                        self.assertTrue(fresh_install.stop_for_footprint(g, step, refusals))
                        fresh_install.unavailable_uninstall_probe(g, step, refusals)
                        self.assertEqual([r["operation"] for r in refusals], ["stop", "uninstall --dry-run"])
                        self.assertEqual([c.args[0] for c in g.run.call_args_list], ["stop", "stop-login-unit", "uninstall-dry-run"])
                        self.assertIn("documented stop unavailable", steps[1])
                        self.assertEqual([r["command"] for r in refusals],
                                         ["sudo " + runtime_probe.MAINTENANCE_CONTROLLER + " stop",
                                          "sudo " + runtime_probe.MAINTENANCE_CONTROLLER + " uninstall --dry-run"])
                        self.assertIn(runtime_probe.MAINTENANCE_CONTROLLER, g.privileged_output.call_args.args[0])
                    else:
                        with self.assertRaises(fresh_install.CommandFailure):
                            fresh_install.stop_for_footprint(g, step, refusals)
                        g.run.assert_called_once()
                        self.assertEqual(refusals, [])
            fg, fref = Mock(), []
            fg.privileged_output.return_value = "absent\n"
            fg.run.side_effect = fresh_install.CommandFailure("No such file", 127)
            fresh_install.capture_missing_root_operations(fg, lambda name, action: action(), fref)
            self.assertEqual(([c.args[0] for c in fg.run.call_args_list], [r["operation"] for r in fref]),
                             (["stop", "uninstall-dry-run"], ["stop", "uninstall --dry-run"]))


class DesktopCheckTests(FreshInstallTestCase):

    SERVICE = "ActiveState=active\nStatusText=ready: 1 outputs completed first page flip\n"
    JOURNAL = '{"event":"desktop_generation_activated","initial":true}\n'

    def test_readiness_problem_checks_service_and_account_modes(self):
        ready = (self.SERVICE, observation(), self.JOURNAL)
        inactive = "ActiveState=inactive\nStatusText=\n"
        self.assertIsNone(desktop_checks.readiness_problem(*ready, active_vt="tty9", expected_vt="tty9"))
        self.assertIsNone(desktop_checks.readiness_problem(*ready))
        self.assertIsNone(desktop_checks.readiness_problem(inactive, observation(), self.JOURNAL,
                                                          account_controller=True, active_vt="tty9", expected_vt="tty9"))
        cases = (
            ("seeddesk.service is activating", "ActiveState=activating\n", observation(), self.JOURNAL, {}),
            ("has not reported ready", "ActiveState=active\nStatusText=\n", observation(), self.JOURNAL, {}),
            ("the screen shows tty7, not tty9", *ready, {"active_vt": "tty7", "expected_vt": "tty9"}),
            ("no desktop generation", self.SERVICE, observation(), '{"event":"desktop_generation_started"}\n', {}),
            ("gave no observation: broker refused", self.SERVICE, "broker refused desktop observation", self.JOURNAL, {}),
            ("no frame has completed on Virtual-1", self.SERVICE, observation(completed=False), self.JOURNAL, {}),
            ("observes no display", self.SERVICE, json.dumps({"outputs": []}), self.JOURNAL, {}),
            ("no frame has completed", inactive, observation(completed=False), self.JOURNAL, {"account_controller": True, "active_vt": "tty9", "expected_vt": "tty9"}),
            ("gave no observation", inactive, "controller refused", self.JOURNAL, {"account_controller": True, "active_vt": "tty9", "expected_vt": "tty9"}),
            ("no desktop generation", inactive, observation(), "", {"account_controller": True, "active_vt": "tty9", "expected_vt": "tty9"}),
            ("the screen shows tty2", inactive, observation(), self.JOURNAL, {"account_controller": True, "active_vt": "tty2", "expected_vt": "tty9"}),
        )
        for expected, service, observed, journal, options in cases:
            with self.subTest(expected=expected, account=options.get("account_controller")):
                self.assertIn(expected, desktop_checks.readiness_problem(service, observed, journal, **options))

    def test_desktop_check_helpers(self):
        journal = ('{"event":"session_authentication_prompt","style":"masked"}\n'
                   'seeddesk: {"fields":{"event":"session_authentication_prompt","style":"visible"}}\n'
                   '{"event":"session_authentication_answered","outcome":"accepted"}\n'
                   'not json "event":"session_authentication_prompt","style":"error"\n')
        self.assertEqual([e["style"] for e in desktop_checks.journal_events(journal, "session_authentication_prompt")],
                         ["masked", "visible", "error"])
        self.assertEqual(desktop_checks.journal_events(journal, "application_mapped"), [])
        observed = observation({"id": 1, "application_id": "terminal", "mapped": True},
                               {"id": 2, "application_id": "terminal", "mapped": False},
                               {"id": 3, "application_id": "mutator", "mapped": True})
        self.assertEqual((desktop_checks.mapped_windows(observed, "terminal"), desktop_checks.mapped_windows("not json", "terminal")),
                         ({1}, set()))
        self.assertEqual(desktop_checks.key_chords("Test123"), [["shift", "t"], ["e"], ["s"], ["t"], ["1"], ["2"], ["3"]])
        with self.assertRaises(ValueError):
            desktop_checks.key_chords("pass word!")
        ppm = lambda pixels: b"P6\n4 4\n255\n" + pixels
        self.assertFalse(fresh_install.ScreenState.from_ppm(ppm(bytes(48))).drawn)
        self.assertFalse(fresh_install.ScreenState.from_ppm(ppm(bytes([200]) * 48)).drawn)
        self.assertTrue(fresh_install.ScreenState.from_ppm(ppm(bytes(range(48)))).drawn)
        self.assertEqual(desktop_checks.distinct_colours(bytes(range(48)), limit=100), 16)
        dark = bytearray(bytes([13]) * 3 * 400 + bytes([22]) * 3 * 200)
        for index, value in enumerate((40, 70, 110, 160, 200, 240)):
            dark[index * 3:index * 3 + 3] = bytes([value, value, value])
        desktop = fresh_install.ScreenState.from_ppm(b"P6\n30 20\n255\n" + bytes(dark))
        self.assertTrue(desktop.blank and desktop.drawn)

    def test_login_config_rewriters_and_recipes(self):
        text = ("[Seat:*]\nautologin-guest=false\nautologin-user=seedtest\n  autologin-user-timeout=0\n"
                "autologin-session=cinnamon\ngreeter-session=slick-greeter\n")
        self.assertEqual(desktop_checks.without_autologin(text),
                         "[Seat:*]\nautologin-guest=false\n#autologin-user=seedtest\n#  autologin-user-timeout=0\n"
                         "#autologin-session=cinnamon\ngreeter-session=slick-greeter\n")
        self.assertEqual(desktop_checks.without_autologin("[Seat:*]\nuser-session=cinnamon\n"), "[Seat:*]\nuser-session=cinnamon\n")
        record = "[User]\nLanguage=en_US.UTF-8\nXSession=cinnamon\nIcon=/home/seedtest/.face\n\n[InputSource0]\nxkb=us\n"
        changed = desktop_checks.with_session(record, "seeddesk")
        self.assertEqual(changed, "[User]\nLanguage=en_US.UTF-8\nXSession=seeddesk\nIcon=/home/seedtest/.face\n\n"
                                  "Session=seeddesk\n[InputSource0]\nxkb=us\n")
        self.assertEqual(desktop_checks.with_session(changed, "seeddesk"), changed)
        self.assertEqual(desktop_checks.with_session("", "seeddesk"), "[User]\nSession=seeddesk\nXSession=seeddesk\n")
        self.assertEqual(desktop_checks.with_session("[Other]\nkey=1", "seeddesk"),
                         "[Other]\nkey=1\n[User]\nSession=seeddesk\nXSession=seeddesk\n")
        for profile, manager in ((guest_profiles.MINT, "lightdm"), (guest_profiles.ARCH, "sddm"),
                                 (guest_profiles.UBUNTU, "gdm"), (guest_profiles.FEDORA, "gdm")):
            with self.subTest(profile=profile.name):
                self.assertEqual(profile.display_manager, manager)
                self.assertIn(manager, desktop_checks.DISPLAY_MANAGERS)
                self.assertEqual(profile.display_manager_configuration is not None,
                                 manager in desktop_checks.CONFIGURED_DISPLAY_MANAGERS)

    def test_prepare_greeter_edits_lightdm_and_the_account_record_in_a_root(self):
        root = write_tree(self.temp_dir(), {
            "etc/lightdm/lightdm.conf": ("[Seat:*]\nautologin-user=seedtest\n", 0o644),
            "etc/lightdm/lightdm.conf.d/50-autologin.conf": "[Seat:*]\nautologin-user=seedtest\n",
            "etc/lightdm/lightdm.conf.d/60-greeter.conf": "[Seat:*]\ngreeter-session=slick-greeter\n",
            "usr/share/lightdm/lightdm.conf.d/70-linuxmint.conf": "[Seat:*]\nuser-session=cinnamon\n",
        })
        main = root / "etc/lightdm/lightdm.conf"
        drop_in = root / "etc/lightdm/lightdm.conf.d/50-autologin.conf"
        untouched = root / "etc/lightdm/lightdm.conf.d/60-greeter.conf"
        vendor = root / "usr/share/lightdm/lightdm.conf.d/70-linuxmint.conf"
        with patch("sys.stdout", io.StringIO()) as output:
            self.assertEqual(desktop_checks.main(["prepare-greeter", "--display-manager", "lightdm",
                                                  "--account", "seedtest", "--root", str(root)]), 0)
        self.assertEqual(main.read_text(), "[Seat:*]\n#autologin-user=seedtest\n")
        self.assertEqual(oct(main.stat().st_mode & 0o777), oct(0o644))
        self.assertEqual(drop_in.read_text(), "[Seat:*]\n#autologin-user=seedtest\n")
        self.assertEqual(untouched.read_text(), "[Seat:*]\ngreeter-session=slick-greeter\n")
        record = root / "var/lib/AccountsService/users/seedtest"
        self.assertEqual(record.read_text(), "[User]\nSession=seeddesk\nXSession=seeddesk\n")
        self.assertEqual(record.stat().st_mode & 0o777, 0o600)
        self.assertIn("Changed /etc/lightdm/lightdm.conf", output.getvalue())
        self.assertIn("Changed /var/lib/AccountsService/users/seedtest", output.getvalue())
        with self.assertRaises(SystemExit), patch("sys.stderr", io.StringIO()) as error:
            desktop_checks.main(["prepare-greeter", "--display-manager", "lightdm", "--account", "seedtest",
                                 "--root", str(root), "--configuration", "/etc/lightdm/lightdm.conf"])
        self.assertIn("lightdm finds its own configuration", error.getvalue())
        atomic_file.write_text(vendor, "[Seat:*]\nautologin-user=seedtest\n")
        with self.assertRaises(SystemExit) as refused, patch("sys.stdout", io.StringIO()):
            desktop_checks.main(["prepare-greeter", "--display-manager", "lightdm", "--account", "seedtest",
                                 "--root", str(root)])
        self.assertIn("usr/share/lightdm/lightdm.conf.d/70-linuxmint.conf", str(refused.exception.code))

    def test_prepare_sddm_autologin_precedence_and_requirements(self):
        text = ("[Autologin] # only these settings\nUser=seedtest\nSession=plasma.desktop\nRelogin=true\n"
                "#User=comment\n[Other]\nUser=unchanged\nSession=unchanged\nRelogin=unchanged\n")
        changed = ("[Autologin] # only these settings\n#User=seedtest\n#Session=plasma.desktop\n#Relogin=true\n"
                   "#User=comment\n[Other]\nUser=unchanged\nSession=unchanged\nRelogin=unchanged\n")
        self.assertEqual((desktop_checks.without_sddm_autologin(text), desktop_checks.without_sddm_autologin(changed)),
                         (changed, changed))
        values = desktop_checks.sddm_autologin_values("[Autologin]\nUser=old\nUser=seedtest # chosen\nSession=plasma.desktop\n[Other]\nUser=kept\n")
        self.assertEqual(values, {"User": "seedtest", "Session": "plasma.desktop"})
        values.update(desktop_checks.sddm_autologin_values("[Autologin]\nUser=\nRelogin=false\n"))
        self.assertEqual(values, {"User": "", "Session": "plasma.desktop", "Relogin": "false"})
        vendor_defaults = "[Autologin]\nUser=\nSession=\nRelogin=false\n[Theme]\nCurrent=breeze\n"
        root = write_tree(self.temp_dir(), {
            "etc/sddm.conf.d/seeddesk-fresh-install.conf": text,
            "etc/sddm.conf": "[Autologin]\nUser=seedtest\n[Theme]\nCurrent=breeze\n",
            "usr/lib/sddm/sddm.conf.d/default.conf": vendor_defaults,
            "var/lib/fixture-sddm/state.conf": ("[Last]\nSession=plasma.desktop\nUser=old\n[Other]\nUser=kept\n", 0o640),
            "usr/share/wayland-sessions/seeddesk.desktop": "[Desktop Entry]\nName=SeedDesk\n",
        })
        vendor, record = root / "usr/lib/sddm/sddm.conf.d/default.conf", root / "var/lib/fixture-sddm/state.conf"
        before = record.stat()
        with patch.object(desktop_checks.pwd, "getpwnam", return_value=SimpleNamespace(pw_dir="/var/lib/fixture-sddm")), \
                patch("sys.stdout", io.StringIO()) as output:
            self.assertEqual(desktop_checks.main(["prepare-greeter", "--display-manager", "sddm", "--account", "seedtest", "--root", str(root)]), 0)
            self.assertEqual(desktop_checks.prepare_sddm(root, "seedtest", "seeddesk"), [])
            self.assertEqual((root / "etc/sddm.conf.d/seeddesk-fresh-install.conf").read_text(), changed)
            self.assertEqual(vendor.read_text(), vendor_defaults)
            self.assertEqual((root / "etc/sddm.conf").read_text(), "[Autologin]\n#User=seedtest\n[Theme]\nCurrent=breeze\n")
            self.assertEqual(record.read_text(), "[Last]\nSession=/usr/share/wayland-sessions/seeddesk.desktop\nUser=seedtest\n[Other]\nUser=kept\n")
            self.assertEqual((record.stat().st_uid, record.stat().st_gid, stat.S_IMODE(record.stat().st_mode)),
                             (before.st_uid, before.st_gid, 0o640))
            self.assertIn("Changed /var/lib/fixture-sddm/state.conf", output.getvalue())
            atomic_file.write_text(vendor, "[Autologin]\nUser=unexpected\n")
            with self.assertRaisesRegex(SystemExit, "usr/lib/sddm/sddm.conf.d/default.conf"):
                desktop_checks.prepare_sddm(root, "seedtest", "seeddesk")
            self.assertEqual(vendor.read_text(), "[Autologin]\nUser=unexpected\n")
            empty = self.temp_dir()
            with self.assertRaisesRegex(SystemExit, "boot its stock desktop first"):
                desktop_checks.prepare_sddm(empty, "seedtest", "seeddesk")
            write_tree(empty, {"var/lib/fixture-sddm/state.conf": "[Last]\nSession=plasma.desktop\n"})
            with self.assertRaisesRegex(SystemExit, "selected Wayland session is absent"):
                desktop_checks.prepare_sddm(empty, "seedtest", "seeddesk")
            self.assertEqual((empty / "var/lib/fixture-sddm/state.conf").read_text(), "[Last]\nSession=plasma.desktop\n")


class FakeClock:
    def __init__(self):
        self.now = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class SimulatedDesktop:
    """A guest whose SeedDesk answers the run's key presses as a running one does, or as told otherwise."""

    def __init__(self, artifacts, *, password=fresh_install.PASSWORD, terminal_opens=True, ignored_logins=0, drawn=True,
                 login_entry="Desktop=SeedDesk Service=lightdm Type=wayland"):
        self.locked = False
        self.checking = False
        self.prompts = 0
        self.accepted = 0
        self.typed = ""
        self.windows = []
        self.password = password
        self.terminal_opens = terminal_opens
        self.ignored_logins = ignored_logins
        self.login_entry = login_entry
        self.login_screen = False
        self.logged_in = True
        self.keys = []
        self.commands = []
        state = fresh_install.ScreenState("screen", not drawn, 64 if drawn else 1)
        self.machine = SimpleNamespace(artifacts=artifacts, send_keys=self.send_keys, screen_state=state,
                                       screenshot=lambda name: artifacts / f"{name}.png")
        self.guest = SimpleNamespace(machine=self.machine, output=self.output, privileged_output=self.journal,
                                     run=self.run)

    def send_keys(self, *chords):
        for chord in chords:
            self.keys.append(chord)
            if chord == ["meta_l", "l"]:
                self.locked = True
            elif chord == ["meta_l", "q"]:
                if self.terminal_opens:
                    self.windows.append({"id": len(self.windows) + 10, "application_id": "seedterm", "mapped": True})
            elif chord == ["ret"]:
                self.press_return()
            else:
                # As SeedDesk's lock screen: the first character begins the
                # check, and PAM's question follows.
                if self.locked and not self.checking:
                    self.checking = True
                    self.prompts += 1
                self.typed += chord[-1].upper() if chord[0] == "shift" else chord[-1]

    def press_return(self):
        typed, self.typed = self.typed, ""
        if self.login_screen:
            if self.ignored_logins:
                self.ignored_logins -= 1
            elif typed == self.password:
                self.login_screen, self.logged_in = False, True
        elif self.checking:
            self.checking = False
            if typed == self.password:
                self.accepted += 1
                self.locked = False

    def output(self, command):
        if probe_invocation(command):
            return ready_desktop_answer(command)
        if "loginctl" in command:
            lines = []
            if self.login_screen:
                lines.append("Name=lightdm Class=greeter Desktop= Active=yes LockedHint=no")
            if self.logged_in:
                lines.append(f"Name={fresh_install.ACCOUNT} Class=manager Desktop= Service=systemd-user Active=yes "
                             "LockedHint=no")
                lines.append(f"Name={fresh_install.ACCOUNT} Class=user {self.login_entry} Active=yes "
                             f"LockedHint={'yes' if self.locked else 'no'}")
            return "\n".join(lines) + "\n"
        if "observe-desktop" in command:
            return observation(*self.windows)
        return ready_desktop_answer(command)

    def journal(self, command):
        if probe_invocation(command):
            return ready_desktop_answer(command)
        return "\n".join(['{"event":"desktop_generation_activated"}']
                         + ['{"fields":{"event":"session_authentication_prompt","style":"masked"}}'] * self.prompts
                         + ['{"event":"session_authentication_answered","outcome":"accepted"}'] * self.accepted) + "\n"

    def run(self, name, command, **options):
        self.commands.append((name, command, options.get("sudo", False)))

    def reboot(self, guest, label, *, desktop=True):
        self.commands.append(("reboot:" + label, desktop, False))
        self.login_screen, self.logged_in, self.windows = True, False, []


class DesktopFlowTests(FreshInstallTestCase):
    def setUp(self):
        self.artifacts = self.temp_dir()
        self.clock = FakeClock()
        self.patch_object(fresh_install, "time", SimpleNamespace(monotonic=self.clock.monotonic, sleep=self.clock.sleep))
        self.log = self.patch_object(fresh_install, "log")

    def desktop(self, **options):
        return SimulatedDesktop(self.artifacts, **options)

    def test_lock_and_unlock_outcomes(self):
        desktop = self.desktop()
        fresh_install.lock_and_unlock(desktop.guest)
        self.assertEqual((desktop.keys, desktop.locked, desktop.prompts, desktop.accepted),
                         ([["meta_l", "l"], *desktop_checks.key_chords(fresh_install.PASSWORD), ["ret"]], False, 1, 1))
        for opts, fragments, check_clock in (
            ({"password": "Other1"}, ("the password did not unlock the session", "SeedDesk recorded no accepted password", str(self.artifacts / "not-unlocked.png")), True),
            ({"drawn": False}, ("the session unlocked, but the screen shows nothing drawn",), False),
        ):
            with self.subTest(opts=opts):
                d = self.desktop(**opts)
                with self.assertRaises(fresh_install.Failure) as failed:
                    fresh_install.lock_and_unlock(d.guest)
                for fragment in fragments:
                    self.assertIn(fragment, str(failed.exception))
                if check_clock:
                    self.assertGreaterEqual(self.clock.now, fresh_install.ACTION_SECONDS)

    def test_super_q_must_open_a_new_terminal_window(self):
        desktop = self.desktop()
        desktop.windows.append({"id": 1, "application_id": "seedterm", "mapped": True})
        self.assertEqual(fresh_install.open_terminal(desktop.guest), {11})
        self.assertEqual(desktop.keys, [["meta_l", "q"]])
        self.assertEqual(len(desktop.windows), 2)
        stuck = self.desktop(terminal_opens=False)
        stuck.windows.append({"id": 1, "application_id": "seedterm", "mapped": True})
        with self.assertRaises(fresh_install.Failure) as failed:
            fresh_install.open_terminal(stuck.guest)
        self.assertIn("Super+Q opened no terminal window", str(failed.exception))

    def test_closing_the_probe_requires_the_new_seedterm_window_to_disappear(self):
        desktop = self.desktop()
        desktop.windows.append({"id": 8, "application_id": "seedterm", "mapped": True})
        for name, kwargs in (("lock_and_unlock", {}), ("prepare_service_tools", {}),
                             ("open_terminal", {"return_value": {8}}),
                             ("application_services", {}), ("screen_sharing", {})):
            self.patch_object(fresh_install, name, **kwargs)
        with self.assertRaisesRegex(fresh_install.Failure, "newly launched terminal is still mapped"):
            fresh_install.post_install_stages(desktop.guest, lambda name, action: action())
        self.assertIn(["alt", "f4"], desktop.keys)
        # A different surviving SeedTerm must not block closure of this probe.
        desktop.windows[0]["id"] = 9
        fresh_install.post_install_stages(desktop.guest, lambda name, action: action())

    def login(self, desktop, profile=guest_profiles.MINT):
        with patch.object(fresh_install, "reboot_guest", side_effect=desktop.reboot):
            fresh_install.log_in_at_login_screen(desktop.guest, profile)

    def test_a_gdm_login_counts_without_a_reported_desktop(self):
        # GDM opens the PAM session before it sends XDG_SESSION_DESKTOP, so
        # logind's Desktop is empty for the SeedDesk login it starts.
        desktop = self.desktop(login_entry="Desktop= Service=gdm-password Type=wayland")
        self.login(desktop, guest_profiles.FEDORA)
        self.assertEqual(fresh_install.seeddesk_login(desktop.guest)["Service"], "gdm-password")
        # Footprint mode keeps GDM's automatic GNOME login beside the console
        # login; its lock state must not stand for SeedDesk's.
        beside = self.desktop()
        answer = beside.output
        beside.guest.output = lambda command: (
            f"Name={fresh_install.ACCOUNT} Class=user Desktop= Service=gdm-autologin Type=wayland Active=no "
            "LockedHint=yes\n" + answer(command)) if "loginctl" in command else answer(command)
        self.assertEqual(fresh_install.seeddesk_login(beside.guest)["Service"], "lightdm")
        fresh_install.lock_and_unlock(beside.guest)
        for entry in ("Desktop= Service=lightdm Type=wayland", "Desktop=GNOME Service=gdm-password Type=wayland",
                      "Desktop= Service=gdm-password Type=x11"):
            other = self.desktop(login_entry=entry)
            self.assertIsNone(fresh_install.seeddesk_login(other.guest), entry)

    def test_a_lightdm_login_counts_with_the_session_file_name_as_its_desktop(self):
        # LightDM passes the session entry's file name as XDG_SESSION_DESKTOP,
        # so logind reports "seeddesk"; the spawner admits it in any ASCII case.
        desktop = self.desktop(login_entry="Desktop=seeddesk Service=lightdm Type=wayland")
        self.login(desktop)
        self.assertEqual(fresh_install.seeddesk_login(desktop.guest)["Desktop"], "seeddesk")
        for entry in ("Desktop=seeddesk-other Service=lightdm Type=wayland",
                      "Desktop=ſeeddesk Service=lightdm Type=wayland"):
            self.assertIsNone(fresh_install.seeddesk_login(self.desktop(login_entry=entry).guest), entry)

    def test_the_login_screen_tools_bring_every_repository_module_they_import(self):
        # desktop_checks.py runs alone in the guest's tool directory, so every
        # repository module it imports must be copied beside it.
        desktop = self.desktop()
        staged, recorded = [], desktop.guest.run
        def run(name, command, **options):
            if name == "desktop-tools" and "stdin" in options:
                staged.append(shlex.split(command.split(";")[0].removeprefix("f="))[0].rsplit("/", 1)[1])
            return recorded(name, command, **options)
        desktop.guest.run = run
        self.login(desktop)
        here = Path(fresh_install.__file__).resolve().parent
        imported = {node.names[0].name for node in ast.parse(
            (here / "desktop_checks.py").read_text()).body if isinstance(node, ast.Import)}
        repository = {name + ".py" for name in imported
                      if (here / (name + ".py")).exists() or (fresh_install.ROOT / "scripts" / (name + ".py")).exists()}
        self.assertIn("private_directories.py", repository)
        self.assertLessEqual(repository, set(staged))
        self.assertIn("desktop_checks.py", staged)

    def test_login_screen_password_and_retries(self):
        desktop = self.desktop()
        self.login(desktop)
        self.assertEqual([name for name, _, _ in desktop.commands][-2:], ["prepare-login-screen", "reboot:login-screen"])
        _, prepare, sudo = desktop.commands[-2]
        self.assertTrue(sudo and "prepare-greeter --display-manager lightdm --account seedtest" in prepare and "--configuration" not in prepare)
        self.assertEqual((desktop.commands[-1][1], desktop.logged_in, desktop.keys),
                         (False, True, [*desktop_checks.key_chords(fresh_install.PASSWORD), ["ret"]]))
        retried = self.desktop(ignored_logins=1)
        self.login(retried)
        self.assertEqual((retried.keys.count(["ret"]), retried.logged_in), (2, True))
        refused = self.desktop(password="Other1")
        with self.assertRaisesRegex(fresh_install.Failure, "the password typed at the login screen opened no login"):
            self.login(refused)
        self.assertEqual(refused.keys.count(["ret"]), fresh_install.LOGIN_ATTEMPTS)

    def test_ready_on_vt9_needs_seeddesks_word_and_a_drawn_screen(self):
        desktop = self.desktop()
        fresh_install.seeddesk_ready_on_vt9(desktop.guest)
        blank = self.desktop(drawn=False)
        with self.assertRaises(fresh_install.Failure) as failed:
            fresh_install.seeddesk_ready_on_vt9(blank.guest)
        self.assertIn("SeedDesk reported ready on VT9, but the screen shows nothing drawn", str(failed.exception))
        never = self.desktop()
        never.output = lambda command: "ActiveState=failed\n" if "systemctl show" in command else desktop.output(command)
        never.guest.output = never.output
        with self.assertRaises(fresh_install.Failure) as failed:
            fresh_install.seeddesk_ready_on_vt9(never.guest)
        self.assertIn("SeedDesk did not come up on VT9 within 10 minutes: seeddesk.service is failed", str(failed.exception))

    def test_desktop_stages_skip_only_the_login_screen_a_profile_has_no_recipe_for(self):
        shared = ["lock and unlock with the password", "portal consumer tools", "Super+Q opens a terminal",
                  "application private bus and document services", "screen-sharing portal delivers frames",
                  "close the probe terminal"]
        unprepared = replace(guest_profiles.MINT, name="fixture", display_manager=None)
        for profile in (guest_profiles.MINT, guest_profiles.ARCH, guest_profiles.UBUNTU, unprepared):
            with self.subTest(profile=profile.name):
                self.log.reset_mock()
                names = []
                fresh_install.desktop_stages(SimpleNamespace(machine=SimpleNamespace(send_keys=lambda *args: None)), lambda name, action: names.append(name), profile)
                if profile.display_manager is None:
                    self.assertEqual(names, shared)
                    self.assertIn("names no display-manager login recipe", self.log.call_args.args[0])
                else:
                    self.assertEqual(names, shared + ["log in to SeedDesk at the login screen after a reboot"])
                    self.log.assert_not_called()


class DesktopRunTests(FreshInstallTestCase):
    exercise = HarnessFlowTests.exercise

    def test_failure_capture_precedes_the_install_report(self):
        captures = []
        original_report = fresh_install.collect_install_report
        def report(guest):
            self.assertEqual(len(captures), 1)
            original_report(guest)
        with patch.object(fresh_install, "capture_desktop_failure", side_effect=lambda guest: captures.append(
                guest.machine.artifacts / "failure.png")), \
                patch.object(fresh_install, "collect_install_report", side_effect=report):
            status, events, summary, _, _, _ = self.exercise("run", failure="launch", footprint=False)
        self.assertEqual(status, 1)
        self.assertEqual(len(captures), 1)
        self.assertEqual(summary["error"], "synthetic command failure")
        self.assertIn("install-report", events)

    def test_failure_capture_contains_late_events_and_preserves_startup_evidence(self):
        directory = self.temp_dir()
        atomic_file.write_text(directory / "seeddesk-journal.txt", "startup only\n")
        guest = make_guest(directory)
        def output(command):
            if probe_invocation(command):
                return ready_desktop_answer(command)
            if "loginctl" in command:
                return "Name=sddm Class=greeter Desktop= Active=yes LockedHint=no\n"
            return '{"windows":[{"id":8,"application_id":"seedterm"}]}\n'
        guest.output.side_effect = output
        guest.privileged_output.return_value = "startup\nlate application_mapped\nfailed document probe\n"
        fresh_install.capture_desktop_failure(guest)
        self.assertIn("failed document probe", (directory / "seeddesk-journal-failure.txt").read_text())
        self.assertEqual(json.loads((directory / "desktop-failure.json").read_text())["windows"][0]["id"], 8)
        self.assertIn("failed document probe", (directory / "display-manager-journal-failure.txt").read_text())
        self.assertEqual(json.loads((directory / "login-sessions-failure.json").read_text()),
                         [{"Name": "sddm", "Class": "greeter", "Desktop": "", "Active": "yes", "LockedHint": "no"}])
        self.assertEqual((directory / "seeddesk-journal.txt").read_text(), "startup only\n")
        # A broken observer must not prevent the independent journal capture.
        guest.output.side_effect = fresh_install.Failure("observer unavailable")
        guest.privileged_output.return_value = "later failure\n"
        fresh_install.capture_desktop_failure(guest)
        self.assertEqual((directory / "seeddesk-journal-failure.txt").read_text(), "later failure\n")
        self.assertEqual((directory / "display-manager-journal-failure.txt").read_text(), "later failure\n")

    def test_run_mode_stages_and_report_collection(self):
        s, ev, summary, _, _, _ = self.exercise("run", footprint=False)
        self.assertEqual((s, ev[-1]), (0, "report:report archive"))
        self.assertLess(ev.index("launch"), ev.index("desktop-stages"))
        self.assertIn("SeedDesk on VT9", [step["name"] for step in summary["steps"]])
        s2, ev2, _, _, _, _ = self.exercise("run")
        self.assertEqual((s2, ev2[-1]), (0, "report:report archive"))
        self.assertNotIn("desktop-stages", ev2)
        self.assertLess(ev2.index("after-uninstall-reboot"), ev2.index("install-report"))
        s3, ev3, _, _, _, _ = self.exercise("run", failure="apt-full-upgrade", footprint=False)
        self.assertEqual(s3, 1)
        self.assertNotIn("install-report", ev3)


class SharedServiceEvidenceTests(FootprintTestCase):
    default_profile = "arch"

    def stream(self):
        return {"phase": "streaming", "response": 0, "source_type": 1, "frames": 3,
                "node_id": 7, "node_serial": 99,
                "negotiated": {"format": "RGBA", "width": 1280, "height": 800, "node_id": 7, "serial": 99}}

    def test_stream_problem_and_launched_process(self):
        self.assertIsNone(desktop_checks.stream_problem(self.stream()))
        for field, value in (("phase", "picker"), ("frames", 0), ("frames", True), ("response", 1),
                             ("source_type", 2), ("negotiated", {})):
            state = self.stream()
            state[field] = value
            with self.subTest(field=field):
                self.assertIsNotNone(desktop_checks.stream_problem(state))
        self.assertIn("missing PipeWire", desktop_checks.stream_problem({"phase": "failed", "error": "missing PipeWire"}))
        state = self.stream()
        state["negotiated"].update(node_id=101, serial=202)
        self.assertIsNone(desktop_checks.stream_problem(state))
        for key in ("width", "height"):
            for value in (0, -1, True, "1280"):
                broken = self.stream()
                broken["negotiated"][key] = value
                self.assertIsNotNone(desktop_checks.stream_problem(broken))
        process = {"pid": 41, "start_ticks": 789}
        value = {"windows": [{"id": 8, "application_id": "seedterm", "mapped": True, "client_process": process},
                             {"id": 9, "application_id": "seedterm", "mapped": True, "client_process": {"pid": 1, "start_ticks": 2}},
                             {"id": 10, "application_id": "terminal", "mapped": True, "client_process": process}]}
        self.assertEqual(desktop_checks.launched_process(json.dumps(value), {8}), process)
        for ids in ({8, 9}, {10}):
            self.assertIsNone(desktop_checks.launched_process(json.dumps(value), ids))
        value["windows"][0]["client_process"]["pid"] = True
        self.assertIsNone(desktop_checks.launched_process(json.dumps(value), {8}))

    def test_arch_snapshot_and_host_preflight_checks(self):
        import host_tools
        self.assertEqual((guest_profiles.ARCH.medium_date, guest_profiles.ARCH.package_snapshot,
                          guest_profiles.ARCH.run_expected, guest_profiles.ARCH.supports_uninstall),
                         ("2025.09.01", "2026/10/05", True, True))
        self.assertIn("packages-2026.10.05", guest_profiles.ARCH.base_name)
        with patch.object(host_tools, "trusted_file", return_value=None), self.assertRaises(RuntimeError) as err:
            host_tools.find_tool("7z", "7zz")
        for name in ("/usr/bin/7z", "/usr/local/bin/7zz", "root-owned"):
            self.assertIn(name, str(err.exception))
        self.patch_object(host_tools, "find_tool", return_value="tool")
        firmware = self.patch_object(host_tools, "find_firmware", side_effect=RuntimeError("missing OVMF"))
        self.patch_object(fresh_install.os, "access", return_value=True)
        with self.assertRaisesRegex(fresh_install.Failure, "missing OVMF"):
            fresh_install.require_host(self.temp_dir(), 0, guest_profiles.ARCH)
        firmware.assert_called_once()

    def test_orphan_selection_and_optional_orphan_provenance(self):
        import orphan_cleanup
        rec = {"version": "1", "state": "installed"}
        packages = {n: dict(rec) for n in ("stock", "old-orphan", "new-dependency")}
        baseline = self.snapshot("before-dependencies")
        baseline["packages"] = {n: packages[n] for n in ("stock", "old-orphan")}
        baseline["autoremove_candidates"] = {"packages": {"old-orphan": packages["old-orphan"]}}
        installed = {**baseline, "label": "after-probe-prerequisites", "packages": dict(packages),
                     "pacman_dependencies": {"new-dependency": True}, "pacman_explicit": {"stock": True}}
        self.assertEqual(orphan_cleanup.removable_orphans(list(packages), packages, baseline, installed, ["old-orphan"]),
                         ["new-dependency", "old-orphan"])
        packages["old-orphan"] = {"version": "2", "state": "installed"}
        with self.assertRaisesRegex(ValueError, "changed"):
            orphan_cleanup.removable_orphans(list(packages), packages, baseline, installed, ["old-orphan"])
        for status, output, errors in ((1, "bad", ""), (1, "", "database error"), (2, "", "")):
            with self.assertRaises(ValueError):
                footprint_collect.orphan_names(output, {}, status, errors)
        self.assertEqual(footprint_collect.orphan_names("", {}, 1, ""), [])
        ob, oi = self.snapshot("before-dependencies"), self.snapshot("after-probe-prerequisites")
        names = ["optional", "stock", "changed", "explicit", "later", "stock-optional"]
        opkgs = {n: dict(rec) for n in names}
        ob["packages"] = {n: rec for n in ("stock", "stock-optional")}
        ob["autoremove_candidates"] = {"packages": {"stock-optional": rec}}
        oi["packages"] = {n: rec for n in names if n != "later"}
        oi["pacman_dependencies"] = {n: True for n in ("optional", "changed", "stock", "stock-optional")}
        oi["pacman_explicit"] = {"explicit": True}
        opkgs["changed"] = {**rec, "version": "2"}
        self.assertEqual(orphan_cleanup.removable_orphans(names, opkgs, ob, oi, []), ["optional"])
        for bad in ({**oi, "complete": False}, {**oi, "errors": [{"error": "missing"}]}, {**oi, "coverage": {}}, {**oi, "label": "running"}):
            with self.assertRaises(ValueError):
                orphan_cleanup.removable_orphans(names, opkgs, ob, bad, [])
        backend = orphan_cleanup.PacmanOrphanBackend()
        with patch.object(orphan_cleanup.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout="optional\n", stderr="")) as run:
            self.assertEqual(backend.orphans(opkgs, {}, optional=True), ["optional"])
            self.assertEqual(run.call_args.args[0][-1], "-Qdttq")
            backend.orphans(opkgs, {})
            self.assertEqual(run.call_args.args[0][-1], "-Qdtq")

    def test_native_dependency_review_keeps_required_targets_and_rejects_other_failures(self):
        import orphan_cleanup
        backend = orphan_cleanup.PacmanOrphanBackend()
        # Pinned pacman 7.1.0.r9.g54d9411: checkargs_remove forbids -n/--nosave
        # with printing; --print-format enables printing too. remove.c prepares
        # the transaction before its print branch, without committing it.
        # https://gitlab.archlinux.org/pacman/pacman/-/blob/54d9411/src/pacman/pacman.c
        # https://gitlab.archlinux.org/pacman/pacman/-/blob/54d9411/src/pacman/remove.c
        review_argv = ["pacman", "--color", "never", "-R", "--print", "--print-format", "%n",
                       "--noconfirm", "--", "font"]
        invalid_print_flags = "error: invalid option: '--nosave' and '--print' may not be used together\n"
        for status, out, err, result in (
                (0, "font\n", "", True),
                (1, ":: removing font breaks dependency 'ttf-font' required by sddm\n",
                 "error: failed to prepare transaction (could not satisfy dependencies)\n", False)):
            with patch.object(orphan_cleanup.subprocess, "run", return_value=SimpleNamespace(
                    returncode=status, stdout=out, stderr=err)) as run:
                self.assertEqual(backend.can_remove("font", {}), result)
                self.assertEqual(run.call_args.args[0], review_argv)
        for status, out, err in ((0, "font\nstock\n", ""), (0, "", ""), (0, "font\n", "warning"),
                                 (1, "", "database error"), (2, "", ""), (1, "", invalid_print_flags),
                                 (1, ":: removing other breaks dependency 'ttf-font' required by sddm\n",
                                  "error: failed to prepare transaction (could not satisfy dependencies)\n")):
            with patch.object(orphan_cleanup.subprocess, "run", return_value=SimpleNamespace(
                    returncode=status, stdout=out, stderr=err)):
                with self.assertRaises((ValueError, RuntimeError)):
                    backend.can_remove("font", {})

    def test_native_package_review_preserves_stock_orphans_and_all_dependencies(self):
        import orphan_cleanup
        record = {"version": "1", "state": "installed"}
        baseline = self.snapshot("before-dependencies")
        installed = self.snapshot("after-probe-prerequisites")
        packages = {name: dict(record) for name in ("font-a", "font-b", "stock", "changed", "promoted", "later")}
        baseline["packages"]["stock"] = record
        installed["packages"] = {name: dict(record) for name in packages if name != "later"}
        installed["pacman_dependencies"] = {name: True for name in installed["packages"]}
        packages["changed"]["version"] = "2"
        backend = Mock()
        backend.inventory.side_effect = lambda env: dict(packages)
        backend.orphans.return_value = []
        backend.dependencies.side_effect = lambda current, env: sorted(name for name in current if name != "promoted")
        reviews = []
        def can_remove(name, env):
            reviews.append((name, set(packages)))
            return "font-a" in packages and "font-b" in packages
        backend.can_remove.side_effect = can_remove
        baseline["packages"]["old-orphan"] = record
        baseline["autoremove_candidates"] = {"packages": {"old-orphan": record}}
        packages["old-orphan"] = record
        installed["packages"]["old-orphan"] = record
        backend.orphans.return_value = ["old-orphan"]
        before_review = copy.deepcopy(packages)
        with patch("builtins.print") as printed:
            self.assertEqual(orphan_cleanup.review(backend, baseline, installed, {}), 0)
        self.assertEqual([name for name, _ in reviews], ["font-a", "font-b", "old-orphan"])
        self.assertEqual(packages, before_review)
        backend.inventory.assert_called_once()
        backend.remove.assert_not_called()
        self.assertIn("no packages removed", printed.call_args.args[0])
        self.assertIn("font-a font-b old-orphan", printed.call_args.args[0])
        native = orphan_cleanup.PacmanOrphanBackend()
        with patch.object(orphan_cleanup.subprocess, "run", return_value=SimpleNamespace(
                returncode=0, stdout="font-b\n", stderr="")) as run:
            self.assertEqual(native.dependencies(packages, {}), ["font-b"])
            self.assertEqual(run.call_args.args[0][-1], "-Qqd")

    def test_expectations_are_keyed_by_guest_profile_and_never_inferred_from_backend(self):
        before, after = self.snapshot("before-dependencies"), self.snapshot("after-uninstall")
        before["users"]["seedtest"] = after["users"]["seedtest"] = {"uid": 1000, "gid": 1000}
        path = "/home/seedtest/.config/plasmashellrc"
        before["files"][path] = file_record(uid=1000, gid=1000)
        after["files"][path] = file_record(uid=1000, gid=1000, sha256="changed")
        self.assertPasses(before, after)
        before["guest_profile"] = after["guest_profile"] = "mint"
        self.assertFails(before, after)
        after["guest_profile"] = "arch"
        with self.assertRaisesRegex(ValueError, "profiles"):
            footprint.compare(before, after)

    def test_baseline_orphans_are_expected_only_after_uninstall(self):
        for label, verdict in (("after-uninstall", "passed"), ("after-uninstall-reboot", "passed"),
                               ("after-control-idle", "failed")):
            before, after = self.snapshot("before-dependencies"), self.snapshot(label)
            package = {"version": "1", "state": "installed"}
            before["packages"]["old"] = package
            before["pacman_dependencies"]["old"] = True
            before["files"]["/usr/bin/old"] = file_record()
            before["package_owners"]["/usr/bin/old"] = {"package": "old", "version": "1"}
            before["autoremove_candidates"] = {"packages": {"old": package}, "pacman_dependencies": ["old"], "files": ["/usr/bin/old"]}
            self.assertEqual(self.result(before, after)["verdict"], verdict)

    def test_arch_uninstall_uses_native_controller_then_read_only_package_review(self):
        guest = Mock()
        guest.output.side_effect = ready_desktop_answer
        recorder = SimpleNamespace(guest_directory="/var/tmp/probe", records=[{"snapshot": "00-stock.json.gz", "label": "before-dependencies"},
                                  {"snapshot": "02-probes.json.gz", "label": "after-probe-prerequisites"}], capture=Mock(), baseline={}, probe_before={}, probe_transaction={})
        with patch.object(probe_packages, "cleanup"):
            fresh_install.uninstall_stages(guest, recorder, lambda name, action: action(), Mock(), guest_profiles.ARCH)
        commands = guest.run.call_args_list
        self.assertIn(unittest.mock.call("uninstall", runtime_probe.MAINTENANCE_CONTROLLER + " uninstall --purge --yes", sudo=True), commands)
        self.assertIn(unittest.mock.call("package-orphans", "python3 -B /var/tmp/probe/orphan_cleanup.py --baseline /var/tmp/probe/00-stock.json.gz --installed /var/tmp/probe/02-probes.json.gz", sudo=True), commands)
        self.assertFalse(any("apt" in call.args[0] for call in commands))
        self.assertEqual([call.args[0] for call in recorder.capture.call_args_list],
                         ["after-system-uninstall", "after-uninstall", "after-uninstall-reboot"])

    def screen_flow(self, *, failure=None, frames=3, start_failure=False, stop_failure=False, media_failure=False):
        root = self.temp_dir()
        clock = FakeClock()
        events = []
        state = {"phase": "picker"}
        clicks = []
        machine = SimpleNamespace(artifacts=root, screen_width=1280, screen_height=800)
        def screenshot(name):
            width, height = machine.screen_width, machine.screen_height
            pixels = bytearray(width * height * 3)
            x = (width - 620) // 2 + 14
            y = (height - 600) // 2 + 106 + 31
            offset = (y * width + x) * 3
            pixels[offset:offset + 3] = bytes((70, 156, 92)) if clicks else fresh_install.source_card_edge()
            machine.screen_pixels = bytes(pixels)
        machine.screenshot = screenshot
        def qmp(operation, payload):
            events.append(operation)
            if any(event["type"] == "btn" and event["data"]["down"] for event in payload["events"]):
                clicks.append(payload)
                if len(clicks) == 2:
                    state.update(self.stream(), frames=frames)
                    if failure:
                        state.update(phase="failed", error=failure)
        machine.qmp = qmp
        def command(name, text, **kwargs):
            events.append(name)
            if name == "screen-sharing-media":
                if media_failure:
                    raise fresh_install.Failure("media evidence unavailable")
                self.assertIn("media-evidence", text)
                self.assertIn("--runtime /run/user/1000", text)
                atomic_file.write_text(root / "screen-sharing-media.log", '{"logs": {}}\n')
            if name == "screen-sharing-start" and start_failure:
                raise fresh_install.Failure("original consumer start failure")
            if name == "screen-sharing-stop" and stop_failure:
                raise fresh_install.Failure("unit never started")
            if name == "screen-sharing-drain": state["draining"] = True
            if name == "screen-sharing-close": state["phase"] = "closed"
        def output(text):
            if text == "id -u": return "1000"
            if "systemctl --user show" in text: return "SubState=exited\nResult=success\nExecMainStatus=0\n"
            return json.dumps(state)
        guest = SimpleNamespace(machine=machine, run=command, output=output)
        with patch.object(fresh_install, "time", SimpleNamespace(monotonic=clock.monotonic, sleep=clock.sleep)):
            try:
                fresh_install.screen_sharing(guest, {"XDG_RUNTIME_DIR": "/run/user/1000", "DBUS_SESSION_BUS_ADDRESS": "private"})
                error = None
            except fresh_install.Failure as caught:
                error = str(caught)
        return events, clicks, root, error

    def test_screen_sharing_lifecycle_and_cleanup_errors(self):
        events, clicks, root, error = self.screen_flow()
        self.assertEqual((error, len(clicks), events[-1]), (None, 2, "screen-sharing-stop"))
        self.assertLess(events.index("screen-sharing-drain"), events.index("screen-sharing-close"))
        self.assertLess(events.index("screen-sharing-media"), events.index("screen-sharing-stop"))
        self.assertTrue((root / "screen-sharing-media.log").is_file())
        self.assertEqual(json.loads((root / "screen-sharing.json").read_text())["frames"], 3)
        for options in ({"failure": "missing PipeWire"}, {"frames": 0}):
            ev, _, _, err = self.screen_flow(**options)
            self.assertTrue(err and ev[-1] == "screen-sharing-stop" and "screen-sharing-close" not in ev)
        for options, expected in (({"start_failure": True}, "original consumer start failure"),
                                  ({"failure": "missing PipeWire"}, "missing PipeWire"), ({}, "unit never started")):
            ev, _, r, err = self.screen_flow(**options, stop_failure=True)
            self.assertTrue(expected in err and ev[-1] == "screen-sharing-stop"
                            and (r / "screen-sharing-final.json").is_file() and (r / "screen-sharing.log").is_file())
        for failure in (None, "original stream failure"):
            ev, _, _, err = self.screen_flow(failure=failure, media_failure=True)
            self.assertEqual((ev[-1], err), ("screen-sharing-stop", None if failure is None else "screen-sharing consumer failed: " + failure))


class PackageBackendRegistryTests(unittest.TestCase):
    def test_mint_first_boot_script_is_the_one_its_base_was_built_with(self):
        # A change to these bytes changes the cached base: rename MINT.base_name with it.
        self.assertEqual(guest_profiles.MINT.base_name, "linuxmint-22.3-cinnamon-key-ssh-installed.qcow2")
        self.assertEqual(hashlib.sha256(fresh_install.FIRST_BOOT_SCRIPT.encode()).hexdigest(),
                         "f9d0b90ec7c878a2dee3db295e11a50c75934b8d0234153e848f7cee8638d280")

    def test_unknown_backend_fails_before_guest_commands(self):
        import orphan_cleanup
        for operation in (footprint.sections, footprint.roots, footprint.noise_filters, footprint.coverage,
                          footprint_collect.package_backend):
            with self.subTest(operation=operation.__name__), self.assertRaisesRegex(ValueError, "backend.*fixture-unknown"):
                operation("fixture-unknown")
        with patch.object(footprint_collect.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "backend.*fixture-unknown"):
                footprint_collect.Collector(backend="fixture-unknown")
            baseline = {"coverage": {"package_backend": "fixture-unknown"}, "complete": True, "errors": []}
            with self.assertRaisesRegex(ValueError, "backend.*fixture-unknown"):
                orphan_cleanup.removable_orphans([], {}, baseline, baseline, [])
            run.assert_not_called()
        guest = Mock()
        with self.assertRaisesRegex(ValueError, "backend.*fixture-unknown"):
            probe_packages.prepare(guest, SimpleNamespace(package_backend="fixture-unknown"))
        guest.run.assert_not_called()
        guest.output.assert_not_called()

    def test_added_backend_selects_its_policy_readers_and_removal_evidence(self):
        policy = footprint.PackagePolicy(footprint.SECTIONS, ("/fixture",), (), {
            "package_backend": "fixture", "baseline_autoremove": "fixture query",
        })
        adapter = Mock()
        adapter.readers.return_value = {"packages": lambda: {"fixture-package": {"version": "1"}}}
        adapter.baseline.return_value = {"packages": {"fixture-orphan": {"version": "1"}}}
        adapter.uninstall_hints.return_value = {"packages": ["fixture-kept"]}
        adapter.ownership.return_value = {"packages": [], "owners": {}}
        with patch.dict(footprint.PACKAGE_POLICIES, {"fixture": policy}), \
                patch.dict(footprint_collect.PACKAGE_BACKENDS, {"fixture": adapter}):
            self.assertEqual(footprint.sections("fixture"), policy.sections)
            self.assertEqual(footprint.roots("fixture"), policy.roots)
            self.assertEqual(footprint.noise_filters("fixture"), ())
            self.assertEqual(footprint.coverage("fixture")["baseline_autoremove"], "fixture query")
            collector = footprint_collect.Collector(backend="fixture")
            with collector_snapshot_env(collector, extra=(
                    patch.object(collector, "user_runtime_units", return_value={}),)):
                before = collector.snapshot("before-dependencies")
                after = collector.snapshot("after-uninstall")
            self.assertEqual(before["packages"], {"fixture-package": {"version": "1"}})
            self.assertEqual(before["autoremove_candidates"], adapter.baseline.return_value)
            self.assertEqual(after["autoremove_hints_kept"], adapter.uninstall_hints.return_value)
            adapter.baseline.assert_called_once_with(collector, before)
            adapter.uninstall_hints.assert_called_once_with(collector, after)
            adapter.ownership.assert_called_once_with(collector, after, [])


class NativeConfirmationTests(FreshInstallTestCase):
    def test_prompt_response_matching_bounds_and_rejections(self):
        marker = b":: Proceed with installation? [Y/n]"
        for line in (b"Download complete?", b"optional message [y/N]", b"Enter the next stage:", marker, b"password: "):
            for ending in (b"\n", b"\r\n", b"\n  ", b"\n\x1b[0m"):
                pending, allowed = [(b"password: ", b"Test123\n")], {marker: [b"y\n", 1]}
                with self.subTest(line=line, ending=ending):
                    self.assertIsNone(fresh_install.prompt_response(line + ending, pending, allowed))
                    self.assertEqual((len(pending), allowed[marker][1]), (1, 1))
                    self.assertEqual(fresh_install.prompt_response(line + ending + marker, pending, allowed), b"y\n")
        pending, allowed = [(b"password: ", b"Test123\n")], {marker: [b"y\n", 2]}
        self.assertIsNone(fresh_install.prompt_response(b"password", pending, allowed))
        self.assertEqual(fresh_install.prompt_response(b"password: ", pending, allowed), b"Test123\n")
        with self.assertRaisesRegex(fresh_install.Failure, "unexpected question.*Replace sound"):
            fresh_install.prompt_response(b"Replace sound provider? [y/N]", pending, allowed)
        for _ in range(2):
            self.assertEqual(fresh_install.prompt_response(marker, pending, allowed), b"y\n")
        with self.assertRaisesRegex(fresh_install.Failure, "more package confirmations"):
            fresh_install.prompt_response(marker, pending, allowed)
        for colour in (False, True):
            paint = (lambda t: b"\x1b[1;36m" + t + b"\x1b[0m ") if colour else (lambda t: t)
            pending, allowed = [(b"password: ", b"Test123\n")], {marker: [b"y\n", 2]}
            self.assertEqual(fresh_install.prompt_response(paint(b"password: "), pending, allowed), b"Test123\n")
            for size in range(1, len(marker)):
                self.assertIsNone(fresh_install.prompt_response(paint(marker[:size]), pending, allowed))
            self.assertEqual(fresh_install.prompt_response(paint(marker), pending, allowed), b"y\n")
            for question in (b":: Replace installed-provider with other-provider? [Y/n]",
                             b":: conflicting packages. Remove old-provider? [y/N]",
                             b"Enter a number (default=1):", b"Enter a selection (default=all):", b"Retry transaction?"):
                with self.subTest(colour=colour, question=question), self.assertRaisesRegex(fresh_install.Failure, "unexpected question") as caught:
                    fresh_install.prompt_response(paint(question), pending, allowed)
                self.assertIn(question.decode(), str(caught.exception))
            self.assertIsNone(fresh_install.prompt_response(marker + b"\r\nDownloading packages...\r\n", pending, allowed))
            self.assertIsNone(fresh_install.prompt_response(b"optional dependency [installed]\r\n", pending, allowed))

    def test_dependency_flow_uses_only_profile_confirmation_data(self):
        for profile in guest_profiles.PROFILES.values():
            guest = Mock()
            fresh_install.install_dependencies(guest, profile)
            if profile.dependency_confirmations:
                guest.run.assert_not_called()
                call = guest.answer.call_args
                self.assertEqual((call.args[0], call.kwargs["confirmations"]),
                                 ("install-host-dependencies", profile.dependency_confirmations))
                for token in ("sudo -kS", "--install-only --development", "--replace-crash-handler"):
                    self.assertIn(token, call.args[1])
            else:
                guest.answer.assert_not_called()
                guest.run.assert_called_once_with("install-host-dependencies", profile.dependency_command + " --replace-crash-handler", sudo=True)

    def test_unknown_prompt_child_is_stopped_and_receipt_and_output_survive(self):
        question = "Enter a number (default=1):"
        child = unittest.mock.MagicMock()
        child.__enter__.return_value = child
        child.stdin = io.BytesIO()
        child.poll.return_value = None
        child.returncode = None
        child.kill.side_effect = lambda: setattr(child, "returncode", -9)
        root = self.temp_dir()
        guest = fresh_install.Guest(SimpleNamespace(artifacts=root), Path("key"))
        terminal = SimpleNamespace(buffer=io.BytesIO(), flush=lambda: None)
        with patch.object(guest, "argv", return_value=["fixture-child"]), \
                patch.object(fresh_install.subprocess, "Popen", return_value=child), \
                patch.object(fresh_install.select, "select", return_value=([child.stdout], [], [])), \
                patch.object(fresh_install.os, "read", return_value=b"\x1b[1mEnter a number (default=1):\x1b[0m"), \
                patch.object(fresh_install, "time", FakeClock()), \
                patch.object(fresh_install.sys, "stdout", terminal):
            with self.assertRaisesRegex(fresh_install.Failure, "unexpected question") as caught:
                guest.answer("provider", "fixture", [])
        child.kill.assert_called_once_with()
        child.wait.assert_called_once_with()
        self.assertIn(question, str(caught.exception))
        receipt = json.loads((root / "commands.json").read_text())[0]
        self.assertFalse(receipt["timed_out"])
        self.assertNotEqual(receipt["exit_status"], 0)
        self.assertIn(question, (root / "provider.log").read_text())

    def test_real_prompt_child_receives_replies_and_is_reaped_on_excess_confirmation(self):
        marker = b":: Proceed with installation? [Y/n]"
        code = "import sys; print(':: Proceed with installation? [Y/n]', end='', flush=True); assert sys.stdin.readline() == 'y\\n'; print(':: Proceed with installation? [Y/n]', end='', flush=True); sys.stdin.readline()"
        root = self.temp_dir()
        guest = fresh_install.Guest(SimpleNamespace(artifacts=root), Path("key"))
        terminal = SimpleNamespace(buffer=io.BytesIO(), flush=lambda: None)
        with patch.object(guest, "argv", return_value=[sys.executable, "-c", code]), patch.object(fresh_install.sys, "stdout", terminal):
            with self.assertRaisesRegex(fresh_install.Failure, "more package confirmations"):
                guest.answer("native", "fixture", [], confirmations=((marker, b"y\n", 1),))
        self.assertEqual(len(guest.command_results), 1)
        self.assertNotEqual(guest.command_results[0]["exit_status"], 0)
        self.assertEqual(guest.command_results[0]["answers"], [{"prompt": marker.decode(), "bytes": 2}])
        self.assertIn("Proceed", (root / "native.log").read_text())


class ProbePrerequisiteTests(FreshInstallTestCase):
    def test_prepare_requests_only_missing_and_validates_after(self):
        for profile in guest_profiles.PROFILES.values():
            root = self.temp_dir()
            before = {profile.probe_packages[0], "installer-media", "stock"}
            after = before | set(profile.probe_packages) | {"probe-transitive"}
            backend = Mock()
            backend.installed.side_effect = [before, after]
            with patch.dict(probe_packages.BACKENDS, {profile.package_backend: backend}):
                probe_packages.prepare(make_guest(root), profile)
            targets = sorted(set(profile.probe_packages) - before)
            backend.install.assert_called_once()
            self.assertEqual(backend.install.call_args.args[1], targets)
            record = json.loads((root / "probe-prerequisites.json").read_text())
            self.assertEqual((record["added"], record["requested"]), (sorted(after - before), targets))
            self.assertNotIn("installer-media", targets)
        profile = guest_profiles.MINT
        existing = Mock(installed=Mock(return_value=set(profile.probe_packages)))
        with patch.dict(probe_packages.BACKENDS, {profile.package_backend: existing}):
            probe_packages.prepare(make_guest(self.temp_dir()), profile)
        existing.install.assert_not_called()
        absent, root = Mock(installed=Mock(return_value=set())), self.temp_dir()
        with patch.dict(probe_packages.BACKENDS, {profile.package_backend: absent}), self.assertRaisesRegex(ValueError, "remain absent"):
            probe_packages.prepare(make_guest(root), profile)
        self.assertTrue((root / "probe-prerequisites.json").exists())

    def test_probe_backend_install_and_installed_queries(self):
        guest = Mock()
        probe_packages.DpkgProbeBackend().install(guest, ["probe-binding"])
        self.assertIn("install --yes probe-binding", guest.run.call_args_list[0].args[1])
        self.assertEqual(guest.run.call_args_list[1], unittest.mock.call("portal-prerequisites-marks", "apt-mark auto probe-binding", sudo=True))
        guest.reset_mock()
        probe_packages.PacmanProbeBackend().install(guest, ["probe-binding"])
        self.assertIn("pacman --color never -Syu --needed --noconfirm probe-binding", guest.run.call_args_list[0].args[1])
        self.assertEqual(guest.run.call_args_list[1], unittest.mock.call(
            "portal-prerequisites-marks", "LC_ALL=C pacman --color never -D --asdeps -- probe-binding", sudo=True))
        guest.output.return_value = "binding:amd64\t1\tinstalled\tinstall\tok\nremoved\t1\tconfig-files\tdeinstall\tok\n"
        self.assertEqual(probe_packages.DpkgProbeBackend().installed(guest), {"binding"})
        guest.output.return_value = "binding 1.0-1\n"
        self.assertEqual(probe_packages.PacmanProbeBackend().installed(guest), {"binding"})


class ProbeCleanupTests(FreshInstallTestCase):
    def transaction(self, profile):
        def package():
            return {"version": "1", "state": "installed", **({"wanted": "install", "error": "ok"}
                    if profile.package_backend == "dpkg" else {})}
        def capture(label, packages, automatic):
            return {"label": label, "guest_profile": profile.name, "coverage": footprint.coverage(profile.package_backend, profile.name),
                    "complete": True, "errors": [], "packages": packages,
                    probe_packages.AUTOMATIC_MARKS[profile.package_backend]: {
                        name: "Dependency" if profile.package_backend == "rpm" else True for name in automatic}}
        stock = {"stock-orphan": package()}
        installer = {**stock, "installer-residue": package()}
        installed = {**installer, "probe": package(), "probe-transitive": package()}
        record = {"installed_before": sorted(installer), "installed_after": sorted(installed),
                  "added": ["probe", "probe-transitive"]}
        return (capture("before-dependencies", stock, stock), capture("after-dependencies", installer, installer),
                capture("after-probe-prerequisites", installed, installed), record, installed)

    def test_cleanup_targets_accepts_probe_additions_and_rejects_invalid(self):
        for profile in guest_profiles.PROFILES.values():
            baseline, before, installed, record, current = self.transaction(profile)
            self.assertEqual(probe_packages.cleanup_targets(profile, baseline, before, installed, record,
                             current, set(current), set()), ["probe", "probe-transitive"])
            reduced = {k: v for k, v in current.items() if k != "probe-transitive"}
            self.assertEqual(probe_packages.cleanup_targets(profile, baseline, before, installed, record,
                             reduced, set(reduced), set()), ["probe"])
            for failure in ("version", "manual", "held", "baseline", "installer", "incomplete", "record", "policy"):
                with self.subTest(profile=profile.name, failure=failure):
                    b, bef, inst, rec, cur = self.transaction(profile)
                    cur, auto, held = copy.deepcopy(cur), set(cur), set()
                    if failure == "version": cur["probe"]["version"] = "2"
                    elif failure == "manual": auto.remove("probe")
                    elif failure == "held": held.add("probe")
                    elif failure in ("baseline", "installer"): (b if failure == "baseline" else bef)["packages"]["probe"] = cur["probe"]
                    elif failure == "incomplete": bef["complete"] = False
                    elif failure == "record": rec["added"].append("foreign")
                    else: inst["coverage"]["package_backend"] = "foreign"
                    with self.assertRaises(ValueError):
                        probe_packages.cleanup_targets(profile, b, bef, inst, rec, cur, auto, held)

    def test_simulate_then_remove_exact_targets_and_retain_native_evidence(self):
        for profile in guest_profiles.PROFILES.values():
            with self.subTest(profile=profile.name):
                directory = self.temp_dir()
                baseline, before, installed, record, current = self.transaction(profile)
                write_json(directory / "probe-prerequisites.json", record)
                guest = make_guest(directory)
                backend = Mock()
                targets = ["probe", "probe-transitive"]
                remaining = {key: value for key, value in current.items() if key not in targets}
                backend.inventory.side_effect = [current, current, remaining]
                backend.reasons.side_effect = [(set(current), set()), (set(current), set()), (set(remaining), set())]
                backend.simulate.return_value = set(targets), "native simulation\n"
                with patch.dict(probe_packages.BACKENDS, {profile.package_backend: backend}):
                    probe_packages.cleanup(guest, profile, baseline, before, installed)
                backend.remove.assert_called_once_with(guest, targets)
                self.assertEqual(json.loads((directory / "probe-prerequisites-cleanup.json").read_text())["removed"], targets)
                self.assertEqual((directory / "probe-prerequisites-purge-simulation.log").read_text(), "native simulation\n")

    def test_foreign_simulation_or_concurrent_change_never_runs_removal(self):
        for profile in guest_profiles.PROFILES.values():
            for failure in ("stock-removal", "missing-target", "concurrent-change", "native-failure"):
                with self.subTest(profile=profile.name, failure=failure):
                    directory = self.temp_dir()
                    baseline, before, installed, record, current = self.transaction(profile)
                    write_json(directory / "probe-prerequisites.json", record)
                    guest = make_guest(directory)
                    backend = Mock()
                    latest = copy.deepcopy(current)
                    if failure == "concurrent-change":
                        latest["stock-orphan"]["version"] = "2"
                    backend.inventory.side_effect = [current, latest]
                    backend.reasons.return_value = set(current), set()
                    selected = {"probe", "probe-transitive"}
                    if failure == "stock-removal":
                        selected.add("stock-orphan")
                    elif failure == "missing-target":
                        selected.remove("probe")
                    backend.simulate.return_value = selected, "proposal\n"
                    if failure == "native-failure":
                        backend.simulate.side_effect = fresh_install.Failure("native transaction failed")
                    with patch.dict(probe_packages.BACKENDS, {profile.package_backend: backend}), self.assertRaises((ValueError, fresh_install.Failure)):
                        probe_packages.cleanup(guest, profile, baseline, before, installed)
                    backend.remove.assert_not_called()

    def test_native_backend_simulation_and_name_resolution(self):
        guest = Mock()
        guest.privileged_output.return_value = "Purg probe [1]\nPurg probe-transitive [1]\n"
        packages = {name: {"version": "1"} for name in ("probe", "probe-transitive")}
        selected, _ = probe_packages.DpkgProbeBackend().simulate(guest, ["probe"], packages)
        self.assertEqual(selected, set(packages))
        self.assertIn("--no-auto-remove purge -- probe", guest.privileged_output.call_args.args[0])
        guest.privileged_output.return_value = "Inst replacement [1]\nPurg probe [1]\n"
        with self.assertRaises(ValueError):
            probe_packages.DpkgProbeBackend().simulate(guest, ["probe"], packages)
        guest.privileged_output.return_value = "probe\n"
        self.assertEqual(probe_packages.PacmanProbeBackend().simulate(guest, ["probe"], packages)[0], {"probe"})
        self.assertIn("-R --print --print-format '%n'", guest.privileged_output.call_args.args[0])
        self.assertNotIn("-Rn", guest.privileged_output.call_args.args[0])
        for names in ("probe\n", "foreign\n", "--probe\n"):
            with self.subTest(names=names), self.assertRaises(ValueError):
                probe_packages.resolve_names(names, {"probe:amd64": {}, "probe:i386": {}})

    def test_probe_cleanup_failure_stops_capture_and_reboot(self):
        guest = Mock()
        guest.output.side_effect = ready_desktop_answer
        recorder = SimpleNamespace(baseline={}, probe_before={}, probe_transaction={}, capture=Mock())
        with patch.object(probe_packages, "cleanup", side_effect=ValueError("unsafe proposal")), \
                self.assertRaisesRegex(fresh_install.Failure, "unsafe proposal"):
            fresh_install.uninstall_stages(guest, recorder, lambda name, action: action(),
                                           lambda label: self.fail("reboot after failed probe cleanup"))
        # Only the product's own removal evidence precedes the failed cleanup.
        self.assertEqual([call.args[0] for call in recorder.capture.call_args_list], ["after-system-uninstall"])
        self.assertEqual([call.args[0] for call in guest.run.call_args_list],
                         ["stop-before-uninstall", "uninstall", "user-purge"])


class ServiceProbeTests(FreshInstallTestCase):
    def test_media_evidence_keeps_bounded_owned_log_tails_without_following_links(self):
        import service_probe
        runtime = self.temp_dir()
        directory = runtime / "seeddesk-portal-media"
        self.assertIn("error", service_probe.media_evidence(str(runtime)))
        directory.mkdir(mode=0o700)
        body = "old" * 10000 + "latest"
        write_tree(runtime, {
            "seeddesk-portal-media/capture-1-producer.log": body,
            "seeddesk-portal-media/capture-1-producer.log.1": "previous",
            "foreign": "do not collect",
            "seeddesk-portal-media/unrelated": "do not collect",
        })
        (directory / "capture-2-daemon.log").symlink_to(runtime / "foreign")
        os.mkfifo(directory / "capture-2-session-manager.log")
        evidence = service_probe.media_evidence(str(runtime))
        self.assertNotIn("unrelated", evidence["logs"])
        self.assertEqual(evidence["logs"]["capture-1-producer.log"],
                         {"bytes": len(body), "tail": body[-16384:], "truncated": True})
        self.assertEqual(evidence["logs"]["capture-1-producer.log.1"]["tail"], "previous")
        self.assertIn("error", evidence["logs"]["capture-2-daemon.log"])
        self.assertIn("error", evidence["logs"]["capture-2-session-manager.log"])
        directory.chmod(0o755)
        self.assertIn("private launch directory", service_probe.media_evidence(str(runtime))["error"])
        directory.chmod(0o700)
        for number in range(3, 30):
            atomic_file.write_text(directory / f"capture-{number}-daemon.log", "diagnostic")
        bounded = service_probe.media_evidence(str(runtime))
        self.assertEqual(len(bounded["logs"]), 18)
        self.assertTrue(bounded["truncated"])
        with patch.object(service_probe.os, "getuid", return_value=os.getuid() + 1):
            self.assertIn("private launch directory", service_probe.media_evidence(str(runtime))["error"])

    def test_private_bus_endpoint_and_observed_process_birth(self):
        import service_probe
        private = "unix:path=/run/user/1000/seeddesk/bus/dbus-A1,guid=cafe"
        process = self.temp_dir()
        # Process name deliberately contains spaces and a closing parenthesis.
        atomic_file.write_text(process / "stat", "41 (test ) name) " + " ".join(["0"] * 19 + ["789"]))
        self.patch_object(service_probe, "Path", return_value=process)
        refused = ("", "unix:path=/run/user/1000/bus", "unix:path=/run/user/1000/seeddesk/bus",
                   "unix:path=/run/user/1001/seeddesk/bus/dbus-A1", "unix:abstract=/tmp/dbus-B2;" + private,
                   "unix:path=/run/user/1000/bus;" + private,
                   private + ";unix:abstract=/tmp/dbus-B2,guid=beef",
                   private + ";unix:path=/tmp/dbus-B2,guid=beef")
        for address in (private, *refused):
            with self.subTest(address=address):
                atomic_file.write_text(process / "environ", f"DBUS_SESSION_BUS_ADDRESS={address}\0"
                                       "XDG_RUNTIME_DIR=/run/seeddesk/applications/probe\0UNRELATED_SECRET=hidden\0")
                with patch.object(Path, "stat", return_value=SimpleNamespace(st_uid=1000)):
                    if address == private:
                        self.assertEqual(service_probe.application_environment(41, 789, 1000)["DBUS_SESSION_BUS_ADDRESS"], address)
                    else:
                        with self.assertRaisesRegex(ValueError, "private SeedDesk bus") as failed:
                            service_probe.application_environment(41, 789, 1000)
                        self.assertTrue(repr(address) in str(failed.exception) and "hidden" not in str(failed.exception))
        atomic_file.write_text(process / "environ", f"DBUS_SESSION_BUS_ADDRESS={private}\0XDG_RUNTIME_DIR=/run/seeddesk/applications/1-terminal\0")
        with patch.object(Path, "stat", return_value=SimpleNamespace(st_uid=1000)):
            for ticks, uid in ((790, 1000), (789, 999)):
                with self.assertRaisesRegex(ValueError, "changed"):
                    service_probe.application_environment(41, ticks, uid)

    def test_environment_is_retained_even_when_document_services_fail(self):
        directory = self.temp_dir()
        environment = {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/seeddesk/bus/dbus-A1",
                       "XDG_RUNTIME_DIR": "/run/seeddesk/applications/probe"}
        process = {"pid": 41, "start_ticks": 789}
        guest = make_guest(directory)
        guest.output.side_effect = ready_desktop_answer
        def run(name, command, **options):
            if name == "application-environment":
                atomic_file.write_text(directory / (name + ".log"), json.dumps(environment) + "\n")
            else:
                raise fresh_install.Failure("document services failed")
        guest.run.side_effect = run
        with patch.object(fresh_install, "wait_until", side_effect=lambda machine, what, probe, *args: probe()), \
                patch.object(fresh_install.desktop_checks, "launched_process", return_value=process), \
                self.assertRaisesRegex(fresh_install.Failure, "document services failed"):
            fresh_install.application_services(guest, {8})
        evidence = json.loads((directory / "application-services.json").read_text())
        self.assertEqual(evidence, {"window_ids": [8], "process": process, "environment": environment, "documents": "pending"})
        self.assertEqual(guest.run.call_args_list[0].args[0], "application-environment")
        invocation = guest.run.call_args_list[1]
        command = shlex.split(invocation.args[1])
        self.assertEqual(command[:10], ["nsenter", "--target", "41", "--mount", "--",
                                        "runuser", "--user", "seedtest", "--", "python3"])
        self.assertEqual(command[command.index("--pid") + 1], "41")
        self.assertEqual(command[command.index("--start-ticks") + 1], "789")
        self.assertTrue(invocation.kwargs["sudo"])

    def test_document_entrypoint_requires_the_live_app_namespace_before_portal_calls(self):
        import service_probe
        address = "unix:path=/run/user/1000/seeddesk/bus/dbus-A1"
        runtime = "/run/seeddesk-spawner/launches/123/runtime"
        environment = {"DBUS_SESSION_BUS_ADDRESS": address, "XDG_RUNTIME_DIR": runtime}
        for mode in ("success", "foreign-address", "foreign-runtime", "wrong-namespace", "changed-birth"):
            with self.subTest(mode=mode):
                observed = dict(environment)
                if mode == "foreign-address":
                    observed["DBUS_SESSION_BUS_ADDRESS"] = address.replace("dbus-A1", "dbus-B2")
                if mode == "foreign-runtime":
                    observed["XDG_RUNTIME_DIR"] = runtime.replace("/123/", "/456/")
                observations = [observed, ValueError("the process birth changed")] if mode == "changed-birth" else [observed, observed]
                namespaces = ["mnt:[123]", "mnt:[456]" if mode == "wrong-namespace" else "mnt:[123]"]
                arguments = ["service_probe.py", "documents", "--pid", "41", "--start-ticks", "789",
                             "--address", address, "--runtime", runtime, "--state", "/var/tmp/probe/document.json"]
                with patch.object(service_probe, "application_environment", side_effect=observations) as checked, \
                        patch.object(service_probe.os, "getuid", return_value=1000), \
                        patch.object(service_probe.os, "readlink", side_effect=namespaces), \
                        patch.object(service_probe, "documents", return_value={"document_exported": True}) as portal, \
                        patch.object(sys, "argv", arguments), patch("sys.stdout", new_callable=io.StringIO) as output:
                    if mode == "success":
                        self.assertEqual(service_probe.main(), 0)
                        portal.assert_called_once_with(address, runtime, Path("/var/tmp/probe"), application_pid=41)
                        evidence = json.loads(output.getvalue().splitlines()[-1])
                        self.assertEqual(evidence, {"document_exported": True, "application_pid": 41,
                                                   "application_start_ticks": 789, "mount_namespace": "mnt:[123]"})
                        self.assertEqual(checked.call_count, 2)
                    else:
                        with self.assertRaises(ValueError):
                            service_probe.main()
                        portal.assert_not_called()
                    checked.assert_any_call(41, 789, 1000)

    def test_document_round_trip_checks_exact_bytes_and_cleans_up_on_failure(self):
        import service_probe
        identities = {"underscore": "k05_kneTz1qz4xh64WKkDw", "hyphen": "abc-123",
                      "empty-id": "", "unsafe-id": "../escape", "oversized-id": "x" * 256}
        for mode in ("success", "underscore", "hyphen", "empty-id", "unsafe-id", "oversized-id",
                     "wrong-mount", "wrong-bytes", "add-failure"):
            with self.subTest(mode=mode):
                root = self.temp_dir()
                runtime, directory = root / "runtime", root / "probe"
                directory.mkdir()
                exported = []
                def add(fd, reuse, persistent, **kwargs):
                    self.assertFalse(reuse)
                    self.assertFalse(persistent)
                    if mode == "add-failure":
                        raise RuntimeError("Add refused")
                    identity = identities.get(mode, "123abc")
                    if mode in ("empty-id", "unsafe-id", "oversized-id"):
                        return identity
                    original = Path(os.readlink(f"/proc/self/fd/{fd}"))
                    destination = runtime / "doc" / identity / original.name
                    destination.parent.mkdir(parents=True)
                    atomic_file.write_bytes(destination, b"wrong" if mode == "wrong-bytes" else os.pread(fd, 4096, 0))
                    exported.append(destination)
                    return identity
                portal = Mock()
                portal.GetMountPoint.return_value = os.fsencode(root / "wrong" if mode == "wrong-mount" else runtime / "doc") + b"\0"
                portal.Add.side_effect = add
                portal.Delete.side_effect = lambda identity, **kwargs: [path.unlink() for path in exported]
                bus = Mock()
                bindings = SimpleNamespace(bus=SimpleNamespace(BusConnection=Mock(return_value=bus)),
                                           Interface=Mock(return_value=portal), types=SimpleNamespace(UnixFd=lambda fd: fd))
                modules = {"dbus": bindings, "dbus.mainloop": SimpleNamespace(),
                           "dbus.mainloop.glib": SimpleNamespace(DBusGMainLoop=Mock())}
                with patch.dict(sys.modules, modules), patch("sys.stdout", new_callable=io.StringIO) as output:
                    if mode in ("success", "underscore", "hyphen"):
                        self.assertTrue(service_probe.documents("private", str(runtime), directory)["document_exported"])
                    else:
                        with self.assertRaises(RuntimeError):
                            service_probe.documents("private", str(runtime), directory)
                    if mode in identities:
                        events = [json.loads(line) for line in output.getvalue().splitlines()]
                        self.assertEqual(next(event["reply"] for event in events if event["stage"] == "add-reply"), repr(identities[mode]))
                self.assertEqual(list(directory.iterdir()), [])
                bus.close.assert_called_once()
                if mode in ("success", "underscore", "hyphen", "wrong-bytes"):
                    portal.Delete.assert_called_once_with(identities.get(mode, "123abc"), timeout=30)
                else:
                    portal.Delete.assert_not_called()

    def test_document_mount_and_directory_evidence_bounds(self):
        import service_probe
        table, point = self.temp_dir() / "mountinfo", "/runtime/a b/doc"
        row = r"42 31 0:77 / /runtime/a\040b/doc rw,nosuid - fuse.portal portal rw,user_id=1000"
        atomic_file.write_text(table, row + "\n41 31 0:78 / /runtime/other/doc rw - fuse.portal portal rw\n")
        self.patch_object(service_probe, "Path", return_value=table)
        self.assertEqual(service_probe.mount_evidence(point, "self"), {"fuse": True, "matches": [row], "complete": True})
        self.assertEqual(service_probe.mount_evidence("/runtime/doc", "self"), {"fuse": False, "matches": [], "complete": True})
        atomic_file.write_text(table, row + "\n" + "x" * (2 * 1024 * 1024))
        self.assertFalse(service_probe.mount_evidence(point, "41")["complete"])
        visited = []
        def entries():
            for index in range(1000):
                visited.append(index)
                yield SimpleNamespace(name=f"entry-{index}")
        with patch.object(service_probe.os, "scandir") as scan:
            scan.return_value.__enter__.return_value = entries()
            result = service_probe.directory_evidence(Path("/runtime/doc"))
        self.assertEqual((result["truncated"], len(result["entries"]), len(visited)), (True, 64, 65))

    def test_document_owner_evidence_records_the_bus_owner_and_installed_version(self):
        import service_probe
        import stat
        control = Mock()
        control.GetNameOwner.return_value = ":1.23"
        control.GetConnectionUnixProcessID.return_value = 123
        properties = Mock()
        properties.Get.return_value = 5
        bindings = SimpleNamespace(Interface=lambda object, interface: control if interface == "org.freedesktop.DBus" else properties)
        metadata = SimpleNamespace(st_mode=stat.S_IFREG | 0o755, st_uid=0)
        def version(command, **options):
            self.assertEqual(command, ["/usr/lib/xdg-document-portal", "--version"])
            options["stdout"].write(b"xdg-document-portal 1.22.1\n")
            return SimpleNamespace(returncode=0)
        with patch.object(service_probe.os, "readlink", return_value="/usr/lib/xdg-document-portal"), \
                patch.object(service_probe.Path, "stat", return_value=metadata), \
                patch.object(service_probe.subprocess, "run", side_effect=version) as run:
            evidence = service_probe.document_owner_evidence(Mock(), bindings)
            self.assertEqual(evidence, {"unique_name": ":1.23", "pid": 123, "executable": "/usr/lib/xdg-document-portal",
                                       "interface_version": "5", "executable_version": "xdg-document-portal 1.22.1\n", "version_exit_status": 0})
            run.assert_called_once()
            run.reset_mock()
            metadata.st_mode |= 0o002
            self.assertIn("version_error", service_probe.document_owner_evidence(Mock(), bindings))
            run.assert_not_called()


class DiagnosticExecutionTests(FreshInstallTestCase):
    def test_chat_routes_every_option_as_a_separate_argument(self):
        environment = {
            "SEEDDESK_MUTATOR_WORKTREE": str(fresh_install.ROOT),
            "SEEDDESK_MUTATOR_BUILD_CLIENT": "/trusted/client",
            "SEEDDESK_MUTATOR_BUILD_SOCKET": "/private/socket",
            "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "test-double",
        }
        words = ["--distro", "arch", "--cache", "/large disk/seeddesk-fresh-install", "run",
                 "--revision", "literal-$(value)", "--keep"]
        self.patch_dict(os.environ, environment, clear=True)
        call = self.patch_object(fresh_install.subprocess, "call", return_value=9)
        self.assertEqual(fresh_install.main(words), 9)
        self.assertEqual(call.call_args.args[0], ["/trusted/client", "--seeddesk-mutator-fresh-install-client", *words])
        self.assertEqual(call.call_args.kwargs["cwd"], fresh_install.ROOT)

    def test_host_keeps_high_priority_but_broker_uses_the_chat_class(self):
        import inspect
        host_priority = (fresh_install.execution.sds.APP_TIER_MUTATOR, fresh_install.execution.sds.TIER_HIGH_PRIORITY)
        real_signature = inspect.signature(fresh_install.execution.sds.run_adhoc)
        for environment, expected_priority in [({}, host_priority), ({"SEEDDESK_MUTATOR_WORKTREE": str(fresh_install.ROOT),
                "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1", "SEEDDESK_ISOLATED_VALIDATION": "1"}, None),
                # A caller naming its own priority, as the Release Gate's checks do, keeps it.
                ({"SEEDDESK_SDSCHEDULER_PRIORITY": "0,-150"}, None)]:
            with admitted_sds(env=environment) as (call, _):
                self.assertEqual(fresh_install.main(["control", "--keep"]), 0)
                real_signature.bind(*call.call_args.args, **call.call_args.kwargs)
                self.assertEqual(call.call_args.kwargs["priority"], expected_priority)
                self.assertEqual(call.call_args.kwargs["kind"], "vm")
                self.assertEqual(call.call_args.kwargs["history_key"], "fresh-install-mint-control")
                self.assertIn("--admitted", shlex.split(call.call_args.args[1]))

    def test_sds_history_key_distinguishes_repeatable_workloads_and_omits_variable_ones(self):
        key_pattern = r"\A[a-z0-9][a-z0-9._-]{0,63}\Z"
        repeatable = [
            (["--distro", "mint", "run", "--revision", "HEAD", "--footprint", "--footprint-reboot", "--uninstall"],
             "fresh-install-mint-run-uninstall"),
            (["--distro", "arch", "run", "--revision", "HEAD", "--footprint", "--footprint-reboot", "--uninstall"],
             "fresh-install-arch-run-uninstall"),
            (["--distro", "ubuntu", "run", "--revision", "HEAD", "--footprint", "--footprint-reboot", "--uninstall"],
             "fresh-install-ubuntu-run-uninstall"),
            (["--distro", "arch", "--audio-provider", "pulseaudio", "run", "--validated", "--footprint"],
             "fresh-install-arch-pulseaudio-run-validated-footprint"),
            (["--distro", "arch", "run", "--answer-prompt"], "fresh-install-arch-run-prompt"),
            (["--distro", "arch", "run", "--installed-recovery"], "fresh-install-arch-run-recovery"),
            (["--distro", "arch", "run", "--update-notices"], "fresh-install-arch-run-updates"),
            (["--distro", "arch", "run", "--footprint", "--footprint-reboot"],
             "fresh-install-arch-run-footprint-reboot"),
            (["--distro", "arch", "packages", "--required-proxy"], "fresh-install-arch-packages-proxy"),
            (["--distro", "arch", "base", "--rebuild"], "fresh-install-arch-base"),
            (["--distro", "arch", "develop", "--discovery", "--reverse-distro", "fedora"],
             "fresh-install-arch-develop-discovery-reverse-fedora"),
        ]
        for argv, expected_key in repeatable:
            with self.subTest(argv=argv), admitted_sds(env={}) as (call, _):
                self.assertEqual(fresh_install.main(argv), 0)
                self.assertEqual(call.call_args.kwargs.get("history_key"), expected_key)
                self.assertRegex(expected_key, key_pattern)

        variable = [
            ["clean"],
            ["--distro", "arch", "base"],
            ["--distro", "arch", "run", "--cpus", "2"],
            ["--distro", "arch", "run", "--memory-mib", "4096"],
            ["--distro", "mint", "control", "--idle-seconds", "60"],
            ["--distro", "arch", "develop", "--session-budget-seconds", "600"],
            ["--distro", "arch", "develop", "--diagnostic-job", "tests-root-lib-seeddesk"],
            ["--distro", "arch", "inspect", "--source-artifacts", "/tmp/nonexistent-source"],
        ]
        for argv in variable:
            with self.subTest(argv=argv), admitted_sds(env={}) as (call, _):
                self.assertEqual(fresh_install.main(argv), 0)
                self.assertNotIn("history_key", call.call_args.kwargs)

    def test_artifact_names_are_unique_and_an_explicit_directory_is_never_reused(self):
        root = self.temp_dir()
        first = fresh_install.execution.artifacts_for(root, "control")
        second = fresh_install.execution.artifacts_for(root, "control")
        self.assertNotEqual(first, second)
        chosen = root / "supervisor" / "suite"
        self.assertEqual(fresh_install.execution.artifacts_for(root, "base", chosen), chosen)
        with self.assertRaises(FileExistsError):
            fresh_install.execution.artifacts_for(root, "run", chosen)

    def test_disk_admission_combines_shared_filesystems_and_checks_distinct_ones(self):
        execution = fresh_install.execution
        for shared in (True, False):
            cache, artifacts = Mock(), Mock()
            cache.stat.return_value.st_dev = 1
            artifacts.stat.return_value.st_dev = 1 if shared else 2
            with patch.object(execution.shutil, "disk_usage", return_value=SimpleNamespace(free=151 * execution.GIB)):
                measured = execution.disk_preflight(cache, artifacts, "run", 150)
            self.assertEqual([entry["required_bytes"] // execution.GIB for entry in measured], [151] if shared else [1, 150])
            with patch.object(execution.shutil, "disk_usage", return_value=SimpleNamespace(free=39 * execution.GIB)):
                with self.assertRaisesRegex(RuntimeError, "GiB free; fresh-install"):
                    execution.disk_preflight(cache, artifacts, "control", 40)

        # Shared cache on a tighter filesystem (e.g. 187 GiB free) passes upgrade (200 GiB) when working lies on a larger disk.
        cache, artifacts, working = Mock(), Mock(), Mock()
        cache.stat.return_value.st_dev = 10
        artifacts.stat.return_value.st_dev = 20
        working.stat.return_value.st_dev = 20
        free_by_path = {cache: 187 * execution.GIB, artifacts: 1700 * execution.GIB, working: 1700 * execution.GIB}
        with patch.object(execution.shutil, "disk_usage", side_effect=lambda p: SimpleNamespace(free=free_by_path[p])):
            measured = execution.disk_preflight(cache, artifacts, "upgrade", 200, working=working)
        self.assertEqual([entry["required_bytes"] // execution.GIB for entry in measured], [1, 201])
        free_by_path[working] = free_by_path[artifacts] = 200 * execution.GIB
        with patch.object(execution.shutil, "disk_usage", side_effect=lambda p: SimpleNamespace(free=free_by_path[p])):
            with self.assertRaisesRegex(execution.HostUnavailable, "200\\.0 GiB free; fresh-install upgrade needs 201 GiB"):
                execution.disk_preflight(cache, artifacts, "upgrade", 200, working=working)

    def test_admitted_run_places_working_disk_on_chosen_cache_part_and_cleans_all_parts(self):
        execution = fresh_install.execution
        root = self.temp_dir()
        shared_cache = root / "shared-cache"
        parts_root = root / "cache-parts"
        disk_a = parts_root / "aaaa1111aaaa1111"
        disk_b = parts_root / "bbbb2222bbbb2222"
        for directory in (shared_cache, disk_a, disk_b):
            directory.mkdir(parents=True)

        stopped_a = disk_a / "working" / "old-a"
        kept_a = disk_a / "working" / "kept-a"
        stopped_b = disk_b / "working" / "old-b"
        live_b = disk_b / "working" / "live-b"
        stopped_legacy = shared_cache / "working" / "old-legacy"
        for run_dir, keep in ((stopped_a, False), (kept_a, True), (stopped_b, False),
                              (live_b, False), (stopped_legacy, False)):
            run_dir.mkdir(parents=True)
            summary = root / "reports" / run_dir.name / "summary.json"
            summary.parent.mkdir(parents=True)
            execution.report(summary, mode="run", profile="mint", verdict="running", status=None, started="s", keep=keep)
            write_json(run_dir / ".attempt.json", {
                "schema_version": execution.SCHEMA_VERSION, "summary": str(summary), "keep": keep,
            })
            (run_dir / ".run.lock").touch()
            atomic_file.write_bytes(run_dir / "guest.qcow2", b"disk")

        env = {
            "SDSCHEDULER_CACHE_DIR": str(shared_cache),
            "SDSCHEDULER_CACHE_PARTS_DIR": str(parts_root),
            "SDSCHEDULER_CACHE_DISK_DIR": str(disk_b),
        }
        seen: dict[str, Path] = {}

        def fake_run(arguments):
            seen["cache"] = arguments.cache
            seen["working"] = arguments.working_directory
            return 0

        report = root / "current-report"
        with admitted_main_env(env=env, run_side_effect=fake_run, extra=(execution.run_lease(live_b),)):
            status = fresh_install.main(["--admitted", "--artifacts", str(report), "run"])
        self.assertEqual(status, 0)
        self.assertEqual(seen["cache"], shared_cache / "images")
        self.assertEqual(seen["working"], (disk_b / "working" / report.name).resolve())
        result = json.loads((report / "summary.json").read_text())
        self.assertEqual(result["working_directory"], str((disk_b / "working" / report.name).resolve()))
        self.assertFalse((stopped_a / "guest.qcow2").exists())
        self.assertFalse((stopped_b / "guest.qcow2").exists())
        self.assertFalse((stopped_legacy / "guest.qcow2").exists())
        self.assertTrue((kept_a / "guest.qcow2").is_file())
        self.assertTrue((live_b / "guest.qcow2").is_file())

        # Without SDSCHEDULER_CACHE_DISK_DIR (older SDScheduler), fall back to shared cache working/.
        fallback_report = root / "fallback-report"
        with admitted_main_env(env={"SDSCHEDULER_CACHE_DIR": str(shared_cache)}, run_side_effect=fake_run):
            status = fresh_install.main(["--admitted", "--artifacts", str(fallback_report), "run"])
        self.assertEqual(status, 0)
        self.assertEqual(seen["working"], (shared_cache / "working" / fallback_report.name).resolve())

    def test_terminal_machine_reports_image_usage_and_admission_guard(self):
        execution = fresh_install.execution
        with patch.dict(os.environ, {}, clear=True), self.assertRaisesRegex(RuntimeError, "live SDScheduler placement"):
            execution.require_admission()
        with patch.dict(os.environ, {"SEEDDESK_SDSCHEDULER_PLACED": "1"}, clear=True):
            execution.require_admission()
        for failure in (None, RuntimeError("not enough disk space")):
            root, report = self.temp_dir(), None
            report = root / "report"
            with admitted_main_env(disk_preflight_side_effect=failure, patch_run=False, patch_base=True) as env:
                status = fresh_install.main(["--admitted", "--cache", str(root / "cache"), "--artifacts", str(report), "base"])
            res = json.loads((report / "summary.json").read_text())
            self.assertEqual((status, res["schema_version"], res["mode"], res["profile"], res["verdict"], res["exit_status"], res["steps"], env.base.call_count),
                             (1 if failure else 0, 1, "base", "mint", "failed" if failure else "passed", status, [], 0 if failure else 1))
            self.assertIsNotNone(res["finished_at"])
        usage = {"base_image": {"apparent_bytes": 8192, "allocated_bytes": 4096}}
        for mode in ("base", "control", "run"):
            root = self.temp_dir()
            report = root / "report"
            with admitted_main_env(patch_base=True, extra=(patch.object(execution, "disk_usage", return_value=usage),)):
                measure = execution.disk_usage
                self.assertEqual(fresh_install.main(["--admitted", "--cache", str(root / "cache"), "--artifacts", str(report), mode]), 0)
            res = json.loads((report / "summary.json").read_text())
            self.assertEqual((res["disk_usage"], res["verdict"], measure.call_args.args[0]["guest_image"]),
                             (usage, "passed", report / "guest.qcow2"))

    def test_cleanup_respects_run_leases_keep_and_symlinks_and_marks_interruption(self):
        execution = fresh_install.execution
        root = self.temp_dir()
        stopped = execution.artifacts_for(root, "control")
        active = execution.artifacts_for(root, "control")
        kept = execution.artifacts_for(root, "control")
        for directory in (stopped, active, kept):
            (directory / ".run.lock").touch()
            write_tree(directory, {**dict.fromkeys(execution.WORKING_DISK_FILES, b"guest disk"), "serial.log": "evidence"})
            execution.report(directory / "summary.json", mode="control", profile="mint", verdict="running",
                             status=None, started="start", keep=directory == kept)
        with execution.run_lease(active):
            execution.cleanup_stopped(root)
            self.assertTrue((active / "guest.qcow2").is_file())
            self.assertEqual(json.loads((active / "summary.json").read_text())["verdict"], "running")
        for name in execution.WORKING_DISK_FILES:
            self.assertFalse((stopped / name).exists())
            self.assertTrue((kept / name).exists())
        self.assertEqual(json.loads((stopped / "summary.json").read_text())["verdict"], "interrupted")
        self.assertTrue((stopped / "serial.log").is_file())
        # Payload links are never removed or followed.
        (stopped / "guest.qcow2").symlink_to(active / "guest.qcow2")
        execution.cleanup_stopped(root)
        self.assertTrue((stopped / "guest.qcow2").is_symlink())


class ArchStockChurnTests(FootprintTestCase):
    default_profile = "arch"

    def pair(self, label="after-control-idle", **kwargs):
        before, after = self.snapshot("before-dependencies"), self.snapshot(label)
        before["users"]["seedtest"] = after["users"]["seedtest"] = {"uid": 1000, "gid": 1000}
        return before, after

    def feedback_pair(self, content):
        before, after = self.pair("after-uninstall-reboot")
        for data in (before, after):
            data["packages"].update({name: {"state": "installed", "version": version}
                                     for name, version in footprint.PLASMA_FEEDBACK_PACKAGES.items()})
            data["files"][footprint.PLASMA_FEEDBACK_AUTOSTART] = file_record()
        after["files"][footprint.PLASMA_FEEDBACK_DIRECTORY] = dir_record(uid=1000, gid=1000)
        after["files"][footprint.PLASMA_FEEDBACK_FILE] = content_record(content, uid=1000, gid=1000)
        return before, after

    def test_plasma_feedback_requires_only_the_exact_bounded_timestamp_and_stock_writer(self):
        content = r"[UserFeedback]" + "\n" + r"LastEncouragement=@DateTime(\0\0\0\x10\0\0\0\0\0\0%\x8e\x8a\x4!\x9e\xf6\0)" + "\n"
        for text in (content, content.replace(r"\xf6", r"\xa")):
            self.assertPasses(*self.feedback_pair(text))
        for text in (content + "Enabled=true\n", content + "[Other]\n", content.replace("LastEncouragement", "LastSubmission"),
                     content.replace("UserFeedback", "Other"), content.replace(r"\x10", "bad"),
                     content.replace(r"\xf6", "a" * 300), content.replace(r"\xf6", "é")):
            self.assertFails(*self.feedback_pair(text))
        for field, value in (("uid", 0), ("gid", 0), ("mode", "0600"), ("type", "symlink"), ("size", 1),
                             ("sha256", "wrong"), ("error", "read failed"), ("content_evidence", "")):
            before, after = self.feedback_pair(content)
            after["files"][footprint.PLASMA_FEEDBACK_FILE][field] = value
            self.assertFails(before, after)
        for mutate in (
            lambda b, a: a["files"][footprint.PLASMA_FEEDBACK_DIRECTORY].update(mode="0700"),
            lambda b, a: a["files"].update({footprint.PLASMA_FEEDBACK_DIRECTORY + "/unknown": file_record(uid=1000, gid=1000)}),
            lambda b, a: a["files"][footprint.PLASMA_FEEDBACK_AUTOSTART].update(sha256="changed"),
        ):
            before, after = self.feedback_pair(content)
            mutate(before, after)
            self.assertFails(before, after)
        for name in footprint.PLASMA_FEEDBACK_PACKAGES:
            before, after = self.feedback_pair(content)
            del before["packages"][name]
            self.assertFails(before, after)

    def test_plasma_feedback_accepts_the_quotes_qt_writes_and_no_others(self):
        def content(milliseconds, quote=""):
            return ("[UserFeedback]\nLastEncouragement=" + quote
                    + r"@DateTime(\0\0\0\x10\0\0\0\0\0\0%\x8e\xd1" + milliseconds + r"\0)" + quote + "\n")
        # The first is what a real Arch guest recorded. Qt quotes a value holding a literal ; , or =
        for quoted in (r"\x3;\x16\x12", r"\x3,\x16\x12", r"\x3\x16=\x12", r"\x3;\"\x12"):
            self.assertPasses(*self.feedback_pair(content(quoted, '"')))
            self.assertFails(*self.feedback_pair(content(quoted)))
        # It writes every other byte bare: escaped, as a hexadecimal digit after an escape, or as itself.
        for bare in (r"\x4!\x9e\xf6", r"\x3\x61\xff\x12", r"\x3\"\\\n", r"\x3 ~G"):
            self.assertPasses(*self.feedback_pair(content(bare)))
            self.assertFails(*self.feedback_pair(content(bare, '"')))
        good = content(r"\x3;\x16\x12", '"')
        for text in (good.replace('="', "="), good.replace(')"', ")"), good.replace('"', "'"),
                     content(r'\x3;"\x12', '"'), content(r"\x3;\x16", '"'), content(r"\x3;\x16\x12\x12", '"'),
                     content(r"\x3;\q\x12", '"'), content(r"\0a;\x12", '"'), good + "Enabled=true\n"):
            self.assertFails(*self.feedback_pair(text))

    def test_pickup_timeout_requires_exact_result_and_unchanged_baseline_unit(self):
        before, after = self.pair()
        unit = "drkonqi-coredump-pickup.service"
        for data in (before, after):
            data["files"][footprint.DRKONQI_UNIT] = file_record()
            data["global_user_units"][unit] = {"state": "disabled", "preset": "enabled"}
        before["runtime_user_units"][unit] = {"load": "loaded", "active": "active", "sub": "running"}
        after["runtime_user_units"][unit] = {"load": "loaded", "active": "failed", "sub": "failed", "result": "timeout"}
        self.assertPasses(before, after)
        for result in ("exit-code", "signal", None):
            after["runtime_user_units"][unit]["result"] = result
            self.assertFails(before, after)
        after["runtime_user_units"][unit]["result"] = "timeout"
        after["files"][footprint.DRKONQI_UNIT] = file_record(sha256="changed")
        self.assertFails(before, after)
        after["files"][footprint.DRKONQI_UNIT] = file_record()
        del before["global_user_units"][unit]
        self.assertFails(before, after)
        before["global_user_units"][unit] = after["global_user_units"][unit]
        after["runtime_user_units"]["another.service"] = after["runtime_user_units"].pop(unit)
        self.assertFails(before, after)

    def test_qt_cache_shapes_accept_user_caches_and_refuse_neighbours_or_permissions(self):
        paths = ("/home/seedtest/.cache/kscreenlocker_greet",
                 "/home/seedtest/.cache/kscreenlocker_greet/_qt_QGfxShaderBuilder_6.11.2",
                 "/home/seedtest/.cache/kscreenlocker_greet/_qt_QGfxShaderBuilder_6.11.2/" + "a" * 40 + ".qsb",
                 "/home/seedtest/.cache/plasmashell/qtpipelinecache-x86_64-little_endian-lp64/qqpc_opengl")
        for path in paths:
            before, after = self.pair()
            leaf = path.endswith((".qsb", "/qqpc_opengl"))
            record = file_record(uid=1000, gid=1000, type="file" if leaf else "directory", mode="0644" if leaf else "0755")
            after["files"][path] = record
            if leaf:
                after["package_owners"][path] = {"package": None}
            self.assertPasses(before, after)
            for field, value in (("uid", 0), ("mode", "0777"), ("type", "symlink")):
                after["files"][path] = {**record, field: value}
                self.assertFails(before, after)
            after["files"] = {path + "/unexpected": record}
            self.assertFails(before, after)

    def test_plasma_existing_files_require_same_owner_mode_and_regular_type(self):
        for path in footprint.ARCH_EXISTING_DESKTOP_FILES:
            before, after = self.pair()
            before["files"][path] = file_record(uid=1000, gid=1000)
            after["files"][path] = file_record(uid=1000, gid=1000, sha256="new")
            self.assertPasses(before, after)
            after["files"][path]["mode"] = "0600"
            self.assertFails(before, after)
            del before["files"][path]
            self.assertFails(before, after)

    def test_plasma_bluedevil_config_requires_unchanged_kded_plugin_and_private_small_file(self):
        plugin = footprint.BLUEDEVIL_KDED_PLUGIN
        config = footprint.BLUEDEVIL_CONFIG
        before, after = self.pair()
        self.set_both(before, after, "files", plugin, file_record(mode="0755"))
        after["files"][config] = file_record(uid=1000, gid=1000, mode="0600", size=28, sha256="bt1")
        self.assertPasses(before, after)
        # Existing file updated with unchanged owner/mode also passes.
        before["files"][config] = file_record(uid=1000, gid=1000, mode="0600", size=28, sha256="bt0")
        self.assertPasses(before, after)
        # Removal, wrong metadata, oversized content, or missing/changed plugin must fail.
        for mutate in (
            lambda b, a: a["files"].pop(config),
            lambda b, a: a["files"][config].update(mode="0644"),
            lambda b, a: a["files"][config].update(uid=0),
            lambda b, a: a["files"][config].update(size=0),
            lambda b, a: a["files"][config].update(size=4096),
            lambda b, a: a["files"][plugin].update(sha256="changed"),
            lambda b, a: (b["files"].pop(plugin), a["files"].pop(plugin)),
        ):
            b, a = copy.deepcopy(before), copy.deepcopy(after)
            mutate(b, a)
            self.assertFails(b, a)

    def test_stock_helpers_require_unchanged_activation_file_and_healthy_runtime(self):
        for helper in footprint.ARCH_DBUS_HELPERS:
            before, after = self.pair()
            source = "/usr/share/dbus-1/system-services/" + helper + ".service"
            self.set_both(before, after, "files", source, file_record())
            unit = "dbus-:1.2-" + helper + "@0.service"
            after["runtime_system_units"][unit] = {"load": "loaded", "active": "active", "sub": "running"}
            after["system_units"][unit] = {"state": "transient", "preset": "-"}
            self.assertPasses(before, after)
            after["runtime_system_units"][unit]["active"] = "failed"
            self.assertUnexpectedCount(before, after, 2)
            after["runtime_system_units"][unit]["active"] = "active"
            # A helper that exits between the two listings of one capture leaves only its file-list entry.
            exited = copy.deepcopy(after)
            del exited["runtime_system_units"][unit]
            self.assertUnexpectedKeys(before, exited, {unit})
            exited["boot_id"] = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
            self.assertPasses(before, exited)
            self.assertUnexpectedKeys({**exited, "label": before["label"], "boot_id": before["boot_id"]},
                                      {**before, "label": after["label"], "boot_id": exited["boot_id"]}, {unit})
            for change in (lambda a: a["system_units"][unit].update(state="enabled"),
                           lambda a: a["files"][source].update(sha256="new"),
                           lambda a: a["system_units"].update({"dbus-:1.2-org.example.helper@0.service": a["system_units"].pop(unit)})):
                changed = copy.deepcopy(exited)
                change(changed)
                self.assertFails(before, changed)
            after["files"][source]["sha256"] = "new"
            self.assertFails(before, after)
        for unit, state in footprint.ARCH_STOCK_UNITS.items():
            before, after = self.pair()
            for data in (before, after):
                data["system_units"][unit] = {"state": state}
                data["files"]["/usr/lib/systemd/system/" + unit] = file_record()
            after["runtime_system_units"][unit] = {"load": "loaded", "active": "active", "sub": "running" if unit.endswith(".socket") else "exited"}
            self.assertPasses(before, after)
            after["runtime_system_units"][unit]["active"] = "failed"
            self.assertFails(before, after)

    def test_zram_aliases_require_target_evidence_healthy_swap_and_a_reboot(self):
        before, after = self.pair()
        after["boot_id"] = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
        self.set_both(before, after, "files", "/etc/systemd/zram-generator.conf", file_record())
        unit = r"dev-disk-by\x2duuid-aaaa\x2dbbbb.device"
        after["device_aliases"] = {"/dev/disk/by-uuid/aaaa-bbbb": "/dev/zram0"}
        self.set_both(before, after, "runtime_user_units", "dev-zram0.swap", {"load": "loaded", "active": "active", "sub": "active"})
        after["runtime_user_units"][unit] = {"load": "loaded", "active": "active", "sub": "plugged"}
        self.assertPasses(before, after)
        for target in ("/dev/vda1", "", "/dev/zram0/other"):
            after["device_aliases"]["/dev/disk/by-uuid/aaaa-bbbb"] = target
            self.assertFails(before, after)
        after["device_aliases"]["/dev/disk/by-uuid/aaaa-bbbb"] = "/dev/zram0"
        after["boot_id"] = before["boot_id"]
        self.assertFails(before, after)
        after["boot_id"] = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
        after["runtime_user_units"]["dev-zram0.swap"]["active"] = "failed"
        self.assertFails(before, after)

    def test_fanotify_defaults_require_matching_aliases_valid_range_and_reboot(self):
        before, after = self.pair()
        after["boot_id"] = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
        for name in ("fs.fanotify.max_user_marks", "user.max_fanotify_marks"):
            before["sysctl"][name] = {"value": "149368"}
            after["sysctl"][name] = {"value": "149485"}
        self.assertPasses(before, after)
        for bad in ("0", "1048577", "bad", "149486"):
            after["sysctl"]["user.max_fanotify_marks"] = {"value": bad}
            self.assertFails(before, after)
        after["sysctl"]["user.max_fanotify_marks"] = {"value": "149485"}
        after["boot_id"] = before["boot_id"]
        self.assertFails(before, after)


class CrashProviderFootprintTests(FootprintTestCase):
    def pair(self, label="after-uninstall", **kwargs):
        before, after = snapshot("before-dependencies"), snapshot(label)
        before["packages"][footprint.OLD_CRASH_PROVIDER] = {"state": "installed", "version": "1"}
        before["apt_auto"][footprint.OLD_CRASH_PROVIDER] = True
        before["sysctl"]["kernel.core_pattern"] = {"value": "|/usr/share/apport/apport"}
        return before, after

    def test_install_and_reboot_require_exact_swap_and_protected_completed_record(self):
        for label in ("after-dependencies", "after-reboot"):
            before, after = self.pair(label)
            after["packages"][footprint.CRASH_PROVIDER] = {"state": "installed", "version": "1"}
            content = json.dumps({"version": 1, "entries": [{"provider": footprint.CRASH_PROVIDER,
                "replaced": footprint.OLD_CRASH_PROVIDER, "automatic": True, "state": "complete"}]})
            after["files"][footprint.PROVIDER_RECORD] = content_record(content, mode="0600")
            self.assertEqual(footprint.crash_provider_errors(before, after), [])
            for field, value in (("mode", "0644"), ("uid", 1000), ("sha256", "wrong"), ("content_evidence", "{}")):
                changed = copy.deepcopy(after)
                changed["files"][footprint.PROVIDER_RECORD][field] = value
                self.assertTrue(footprint.crash_provider_errors(before, changed))
            for damaged in (content.replace('"version": 1', '"version": true'),
                            content.replace('"automatic": true', '"automatic": 1'),
                            content.replace('"version": 1', '"version": 0, "version": 1')):
                changed = copy.deepcopy(after)
                changed["files"][footprint.PROVIDER_RECORD] = content_record(damaged, mode="0600")
                self.assertTrue(footprint.crash_provider_errors(before, changed))
            before["packages"]["desktop"] = {"state": "installed"}
            self.assertIn("The crash-handler install also removed desktop", footprint.crash_provider_errors(before, after))

    def test_the_agreed_swap_explains_only_the_replaced_packages_own_objects(self):
        unit, script = "/usr/lib/systemd/system/apport.service", "/etc/init.d/apport"
        listing = "/var/lib/dpkg/info/" + footprint.OLD_CRASH_PROVIDER + ".list"
        before, after = self.pair("running")
        # The live pattern has its own package-policy proof.
        after["sysctl"] = copy.deepcopy(before["sysctl"])
        original = before["packages"][footprint.OLD_CRASH_PROVIDER] = {
            "state": "installed", "version": "1", "wanted": "install", "error": "ok"}
        after["packages"] = {footprint.OLD_CRASH_PROVIDER: {**original, "state": "config-files", "wanted": "deinstall"},
                             footprint.CRASH_PROVIDER: {"state": "installed", "version": "1"}}
        before["crash_provider_paths"] = [unit, script, listing]
        before["files"].update({unit: file_record(), script: file_record(mode="0755"), listing: file_record(size=300)})
        before["system_units"]["apport.service"] = {"state": "enabled", "preset": "enabled"}
        before["runtime_system_units"]["apport.service"] = {"load": "loaded", "active": "active", "sub": "exited"}
        after["runtime_system_units"]["apport.service"] = {"load": "not-found", "active": "inactive", "sub": "dead"}
        record = json.dumps({"version": 1, "entries": [{"provider": footprint.CRASH_PROVIDER,
            "replaced": footprint.OLD_CRASH_PROVIDER, "automatic": True, "state": "complete"}]})
        after["files"].update({script: file_record(mode="0644"), listing: file_record(size=30, sha256="short"),
                               footprint.PROVIDER_RECORD: content_record(record, mode="0600")})
        after["installation_provenance"] = {
            "packages": [footprint.CRASH_PROVIDER], "owners": {}, "user": [], "unavailable": None,
            "controller": {"schema": 1, "entries": [{"path": footprint.PROVIDER_RECORD, "description": "Replacement record",
                                                     "directory_descendants": False}]}}
        self.assertInstallClean(before, after)
        explained = {footprint.OLD_CRASH_PROVIDER, unit, script, listing, "apport.service"}
        for name, mutate, expected in (
                ("no completed record", lambda b, a: a["files"][footprint.PROVIDER_RECORD].update(mode="0644"), explained),
                ("another file", lambda b, a: b["files"].update({"/usr/bin/stock": file_record()}), {"/usr/bin/stock"}),
                ("edited script", lambda b, a: a["files"][script].update(sha256="edited"), {script}),
                ("writable script", lambda b, a: a["files"][script].update(mode="0666"), {script}),
                ("changed unit", lambda b, a: a["files"].update({unit: file_record(sha256="edited")}), {unit}),
                ("purged package", lambda b, a: a["packages"][footprint.OLD_CRASH_PROVIDER].update(state="not-installed"),
                 {footprint.OLD_CRASH_PROVIDER}),
                ("unit still running", lambda b, a: a["runtime_system_units"]["apport.service"].update(active="active", sub="exited"),
                 {"apport.service"}),
                ("another unit gone", lambda b, a: (b["runtime_system_units"].update({"stock.service": dict(footprint.HEALTHY_SCOPE)}),
                                                    a["runtime_system_units"].update(
                                                        {"stock.service": {"load": "not-found", "active": "inactive", "sub": "dead"}})),
                 {"stock.service"}),
                ("another unit", lambda b, a: b["system_units"].update({"stock.service": {"state": "enabled"}}), {"stock.service"})):
            with self.subTest(change=name):
                old, new = copy.deepcopy(before), copy.deepcopy(after)
                mutate(old, new)
                self.assertInstallUnexpectedKeys(old, new, expected)

    def test_uninstall_restores_package_and_active_handler_before_and_after_reboot(self):
        for label in footprint.UNINSTALL_LABELS:
            before, after = self.pair(label)
            after["packages"] = copy.deepcopy(before["packages"])
            after["apt_auto"] = copy.deepcopy(before["apt_auto"])
            after["sysctl"] = copy.deepcopy(before["sysctl"])
            self.assertEqual(footprint.crash_provider_errors(before, after), [])
            changed = copy.deepcopy(after)
            changed["sysctl"]["kernel.core_pattern"] = {"value": footprint.COREDUMP_SYSCTLS["kernel.core_pattern"]}
            self.assertTrue(footprint.crash_provider_errors(before, changed))
            diff = footprint.compare(before, changed)
            self.assertIn("kernel.core_pattern", [row["key"] for row in footprint.classify_uninstall(diff)["unexpected"]])
            for state in ("installed", "config-files"):
                changed = copy.deepcopy(after)
                changed["packages"][footprint.CRASH_PROVIDER] = {"state": state}
                self.assertTrue(footprint.crash_provider_errors(before, changed))
            changed = copy.deepcopy(after)
            changed["packages"].clear()
            self.assertTrue(footprint.crash_provider_errors(before, changed))


class InstallationClassificationTests(FootprintTestCase):
    def installed(self, *, label="running", profile=None):
        before, after = snapshot("before-dependencies", profile=profile), snapshot(label, profile=profile)
        before["users"]["seedtest"] = {"uid": 1000}
        after["users"] = copy.deepcopy(before["users"])
        after["packages"] = {"seeddesk-host-install": {"state": "installed", "version": "1"},
                             "dependency": {"state": "installed", "version": "2"}}
        after["installation_provenance"] = {
            "packages": list(after["packages"]), "owners": {"/usr/lib/dependency": {"package": "dependency", "version": "2"}},
            "controller": {"schema": 1, "entries": [{"path": "/etc/seeddesk-policy", "description": "Declared policy",
                "type": "file", "mode": "0644", "uid": 0, "sha256": "original", "directory_descendants": False}]},
            "user": [{"path": "/home/seedtest/.config/seeddesk", "description": "Preferences", "directory_descendants": True}],
            "unavailable": None}
        return before, after

    def test_the_accessibility_registry_may_change_only_its_connection_number(self):
        path = footprint.A11Y_REGISTRY_ACTIVATION
        old, new = ("dbus-:1.%d-org.a11y.atspi.Registry@0.service" % number for number in (18, 19))
        def registries(profile="fedora"):
            before, after = snapshot("before-dependencies", profile=profile), snapshot("after-uninstall", profile=profile)
            for data, unit in ((before, old), (after, new)):
                data["files"][path] = file_record(sha256="stock")
                data["runtime_user_units"][unit] = dict(footprint.HEALTHY_SCOPE)
            return before, after
        for profile, expected in (("fedora", set()), ("arch", set()), ("ubuntu", {old, new}), ("mint", {old, new})):
            with self.subTest(profile=profile):
                self.assertEqual(self.unexpected_keys(*registries(profile)), expected)
        for name, mutate, expected in (
                ("activation file", lambda b, a: a["files"][path].update(sha256="changed"), {path, old, new}),
                ("failed", lambda b, a: a["runtime_user_units"][new].update(active="failed", sub="failed"), {old, new}),
                ("gone", lambda b, a: a["runtime_user_units"].pop(new), {old}),
                ("second", lambda b, a: a["runtime_user_units"].update({old: dict(footprint.HEALTHY_SCOPE)}), {new}),
                ("other service", lambda b, a: a["runtime_user_units"].update(
                    {"dbus-:1.19-org.example.Registry@0.service": dict(footprint.HEALTHY_SCOPE)}), {"dbus-:1.19-org.example.Registry@0.service"})):
            with self.subTest(change=name):
                before, after = registries()
                mutate(before, after)
                self.assertEqual(self.unexpected_keys(before, after), expected)

    def test_a_declared_path_that_names_no_unit_declares_no_unit(self):
        before, after = self.installed(label="after-reboot")
        entries = after["installation_provenance"]["controller"]["entries"]
        for path in ("/run/seeddesk-sessions/<uid>", "seeddesk-login@<account>.service"):
            entries.append({"path": path, "description": "Declared " + path, "kind": "volatile_runtime", "type": None,
                            "mode": None, "uid": None, "sha256": None, "directory_descendants": False})
        for section, unit in (("runtime_system_units", "foreign.service"), ("runtime_user_units", "dbus-:1.19-org.example@0.service"),
                              ("system_units", "foreign.timer")):
            after[section][unit] = dict(footprint.HEALTHY_SCOPE)
        after["runtime_system_units"]["seeddesk-login@seedtest.service"] = dict(footprint.HEALTHY_SCOPE)
        self.assertInstallUnexpectedKeys(before, after, {"foreign.service", "foreign.timer", "dbus-:1.19-org.example@0.service"})

    def test_units_an_installation_starts_need_their_own_evidence(self):
        running, active = dict(footprint.HEALTHY_SCOPE), {"load": "loaded", "active": "active", "sub": "active"}
        mounted = {"load": "loaded", "active": "active", "sub": "mounted"}
        login, slice_, scope = footprint.CONSOLE_LOGIN_UNIT, footprint.CONSOLE_LOGIN_SLICE, "session-c1.scope"
        jobs, mount = "sdsjobsid4c06649p5311.slice", "run-user-1000-gvfs.mount"
        self.assertEqual(footprint.SDSCHEDULER_SERVICE, "sdscheduler-a1344d91497d.service")
        accounts = "/usr/lib/systemd/system/accounts-daemon.service"
        def started(label="running"):
            before, after = self.installed(label=label)
            owners = after["installation_provenance"]["owners"]
            owners["/usr/lib/systemd/system/seeddesk-login@.service"] = {"package": "seeddesk-host-install", "version": "1"}
            for path in ("/usr/lib/systemd/user/gvfs-daemon.service", "/usr/lib/systemd/system/shipped.service"):
                owners[path] = {"package": "dependency", "version": "2"}
            after["installation_provenance"]["controller"]["entries"].append({
                "path": "seeddesk-login@<account>.service", "description": "Console login", "kind": "volatile_runtime", "type": None,
                "mode": None, "uid": None, "sha256": None, "directory_descendants": False})
            for data in (before, after):
                data["files"][accounts] = file_record(sha256="stock")
            after["system_units"][scope] = {"state": "transient", "preset": "-"}
            after["runtime_system_units"].update({
                login: dict(running), scope: dict(running), slice_: dict(active), mount: dict(mounted), "shipped.service": dict(running),
                "accounts-daemon.service": dict(running), "named.service": {"load": "not-found", "active": "inactive", "sub": "dead"}})
            after["runtime_user_units"].update({
                footprint.SDSCHEDULER_SERVICE: dict(running), jobs: dict(active), "gvfs-daemon.service": dict(running), mount: dict(mounted)})
            return before, after
        self.assertInstallClean(*started())
        system, user = "runtime_system_units", "runtime_user_units"
        for name, mutate, expected in (
                ("no login", lambda b, a: a[system].pop(login), {scope}),
                ("no template", lambda b, a: a["installation_provenance"]["owners"].pop("/usr/lib/systemd/system/seeddesk-login@.service"), {slice_}),
                ("scope ended", lambda b, a: a[system][scope].update(active="inactive", sub="dead"), {scope}),
                ("later stage", lambda b, a: a.update(label="after-reboot"), 
                 {scope, "accounts-daemon.service", slice_, footprint.SDSCHEDULER_SERVICE, jobs}),
                ("stopped desktop", lambda b, a: (a.update(label="after-stop"), a[system].pop(login)), {scope}),
                ("changed daemon", lambda b, a: a["files"][accounts].update(sha256="new"), {accounts, "accounts-daemon.service"}),
                ("unowned unit", lambda b, a: a["installation_provenance"]["owners"].pop("/usr/lib/systemd/system/shipped.service"), {"shipped.service"}),
                ("failed unit", lambda b, a: a[system]["shipped.service"].update(active="failed", sub="failed"), {"shipped.service"}),
                ("running without a file", lambda b, a: a[system]["named.service"].update(active="active", sub="running"), {"named.service"}),
                ("no file system daemon", lambda b, a: a[user].pop("gvfs-daemon.service"), {mount}),
                ("another scheduler", lambda b, a: a[user].update({"sdscheduler-000000000000.service": dict(running)}), {"sdscheduler-000000000000.service"}),
                ("another slice", lambda b, a: a[user].update({"sdsjobsi00000000p1.slice": dict(active)}), {"sdsjobsi00000000p1.slice"})):
            with self.subTest(change=name):
                before, after = started()
                mutate(before, after)
                self.assertInstallUnexpectedKeys(before, after, expected)

    def ownership_snapshots(self, label="running"):
        before, after = self.installed(label=label, profile="arch")
        after["package_owners"]["/usr/lib/dependency"] = {"package": "dependency", "version": "2"}
        return before, after

    def test_native_ownership_inventory_strictness(self):
        path = "/usr/lib/dependency"
        for label in footprint.RUNTIME_INSTALL_LABELS:
            for action in ("added", "changed"):
                with self.subTest(label=label, action=action):
                    before, after = self.ownership_snapshots(label)
                    if action == "changed":
                        before["package_owners"][path] = {"package": "previous", "version": "1"}
                    result = self.install_result(before, after)
                    self.assertNotIn(("package_owners", path), {(r["section"], r["key"]) for r in result["unexpected"]})
                    self.assertTrue(any(r["section"] == "package_owners" and r["key"] == path and "native ownership" in r["reason"] for r in result["expected"]))
                    self.assertIn(("package_owners", path), {(r["section"], r["key"]) for r in self.result(before, after)["unexpected"]})
        for scenario in ("row version", "native version", "foreign owner", "unowned", "not installed",
                         "baseline package", "probe package", "removed", "uninstall", "uninstall reboot",
                         "before runtime", "probe prerequisites"):
            with self.subTest(scenario=scenario):
                before, after = self.ownership_snapshots()
                prov = after["installation_provenance"]
                if scenario == "row version": after["package_owners"][path]["version"] = "3"
                elif scenario == "native version": prov["owners"][path]["version"] = "3"
                elif scenario == "foreign owner": prov["owners"][path]["package"] = "foreign"
                elif scenario == "unowned": prov["owners"].pop(path)
                elif scenario == "not installed": after["packages"]["dependency"]["state"] = "removed"
                elif scenario == "baseline package": before["packages"]["dependency"] = copy.deepcopy(after["packages"]["dependency"])
                elif scenario == "probe package": prov["packages"].remove("dependency")
                elif scenario == "removed": before["package_owners"][path] = after["package_owners"].pop(path)
                else: after["label"] = {"uninstall": "after-uninstall", "uninstall reboot": "after-uninstall-reboot",
                                        "before runtime": "after-dependencies", "probe prerequisites": "after-probe-prerequisites"}[scenario]
                self.assertIn(("package_owners", path), {(r["section"], r["key"]) for r in footprint.classify_install(before, after)["unexpected"]})

    def test_native_ownership_inventory_handles_plural_rpm_packages_without_keyerror(self):
        path = "/usr/lib/.build-id/ab/cd"
        def rpm_snapshots(label="running"):
            before, after = self.installed(label=label, profile="fedora")
            after["packages"]["devel"] = {"state": "installed", "version": "3"}
            after["installation_provenance"]["packages"].append("devel")
            shared = {"packages": ["dependency", "devel"]}
            after["installation_provenance"]["owners"][path] = shared
            after["package_owners"][path] = dict(shared)
            return before, after

        for label in footprint.RUNTIME_INSTALL_LABELS:
            for action in ("added", "changed"):
                with self.subTest(label=label, action=action):
                    before, after = rpm_snapshots(label)
                    if action == "changed":
                        before["package_owners"][path] = {"packages": ["previous", "other"]}
                    result = footprint.classify_install(before, after)
                    self.assertNotIn(("package_owners", path),
                                     {(row["section"], row["key"]) for row in result["unexpected"]})
                    matching = [row for row in result["expected"] if row["section"] == "package_owners" and row["key"] == path]
                    self.assertEqual(len(matching), 1)
                    self.assertIn("native ownership", matching[0]["reason"])
                    self.assertIn("dependency, devel", matching[0]["reason"])

        # Shared derived files and live policy values sourced from plural-owned files also avoid KeyError.
        before, after = rpm_snapshots()
        shared = {"packages": ["dependency", "devel"]}
        source, generated, policy = "/usr/lib/shared.py", "/usr/lib/shared.pyc", "/usr/lib/sysctl.d/50-shared.conf"
        proof = after["installation_provenance"]
        proof["owners"].update({source: shared, policy: shared})
        after["files"].update({source: file_record(), generated: file_record(), policy: file_record()})
        proof["derived_files"] = {generated: {**shared, "source": source, "kind": "python-bytecode"}}
        proof["live_values"] = {"kernel.task_delayacct": {**shared, "source": policy, "kind": "sysctl.d", "value": "1"}}
        before["sysctl"]["kernel.task_delayacct"] = {"value": "0"}
        after["sysctl"]["kernel.task_delayacct"] = {"value": "1"}
        self.assertInstallClean(before, after)

        # Plural runtime leaf with a foreign owner or mismatched provenance remains unexpected.
        before, after = rpm_snapshots()
        after["package_owners"][path] = {"packages": ["dependency", "foreign"]}
        after["installation_provenance"]["owners"][path] = {"packages": ["dependency", "foreign"]}
        self.assertIn(("package_owners", path),
                      {(row["section"], row["key"]) for row in self.install_result(before, after)["unexpected"]})
        before, after = rpm_snapshots()
        after["installation_provenance"]["owners"][path] = {"packages": ["dependency"]}
        self.assertIn(("package_owners", path),
                      {(row["section"], row["key"]) for row in self.install_result(before, after)["unexpected"]})

    def test_declared_files_private_records_and_host_exports_enforce_strict_provenance(self):
        before, after = self.installed()
        after["files"] = {"/usr/lib/dependency": file_record(), "/etc/seeddesk-policy": file_record(),
                          "/etc/seeddesk-policy-extra": file_record(), "/usr/lib/unowned": file_record(),
                          "/home/seedtest/.config/seeddesk": file_record(type="directory", uid=1000),
                          "/home/seedtest/.config/seeddesk/settings": file_record(uid=1000)}
        result = self.assertInstallUnexpectedKeys(before, after, {"/etc/seeddesk-policy-extra", "/usr/lib/unowned"})
        self.assertEqual((result["available"], result["verdict"]), (True, "failed"))
        self.assertTrue(any("dependency" in r["reason"] for r in result["expected"] if r["key"] == "/usr/lib/dependency"))
        for change in ({"sha256": "wrong"}, {"mode": "0666"}, {"uid": 1000}):
            b, a = self.installed()
            b["files"]["/etc/stock"] = file_record()
            a["files"]["/etc/seeddesk-policy"] = file_record(**change)
            self.assertInstallUnexpectedKeys(b, a, {"/etc/stock", "/etc/seeddesk-policy"})
        b, a = self.installed()
        path = "/var/lib/seeddesk/host-dependency-packages-v1.json"
        a["installation_provenance"]["controller"]["entries"].append({
            "path": path, "description": "Proven-new dependencies", "kind": "private_record",
            "removal": "remove", "survives_reboot": True, "directory_descendants": False,
            "type": None, "mode": None, "uid": None, "sha256": None})
        a["files"][path] = file_record(mode="0600")
        inst = self.install_result(b, a)
        self.assertNotIn(path, [r["key"] for r in inst["unexpected"]])
        self.assertTrue(any(r["key"] == path and "FOOTPRINT" in r["reason"] for r in inst["expected"]))
        self.assertIn(path, self.unexpected_keys(b, a))
        a["files"].clear()
        self.assertNotIn(path, self.unexpected_keys(b, a))
        b, a = self.installed()
        paths = ("/etc/apparmor.d/seeddesk-host-profile", "/usr/lib/seeddesk/namespace-exec",
                 "/usr/lib/systemd/system/seeddesk-package.service")
        for p in paths:
            a["installation_provenance"]["controller"]["entries"].append({
                "path": p, "description": "Package inventory", "kind": "host_package",
                "type": None, "mode": None, "uid": 0, "sha256": None, "directory_descendants": False})
            a["files"][p] = file_record()
            a["installation_provenance"]["owners"][p] = {"package": "seeddesk-host-install", "version": "1"}
        a["runtime_system_units"]["seeddesk-package.service"] = {"load": "loaded", "active": "active", "sub": "running"}
        self.assertInstallClean(b, a)
        a["installation_provenance"]["owners"].clear()
        self.assertInstallUnexpectedKeys(b, a, {*paths, "seeddesk-package.service"})
        self.assertTrue(set(paths).issubset(self.unexpected_keys(b, a)))
        b, a = self.installed()
        b["packages"]["dependency"] = a["packages"]["dependency"]
        b["files"]["/usr/lib/dependency"] = file_record()
        a["files"]["/usr/lib/dependency"] = file_record(sha256="modified")
        self.assertInstallUnexpectedKeys(b, a, ["/usr/lib/dependency"])
        b, a = self.installed()
        a["installation_provenance"].update(controller=None, unavailable="Older controller has no table export.")
        a["files"]["/etc/seeddesk-policy"] = file_record()
        unavail = footprint.classify_install(b, a)
        self.assertFalse(unavail["available"])
        self.assertIn("Older controller", unavail["unavailable"])
        self.assertEqual([r["key"] for r in unavail["unexpected"]], ["/etc/seeddesk-policy"])

    def test_package_directories_shared_leaves_and_probe_packages_are_explained_and_nothing_else(self):
        before, after = self.installed()
        provenance = after["installation_provenance"]
        provenance["packages"].append("devel")
        after["packages"]["devel"] = {"state": "installed", "version": "3"}
        after["packages"]["probe-tool"] = {"state": "installed", "version": "4"}
        directory = file_record(type="directory", sha256=None)
        after["files"] = {
            "/usr/include/devel": directory, "/usr/include/devel/sub": directory,
            "/usr/include/devel/sub/a.h": file_record(), "/usr/lib/.build-id/ab/cd": file_record(type="symlink"),
            "/usr/share/probe": directory, "/usr/share/probe/tool.py": file_record(),
            "/usr/share/mixed": directory, "/usr/share/mixed/a.h": file_record(), "/usr/share/mixed/stray": file_record(),
            "/usr/share/empty": directory}
        provenance["owners"].update({
            "/usr/include/devel/sub/a.h": {"package": "devel", "version": "3"},
            "/usr/share/mixed/a.h": {"package": "devel", "version": "3"},
            "/usr/lib/.build-id/ab/cd": {"packages": ["dependency", "devel"]}})
        before["package_owners"] = {}
        after["package_owners"] = {"/usr/share/probe/tool.py": {"package": "probe-tool", "version": "4"}}
        result = self.assertInstallUnexpectedKeys(before, after, {"/usr/share/mixed", "/usr/share/mixed/stray", "/usr/share/empty"},
                                                  frozenset({"probe-tool"}))
        reasons = {row["key"]: row["reason"] for row in result["expected"]}
        for key, token in (("/usr/include/devel/sub/a.h", "devel"), ("/usr/lib/.build-id/ab/cd", "dependency, devel"),
                           ("/usr/include/devel", "made to hold package-owned"), ("probe-tool", "probe step"),
                           ("/usr/share/probe/tool.py", "probe step"), ("/usr/share/probe", "made to hold package-owned")):
            self.assertIn(token, reasons[key])
        self.assertTrue({"probe-tool", "/usr/share/probe", "/usr/share/probe/tool.py"}
                        <= {row["key"] for row in self.install_result(before, after)["unexpected"]})
        provenance["owners"]["/usr/lib/.build-id/ab/cd"] = {"packages": ["devel", "stock"]}
        self.assertIn("/usr/lib/.build-id/ab/cd", {row["key"] for row in self.install_result(before, after)["unexpected"]})

    def test_dpkg_probe_packages_and_bytecode_are_attributed_and_trigger_caches_need_owned_inputs(self):
        before, after = self.installed()
        before["files"].update({"/usr/share/info/dir": file_record(sha256="stock-dir"),
                                "/usr/share/info/dir.old": file_record(sha256="stock-old"),
                                "/usr/share/icons/hicolor/icon-theme.cache": file_record(sha256="stock-icons")})
        after["packages"]["python3-gst-1.0:amd64"] = {"state": "installed", "version": "1.24-1"}
        after["apt_auto"]["python3-gst-1.0"] = True
        py_src = "/usr/lib/python3/dist-packages/gi/overrides/Gst.py"
        pyc = "/usr/lib/python3/dist-packages/gi/overrides/__pycache__/Gst.cpython-312.pyc"
        dpkg_list = "/var/lib/dpkg/info/python3-gst-1.0:amd64.list"
        after["files"].update({
            py_src: file_record(), pyc: file_record(), dpkg_list: file_record(),
            "/usr/share/info/dir": file_record(sha256="new-dir"),
            "/usr/share/info/dir.old": file_record(sha256="stock-dir"),
            "/usr/share/icons/hicolor/icon-theme.cache": file_record(sha256="new-icons"),
        })
        probe_owner = {"package": "python3-gst-1.0:amd64", "version": "1.24-1"}
        provenance = after["installation_provenance"]
        provenance["harness_packages"] = ["python3-gst-1.0:amd64"]
        provenance["harness_owners"] = {py_src: probe_owner, dpkg_list: probe_owner}
        provenance["harness_derived_files"] = {pyc: {**probe_owner, "source": py_src, "kind": "python-bytecode"}}
        self.assertInstallUnexpectedKeys(before, after,
            {"/usr/share/info/dir", "/usr/share/info/dir.old", "/usr/share/icons/hicolor/icon-theme.cache"},
            frozenset({"python3-gst-1.0:amd64"}))
        dep_owner = {"package": "dependency", "version": "2"}
        for p in ("/usr/share/info/dep.info.gz", "/usr/share/icons/hicolor/48x48/apps/dep.png"):
            after["files"][p] = file_record()
            provenance["owners"][p] = dep_owner
        self.assertInstallClean(before, after, frozenset({"python3-gst-1.0:amd64"}))
        self.assertTrue({"python3-gst-1.0:amd64", "python3-gst-1.0", py_src, pyc, dpkg_list}
                        <= {row["key"] for row in self.install_result(before, after)["unexpected"]})

    def test_dpkg_maintainer_derivations_verify_postinst_sources_and_group_retained_residue(self):
        texts = {
            "/var/lib/dpkg/info/passt.postinst": (
                '#!/bin/sh\nif [ "$1" = "configure" ]; then\n    APP_PROFILE="/etc/apparmor.d/usr.bin.passt"\n'
                '    if [ -f "$APP_PROFILE" ]; then\n        LOCAL_APP_PROFILE="/etc/apparmor.d/local/usr.bin.passt"\n    fi\nfi\n'),
            "/var/lib/dpkg/info/passt.postrm": '#!/bin/sh\n    rm -f "/etc/apparmor.d/disable/usr.bin.passt" || true\n    rmdir /etc/apparmor.d/disable 2>/dev/null || true\n',
            "/etc/apparmor.d/local/usr.bin.passt": "",
            "/var/lib/dpkg/info/qemu-system-common.postinst": "#!/bin/sh\ndeb-systemd-helper enable 'qemu-kvm.service' >/dev/null || true\n",
            "/usr/lib/systemd/system/qemu-kvm.service": "[Unit]\nDescription=QEMU KVM\n[Install]\nWantedBy=multi-user.target\n",
            "/var/lib/systemd/deb-systemd-helper-enabled/qemu-kvm.service.dsh-also": "/etc/systemd/system/multi-user.target.wants/qemu-kvm.service\n",
        }
        files = {
            "/var/lib/dpkg/info/passt.postinst": file_record(), "/var/lib/dpkg/info/passt.postrm": file_record(),
            "/etc/apparmor.d/usr.bin.passt": file_record(), "/etc/apparmor.d/local/usr.bin.passt": file_record(size=0),
            "/var/lib/dpkg/info/qemu-system-common.postinst": file_record(),
            "/usr/lib/systemd/system/qemu-kvm.service": file_record(),
            "/etc/systemd/system/multi-user.target.wants/qemu-kvm.service": file_record(
                type="symlink", target="/usr/lib/systemd/system/qemu-kvm.service", sha256=None),
            "/var/lib/systemd/deb-systemd-helper-enabled/multi-user.target.wants/qemu-kvm.service": file_record(size=0),
            "/var/lib/systemd/deb-systemd-helper-enabled/qemu-kvm.service.dsh-also": file_record(),
        }
        passt_owner, qemu_owner = {"package": "passt", "version": "1"}, {"package": "qemu-system-common", "version": "1"}
        owners = {
            "/var/lib/dpkg/info/passt.postinst": passt_owner, "/var/lib/dpkg/info/passt.postrm": passt_owner,
            "/etc/apparmor.d/usr.bin.passt": passt_owner, "/var/lib/dpkg/info/qemu-system-common.postinst": qemu_owner,
            "/usr/lib/systemd/system/qemu-kvm.service": qemu_owner,
        }
        derived, purgers = footprint_collect.derived_dpkg_maintainer_files(files, owners, texts.__getitem__)
        self.assertEqual(purgers, ["passt"])
        self.assertEqual(derived, {
            "/etc/apparmor.d/local/usr.bin.passt": {**passt_owner, "source": "/etc/apparmor.d/usr.bin.passt", "kind": "apparmor-local-include"},
            "/etc/systemd/system/multi-user.target.wants/qemu-kvm.service": {**qemu_owner, "source": "/usr/lib/systemd/system/qemu-kvm.service", "kind": "systemd-enable-link"},
            "/var/lib/systemd/deb-systemd-helper-enabled/multi-user.target.wants/qemu-kvm.service": {**qemu_owner, "source": "/usr/lib/systemd/system/qemu-kvm.service", "kind": "deb-systemd-helper-state"},
            "/var/lib/systemd/deb-systemd-helper-enabled/qemu-kvm.service.dsh-also": {**qemu_owner, "source": "/usr/lib/systemd/system/qemu-kvm.service", "kind": "deb-systemd-helper-state"},
        })
        bad_texts = {**texts, "/etc/apparmor.d/local/usr.bin.passt": "capability sys_admin,\n",
                     "/var/lib/systemd/deb-systemd-helper-enabled/qemu-kvm.service.dsh-also": "/etc/systemd/system/evil.service\n"}
        bad_derived, _ = footprint_collect.derived_dpkg_maintainer_files(files, owners, bad_texts.__getitem__)
        self.assertFalse({"/etc/apparmor.d/local/usr.bin.passt", "/var/lib/systemd/deb-systemd-helper-enabled/qemu-kvm.service.dsh-also"} & set(bad_derived))
        before, after = self.installed()
        after["packages"].update(passt={"state": "installed", "version": "1"}, **{"qemu-system-common": {"state": "installed", "version": "1"}})
        after["uninstall_provenance"] = {"owners": owners, "derived_files": derived}
        tx = {"packages": after["packages"], "apt_auto": {"passt": True, "qemu-system-common": True}, "claimed_packages": ["passt", "qemu-system-common"]}
        entries = [{"section": "files", "action": "added", "key": k, "value": files[k]} for k in derived]
        self.assertEqual(footprint.uninstall_residue_causes(before, tx, [], after, entries)["retained-dependency-effects"]["paths"], sorted(derived))

    def test_derived_install_effects_need_their_installed_dependency_and_nothing_else(self):
        before, after = self.installed()
        dependency = {"package": "dependency", "version": "2"}
        owners = after["installation_provenance"]["owners"]
        owners.update({"/usr/lib64/libnew.so.1": dependency, "/usr/lib/systemd/user/dependency.service": dependency})
        before["linker_cache"] = {"libold.so.1": "/usr/lib64/libold.so.1"}
        after["linker_cache"] = {"libold.so.1": "/usr/lib64/libold.so.1", "libnew.so.1": "/usr/lib64/libnew.so.1"}
        before["files"]["/etc/ld.so.cache"], after["files"]["/etc/ld.so.cache"] = file_record(), file_record(sha256="relinked")
        before["sysctl"]["fs.inotify.max_user_instances"], after["sysctl"]["fs.inotify.max_user_instances"] = {"value": "128"}, {"value": "1024"}
        after["users"]["seeddesk-privileged-io"] = {"description": "Dynamic User", "gid": 65211, "home": "/", "shell": "/usr/sbin/nologin", "uid": 65211}
        after["groups"]["seeddesk-privileged-io"] = {"gid": 65211, "members": []}
        after["global_user_units"]["dependency.service"] = {"preset": "disabled", "state": "disabled"}
        after["files"]["/var/lib/dependency/link"] = file_record(type="symlink", target="/etc/machine-id", sha256=None)
        before["guest_profile"] = after["guest_profile"] = "mint"
        with patch.dict(footprint.SCRIPTLET_LINKS, {"mint": {"/var/lib/dependency/link": ("dependency", "/etc/machine-id")}}):
            reasons = {r["key"]: r["reason"] for r in self.assertInstallClean(before, after)["expected"]}
            for key, token in (("/etc/ld.so.cache", "libraries the installed dependencies own"),
                               ("fs.inotify.max_user_instances", "declared floor"),
                               ("seeddesk-privileged-io", "DynamicUser"),
                               ("dependency.service", "ships this unit file"),
                               ("/var/lib/dependency/link", "scriptlet links")):
                self.assertIn(token, reasons[key])
            # An alternatives link has no owner of its own, only its package's registration.
            link = "/usr/lib64/libalternative.so.3"
            after["linker_cache"]["libalternative.so.3"] = link
            after["installation_provenance"]["derived_files"] = {link: {
                **dependency, "kind": "alternative-link", "source": "/usr/lib64/libnew.so.1"}}
            self.assertInstallClean(before, after)
            after["installation_provenance"]["derived_files"][link]["source"] = "/usr/lib64/libold.so.1"
            self.assertInstallUnexpectedKeys(before, after, {"/etc/ld.so.cache"})
            del after["linker_cache"]["libalternative.so.3"]
            after["linker_cache"]["libstock.so.1"] = "/usr/lib64/libstock.so.1"
            after["sysctl"]["fs.inotify.max_user_instances"] = {"value": "64"}
            after["users"]["seeddesk-privileged-io"]["uid"] = 1001
            owners.pop("/usr/lib/systemd/user/dependency.service")
            after["files"]["/var/lib/dependency/link"]["target"] = "/tmp/elsewhere"
            self.assertInstallUnexpectedKeys(before, after, {
                "/etc/ld.so.cache", "fs.inotify.max_user_instances", "seeddesk-privileged-io",
                "dependency.service", "/var/lib/dependency/link"})

    def test_declaration_matching_dynamic_names_and_ancestors(self):
        row = {"path": "/tmp/.seeddesk-<nonce>", "directory_descendants": False}
        self.assertTrue(footprint.declaration_matches(row, "/tmp/.seeddesk-123", {}))
        self.assertFalse(footprint.declaration_matches(row, "/tmp/.seeddesk-123/unknown", {}))
        row["directory_descendants"] = True
        files = {"/tmp/.seeddesk-123": file_record(type="directory")}
        self.assertTrue(footprint.declaration_matches(row, "/tmp/.seeddesk-123/child", files))
        self.assertFalse(footprint.declaration_matches(row, "/tmp/.seeddesk-456/child", files))
        class AncestorsOnly(dict):
            def items(self):
                raise AssertionError("A descendant lookup must not scan the inventory.")
        afiles = AncestorsOnly({"/run/seeddesk": {"type": "directory"}})
        arow = {"path": "/run/seeddesk", "directory_descendants": True}
        self.assertTrue(footprint.declaration_matches(arow, "/run/seeddesk/account/socket", afiles))
        self.assertFalse(footprint.declaration_matches(arow, "/run/seeddesk-neighbour/socket", afiles))

    def test_native_apt_closure_policy_and_file_owners(self):
        rows = {
            "seeddesk-host-install": ("", "", "library-5.3-0 (>= 5), missing | plain", "recommended"),
            "library-5.3-0t64:amd64": ("library-5.3-0 (= 5)", "", "", ""),
            "plain": ("", "base:any", "", ""), "base": ("", "", "", ""), "recommended": ("", "", "", ""),
            "unrelated": ("plain", "", "", ""),
            "apport": ("", "", "apport-core-dump-handler | python3-stand-in, python3", ""),
            "python3-stand-in": ("", "", "stand-in-library", ""), "stand-in-library": ("", "", "", ""),
        }
        needed = {"seeddesk-host-install", "library-5.3-0t64:amd64", "plain", "base"}
        swapped = {"python3-stand-in", "stand-in-library"}
        for recommends, record, handler, expected in (
                ("1", False, False, needed | {"recommended"}),
                ("0", False, False, needed),
                ("0", True, False, needed | swapped),
                ("0", True, True, needed)):
            with self.subTest(recommends=recommends, record=record, handler=handler):
                collector, data = footprint_collect.Collector(), snapshot("running")
                present = {**rows, **({footprint.OLD_CRASH_PROVIDER: ("", "", "", "")} if handler else {})}
                data["packages"] = {name: {"state": "installed", "version": "1"} for name in present}
                collector.files = {"/usr/bin/plain": file_record(), "/usr/bin/unowned": file_record()}
                if record:
                    collector.files[footprint.PROVIDER_RECORD] = file_record()
                def command(*args):
                    if args[0] == "apt-config":
                        return f"RECOMMENDS='{recommends}'\nSUGGESTS='0'\n"
                    if "Pre-Depends" in args[2]:
                        self.assertNotIn("Suggests", args[2])
                        self.assertEqual("Recommends" in args[2], recommends == "1")
                        count = 4 if recommends == "1" else 3
                        return "removed\tconfig-files\t\t\tseeddesk" + "\t" * (count - 3) + "\n" + "".join(
                            "\t".join((name, "installed", *fields[:count])) + "\n" for name, fields in present.items())
                    self.assertEqual(set(args[3:]), expected)
                    return "@package\tplain\n /usr/bin/plain\n"
                with patch.object(collector, "command", side_effect=command):
                    proof = collector.packages.installation(collector, data)
                self.assertEqual(set(proof["packages"]), expected)
                self.assertEqual(proof["owners"], {"/usr/bin/plain": {"package": "plain", "version": "1"}})
                self.assertEqual(proof["apt_policy"]["RECOMMENDS"], recommends == "1")
                self.assertEqual(proof["crash_provider_alternatives"], ["python3-stand-in"] if record and not handler else [])
        with self.assertRaisesRegex(ValueError, "dpkg relation row"):
            footprint_collect.parse_dpkg_relations("short\tinstalled\n", 5)
        for output in ("", "RECOMMENDS='1'\n", "RECOMMENDS='guess'\nSUGGESTS='0'\n"):
            with self.subTest(output=output), patch.object(collector, "command", return_value=output), \
                    self.assertRaisesRegex(ValueError, "complete boolean"):
                collector.packages.installation(collector, data)

    def test_derived_provenance_extractors(self):
        owner = {"package": "dependency", "version": "2"}
        src, cache = "/usr/lib/example/module.py", "/usr/lib/example/__pycache__/module.cpython-312.pyc"
        files = {src: file_record(), cache: file_record(), str(Path(cache).parent): file_record(type="directory", mode="0755"),
                 "/usr/lib/example/__pycache__/neighbour.cpython-312.pyc": file_record(), "/usr/lib/example/module.pyc": file_record()}
        self.assertEqual(set(footprint_collect.derived_bytecode(files, {src: owner})),
                         {cache, str(Path(cache).parent), "/usr/lib/example/module.pyc"})
        files[cache]["uid"] = 1000
        self.assertNotIn(cache, footprint_collect.derived_bytecode(files, {src: owner}))
        self.assertEqual(footprint_collect.derived_bytecode(files, {}), {})
        target, admin = "/usr/bin/example-1", "/var/lib/dpkg/alternatives/example"
        alt_out = ("Name: example\nLink: /usr/bin/example\nStatus: auto\nBest: /usr/bin/example-1\n"
                   "Value: /usr/bin/example-1\n\nAlternative: /usr/bin/example-1\nPriority: 1\n")
        afiles = {admin: file_record(), "/usr/bin/example": file_record(type="symlink", target="/etc/alternatives/example"),
                  "/etc/alternatives/example": file_record(type="symlink", target=target)}
        self.assertEqual(set(footprint_collect.derived_alternative(alt_out, admin, "auto\n" + target + "\n", afiles, {target: owner})), set(afiles))
        afiles["/usr/bin/example"]["target"] = "/etc/alternatives/neighbour"
        self.assertNotIn("/usr/bin/example", footprint_collect.derived_alternative(alt_out, admin, target, afiles, {target: owner}))
        self.assertEqual(footprint_collect.derived_alternative(alt_out, admin, target, afiles, {}), {})
        self.assertEqual(footprint_collect.derived_alternative(alt_out, admin, "other", afiles, {target: owner}), {})
        psrc, verify = "/usr/lib/sysctl.d/50-example.conf", Mock()
        sout = "# " + psrc + "\nkernel.core_pipe_limit = 16\n"
        self.assertEqual(footprint_collect.declared_live_values(sout, "sysctl.d", {}, {psrc: owner}, verify)["kernel.core_pipe_limit"]["value"], "16")
        verify.assert_called_once_with(psrc)
        self.assertEqual(footprint_collect.declared_live_values(sout + "# /etc/sysctl.d/99-local.conf\nkernel.core_pipe_limit = 16\n", "sysctl.d", {}, {psrc: owner}, verify), {})
        tout = "# " + psrc + "\nw /proc/sys/kernel/task_delayacct - - - - 1\n"
        self.assertEqual(footprint_collect.declared_live_values(tout, "tmpfiles.d", {}, {psrc: owner}, verify)["kernel.task_delayacct"]["value"], "1")
        self.assertEqual(footprint_collect.declared_live_values(tout + tout, "tmpfiles.d", {}, {psrc: owner}, verify), {})
        self.assertEqual(list(footprint_collect.linker_cache("1 libs found in cache `/etc/ld.so.cache'\n\tlibfixture.so (libc6,x86-64) => /usr/lib/libfixture.so\n").values()),
                         ["/usr/lib/libfixture.so"])
        with self.assertRaises(ValueError):
            footprint_collect.linker_cache("\tlibfixture.so (libc6) => /usr/lib/../foreign.so\n")

    def test_derived_rows_and_completed_memberships_are_installed_only(self):
        import device_group_footprint
        self.assertEqual(device_group_footprint.FOOTPRINT, {"schema": 1, "groups": device_group_footprint.GROUPS,
                                                            "record": str(device_group_footprint.RECORD)})
        before, after = self.installed()
        source, generated, policy = "/usr/lib/module.py", "/usr/lib/module.pyc", "/usr/lib/sysctl.d/50-example.conf"
        owner = {"package": "dependency", "version": "2"}
        proof = after["installation_provenance"]
        proof["owners"].update({source: owner, policy: owner})
        after["files"].update({source: file_record(), generated: file_record(), policy: file_record()})
        proof["derived_files"] = {generated: {**owner, "source": source, "kind": "python-bytecode"}}
        proof["live_values"] = {"kernel.task_delayacct": {**owner, "source": policy, "kind": "tmpfiles.d", "value": "1"}}
        before["sysctl"]["kernel.task_delayacct"] = {"value": "0"}
        after["sysctl"]["kernel.task_delayacct"] = {"value": "1"}
        before["groups"]["audio"] = {"gid": 29, "members": []}
        after["groups"]["audio"] = {"gid": 29, "members": ["seedtest"]}
        proof["group_declaration"] = {"groups": ["audio"]}
        proof["group_records"] = [{"user": "seedtest", "uid": 1000, "group": "audio", "gid": 29, "state": "complete"}]
        self.assertInstallClean(before, after)
        after["sysctl"]["kernel.task_delayacct"] = {"value": "2"}
        proof["group_records"][0]["state"] = "pending"
        self.assertInstallUnexpectedKeys(before, after, {"audio", "kernel.task_delayacct"})
        after["label"] = "after-uninstall"
        self.assertIn(generated, self.unexpected_keys(before, after))

    def test_uninstall_residue_causes_for_dependencies_and_backups(self):
        before, after = self.installed()
        owner = {"package": "dependency", "version": "2"}
        after["uninstall_provenance"] = {"owners": {"/usr/lib/library.so": owner}, "derived_files": {
            "/etc/alternatives/example": {**owner, "source": "/usr/lib/library.so", "kind": "alternative-link"}}}
        before["linker_cache"] = {"stock-entry": "/usr/lib/stock.so"}
        after["linker_cache"] = {**before["linker_cache"], "new-entry": "/usr/lib/library.so"}
        transaction = {"packages": after["packages"], "apt_auto": {"dependency": True}, "claimed_packages": ["dependency"]}
        entries = [{"section": "files", "action": "added", "key": k, "value": file_record()} for k in ("/etc/alternatives/example", "/etc/alternatives/neighbour")]
        entries.append({"section": "files", "action": "changed", "key": "/etc/ld.so.cache", "value": {}})
        causes = footprint.uninstall_residue_causes(before, transaction, [], after, entries)
        self.assertEqual((causes["retained-dependency-effects"]["paths"], causes["retained-dependency-effects"]["packages"]),
                         (["/etc/alternatives/example", "/etc/ld.so.cache"], {"dependency": after["packages"]["dependency"]}))
        before["packages"]["dependency"] = after["packages"]["dependency"]
        self.assertEqual(footprint.uninstall_residue_causes(before, transaction, [], after, entries), {})
        self.assertEqual(footprint.uninstall_residue_causes(before, None, [], after, entries), {})
        bb, ba = self.installed()
        bb["groups"]["audio"] = {"gid": 29, "members": []}
        ba["groups"] = copy.deepcopy(bb["groups"])
        bb["files"]["/etc/group"] = file_record(sha256="live-baseline")
        ba["files"]["/etc/group"] = file_record(sha256="live-with-coredump-identity")
        bentries = [{"section": "files", "action": "changed", "key": "/etc/group-",
                     "value": {"before": file_record(sha256="old-backup"), "after": file_record(sha256="changed-backup")}}]
        ba["uninstall_provenance"] = {"group_database_hashes": {"/etc/group-": "live-baseline"}}
        records = [{"user": "seedtest", "uid": 1000, "group": "audio", "gid": 29, "state": "complete"}]
        empty_tx = {"packages": {}, "claimed_packages": [], "apt_auto": {}}
        cause = footprint.uninstall_residue_causes(bb, empty_tx, records, ba, bentries)["shadow-utils-backups"]
        self.assertEqual((cause["paths"], cause["memberships_restored"], cause["live_files_restored"]["/etc/group"], cause["live_files_restored"]["/etc/gshadow"]),
                         (["/etc/group-"], True, False, False))
        records[0]["state"] = "pending"
        self.assertEqual(footprint.uninstall_residue_causes(bb, empty_tx, records, ba, bentries), {})
        records[0]["state"] = "complete"
        ba["uninstall_provenance"]["group_database_hashes"]["/etc/group-"] = "unrelated-edit"
        self.assertEqual(footprint.uninstall_residue_causes(bb, empty_tx, records, ba, bentries), {})
        self.assertEqual(bentries[0]["value"]["after"]["sha256"], "changed-backup")


class ProtectedSourceTests(FreshInstallTestCase):
    def capture(self, collector, root):
        paths = (root, *root.rglob("*")) if root.is_dir() and not root.is_symlink() else (root,)
        for path in paths:
            collector.record(path, path.lstat(), cgroup=False)

    def fixture(self):
        root = write_tree(self.temp_dir(), {"etc/sysctl.conf": "policy=1\n"})
        (root / "etc/sysctl.d").mkdir(parents=True)
        (root / "usr").mkdir()
        target = root / "etc/sysctl.conf"
        link = root / "etc/sysctl.d/99-sysctl.conf"
        link.symlink_to("../sysctl.conf")
        overrides = {}
        native_lstat = Path.lstat
        def lstat(path, *args, **kwargs):
            info = native_lstat(path, *args, **kwargs)
            values = {key: getattr(info, key) for key in dir(info) if key.startswith("st_")}
            values["st_uid"] = values["st_gid"] = 0
            # The fixture's ancestors model protected system directories,
            # independently of the host temporary directory's permissions.
            if path in root.parents:
                values["st_mode"] = stat.S_IFDIR | 0o755
                values.update(st_dev=1, st_ino=1, st_size=0, st_mtime_ns=0, st_ctime_ns=0)
            values.update(overrides.get(str(path), {}))
            return SimpleNamespace(**values)
        self.patch_object(footprint_collect, "PROTECTED_SOURCE_ROOTS", (str(root),))
        self.patch_object(Path, "lstat", lstat)
        collector = footprint_collect.Collector()
        self.capture(collector, root)
        return root, link, target, collector, overrides

    def test_protected_source_hops_and_chain_binding(self):
        root, link, target, collector, _ = self.fixture()
        self.assertEqual(collector.verified_text(str(link)), "policy=1\n")
        hop = root / "usr/policy"
        hop.symlink_to(target)
        link.unlink()
        link.symlink_to(hop)
        self.capture(collector, root)
        self.assertEqual(collector.verified_text(str(link)), "policy=1\n")
        proof = footprint_collect.declared_live_values(
            "# " + str(link) + "\npolicy=1\n", "sysctl.d", collector.files,
            {str(link): {"package": "fixture", "version": "1"}}, collector.verified_text)
        self.assertEqual(proof["policy"]["value"], "1")
        _, link2, target2, c2, _ = self.fixture()
        atomic_file.write_text(target2, "policy=2\n")
        with self.assertRaises(footprint_collect.FileChanged):
            c2.verified_text(str(link2))
        self.capture(c2, target2)
        link2.unlink()
        link2.symlink_to("../changed.conf")
        with self.assertRaises(footprint_collect.FileChanged):
            c2.verified_text(str(link2))
        _, link3, _, c3, _ = self.fixture()
        with self.assertRaisesRegex(ValueError, "bound"):
            c3.verified_text(str(link3), limit=1)
        native_read = c3.bounded_file
        def read(*args):
            content = native_read(*args)
            link3.unlink()
            link3.symlink_to("../different.conf")
            return content
        with patch.object(c3, "bounded_file", side_effect=read), self.assertRaises(footprint_collect.FileChanged):
            c3.verified_text(str(link3))

    def test_protected_source_rejects_untrusted_unmeasured_and_escaping_chains(self):
        root, link, target, collector, overrides = self.fixture()
        for path, change in ((link, {"st_uid": 1000}), (target, {"st_uid": 1000}),
                             (link.parent, {"st_uid": 1000}), (link.parent, {"st_mode": stat.S_IFDIR | 0o775}),
                             (target, {"st_mode": stat.S_IFREG | 0o666})):
            with self.subTest(path=path, change=change):
                overrides[str(path)] = change
                with self.assertRaisesRegex(ValueError, "protected"):
                    collector.verified_text(str(link))
                overrides.clear()
        saved_mode = collector.files[str(target)]["mode"]
        collector.files[str(target)]["mode"] = "0666"
        with self.assertRaisesRegex(ValueError, "protected"):
            collector.verified_text(str(target))
        collector.files[str(target)]["mode"] = saved_mode
        for path in (link, target):
            record = collector.files.pop(str(path))
            with self.subTest(unmeasured=path), self.assertRaises((ValueError, footprint_collect.FileChanged)):
                collector.verified_text(str(link))
            collector.files[str(path)] = record
        outside = root.parent / "outside.conf"
        for destination in (str(outside), "../../../outside.conf", str(link)):
            link.unlink()
            link.symlink_to(destination)
            self.capture(collector, link)
            with self.subTest(destination=destination), self.assertRaisesRegex(ValueError, "protected|loop"):
                collector.verified_text(str(link))
        (root / "etc/foreign").symlink_to(root.parent)
        link.unlink()
        link.symlink_to("../foreign/../etc/sysctl.conf")
        self.capture(collector, root)
        with self.assertRaisesRegex(ValueError, "protected"):
            collector.verified_text(str(link))


class StockMeasurementTests(FootprintTestCase):
    """What a guest's own stock snapshots may explain, with SeedDesk leftovers planted at and beside that variation."""

    DATA = "/home/seedtest/.local/share/stock/data"
    DAEMON = "stock-helper.service"

    def measured(self):
        """Stock that varies: a file with two contents, a file only an earlier session held, and a helper that comes and goes."""
        stock, before = self.snapshot(footprint.STOCK_LABELS[0]), self.snapshot("before-dependencies")
        after = self.snapshot("after-uninstall")
        for data in (stock, before, after):
            data["users"]["seedtest"] = {"uid": 1000, "gid": 1000}
            data["sysctl"]["kernel.example"] = {"value": "1"}
        stock["files"][self.DATA] = file_record(uid=1000, sha256="first")
        before["files"][self.DATA] = after["files"][self.DATA] = file_record(uid=1000, sha256="second")
        stock["files"]["/home/seedtest/.cache/early"] = file_record(uid=1000)
        stock["runtime_user_units"][self.DAEMON] = dict(footprint.HEALTHY_SCOPE)
        stock["sysctl"]["kernel.example"] = {"value": "0"}
        return stock, before, after

    def judge(self, stock, before, after):
        return footprint.apply_measurement(footprint.classify_uninstall(footprint.compare(before, after)),
                                           footprint.stock_variation(before, [stock]), after)

    def test_a_state_the_stock_guest_showed_is_explained_and_names_its_snapshot(self):
        stock, before, after = self.measured()
        after["files"][self.DATA] = file_record(uid=1000, sha256="first")
        after["files"]["/home/seedtest/.cache/early"] = file_record(uid=1000)
        after["runtime_user_units"][self.DAEMON] = dict(footprint.HEALTHY_SCOPE)
        after["sysctl"]["kernel.example"] = {"value": "0"}
        result = self.judge(stock, before, after)
        self.assertEqual((result["verdict"], result["unexpected"]), ("passed", []))
        self.assertEqual((result["measured"]["count"], result["measured"]["snapshots"]), (4, ["stock-session-1"]))
        self.assertEqual({entry["stock_snapshot"] for entry in result["measured"]["items"]}, {"stock-session-1"})
        self.assertIn("measured stock variation: 4, against stock-session-1", footprint.render_uninstall(result))
        # The other direction: an item the baseline holds and an earlier session did not.
        absent = self.judge(*self.gone())
        self.assertEqual((absent["verdict"], absent["measured"]["count"]), ("passed", 1))
        # Without the stock snapshot all of it is unexplained, as before.
        self.assertEqual(len(footprint.classify_uninstall(footprint.compare(before, after))["unexpected"]), 4)

    def gone(self):
        stock, before, after = self.measured()
        before["files"]["/home/seedtest/.cache/late"] = file_record(uid=1000)
        return stock, before, after

    def test_a_planted_leftover_is_caught_even_where_stock_varies(self):
        seeddesk = "/home/seedtest/.local/share/stock/seeddesk-data"
        plants = {
            "other content at a varying path": (lambda s, b, a: a["files"].update({self.DATA: file_record(uid=1000, sha256="seeddesk")}), self.DATA),
            "other mode at a varying path": (lambda s, b, a: a["files"].update({self.DATA: file_record(uid=1000, sha256="first", mode="0666")}), self.DATA),
            "other owner at a varying path": (lambda s, b, a: a["files"].update({self.DATA: file_record(uid=0, sha256="first")}), self.DATA),
            "new file beside it": (lambda s, b, a: a["files"].update({self.DATA + "2": file_record(uid=1000, sha256="first")}), self.DATA + "2"),
            "failed helper": (lambda s, b, a: a["runtime_user_units"].update({self.DAEMON: {"load": "loaded", "active": "failed", "sub": "failed"}}), self.DAEMON),
            "other helper": (lambda s, b, a: a["runtime_user_units"].update({"left.service": dict(footprint.HEALTHY_SCOPE)}), "left.service"),
            "raised limit": (lambda s, b, a: a["sysctl"].update({"kernel.example": {"value": "2"}}), "kernel.example"),
            # Equal to a stock snapshot, but never the measurement's to explain.
            "SeedDesk's name": (lambda s, b, a: [data["files"].update({seeddesk: file_record(uid=1000)}) for data in (s, a)], seeddesk),
            "link to SeedDesk": (lambda s, b, a: [data["files"].update({self.DATA + "-link": symlink_record("/opt/seeddesk")}) for data in (s, a)], self.DATA + "-link"),
            "SeedDesk's account": (lambda s, b, a: (a["users"].update({"seeddesk-x": {"uid": 977, "gid": 977}}),
                                                    [data["files"].update({self.DATA + "-owned": file_record(uid=977)}) for data in (s, a)]), self.DATA + "-owned"),
            **{"tree " + path: (lambda s, b, a, path=path: [data["files"].update({path: file_record()}) for data in (s, a)], path)
               for path in ("/etc/left", "/usr/lib/left", "/opt/left", "/boot/left", "/var/lib/dpkg/info/left.list",
                            "/home/seedtest/.config/systemd/user/left.service", "/home/seedtest/.config/autostart/left.desktop")},
            "package": (lambda s, b, a: [data["packages"].update({"left": {"state": "installed", "version": "1"}}) for data in (s, a)], "left"),
            "unit file": (lambda s, b, a: [data["system_units"].update({"left.timer": {"state": "enabled", "preset": "enabled"}}) for data in (s, a)], "left.timer"),
            "group": (lambda s, b, a: [data["groups"].update({"left": {"gid": 977, "members": []}}) for data in (s, a)], "left"),
            "account": (lambda s, b, a: [data["users"].update({"left": {"uid": 978, "gid": 978}}) for data in (s, a)], "left"),
        }
        for name, (plant, key) in plants.items():
            with self.subTest(plant=name):
                snapshots = self.measured()
                plant(*snapshots)
                result = self.judge(*snapshots)
                self.assertEqual(result["verdict"], "failed")
                self.assertIn(key, {entry["key"] for entry in result["unexpected"]})
                self.assertEqual(result["measured"]["count"], 0)

    def test_the_known_gap_is_a_leftover_no_different_from_stock(self):
        # SeedDesk leaves a stock helper running, or a stock file as an earlier stock session had it: nothing in the
        # snapshots tells that from stock. FRESH_INSTALL.md lists this limit.
        stock, before, after = self.measured()
        after["runtime_user_units"][self.DAEMON] = dict(footprint.HEALTHY_SCOPE)
        after["files"][self.DATA] = copy.deepcopy(stock["files"][self.DATA])
        result = self.judge(stock, before, after)
        self.assertEqual((result["verdict"], result["measured"]["count"]), ("passed", 2))
        self.assertEqual({entry["key"] for entry in result["measured"]["items"]}, {self.DAEMON, self.DATA})

    def test_an_unexplained_item_shows_what_stock_held_and_why_the_kernel_is_tainted(self):
        stock, before, after = self.measured()
        after["files"][self.DATA] = file_record(uid=1000, sha256="third")
        after["files"]["/home/seedtest/new"] = file_record(uid=1000)
        before["sysctl"]["kernel.tainted"], after["sysctl"]["kernel.tainted"] = {"value": "0"}, {"value": "4096"}
        after["kernel_warnings"] = ["[    5.1] example: loading out-of-tree module taints kernel."]
        entries = {entry["key"]: entry for entry in self.judge(stock, before, after)["unexpected"]}
        self.assertEqual(entries[self.DATA]["stock_states"]["stock-session-1"]["sha256"], "first")
        self.assertNotIn("stock_states", entries["/home/seedtest/new"])
        self.assertEqual(entries["kernel.tainted"]["kernel_warnings"], {"before": [], "after": after["kernel_warnings"]})
        log = "[1.0] usb: new device\n[2.0] WARNING: CPU: 0 PID: 1 at kernel/x.c:1 f+0x1/0x2\n[2.1] CPU: 0 Tainted: G W\n[3.0] debugging on\n"
        self.assertEqual(footprint_collect.kernel_warnings(log), log.splitlines()[1:3])
        self.assertEqual(len(footprint_collect.kernel_warnings("BUG: x\n" * 99)), 20)

    DISPLAY_WARNING = ("[   28.898335] seeddesk-fresh kernel: WARNING: drivers/gpu/drm/drm_atomic_helper.c:1921 at "
                       "drm_atomic_helper_wait_for_vblanks.part.0+0x240/0x260, CPU#2: kworker/u16:0/12")

    def test_only_the_known_display_warning_in_a_boot_without_seeddesk_is_stock(self):
        warning = self.DISPLAY_WARNING
        for profile in footprint.EXPECTED_BY_PROFILE:
            for name, old, new, warnings, ran, ok in (
                    ("the known warning", "0", "512", [warning], False, True),
                    ("SeedDesk ran in that boot", "0", "512", [warning], True, False),
                    ("nobody says whether it ran", "0", "512", [warning], None, False),
                    ("no reason logged", "0", "512", [], False, False),
                    ("a second warning", "0", "512", [warning, warning], False, False),
                    ("another warning", "0", "512", [warning.replace("wait_for_vblanks", "commit_tail")], False, False),
                    ("another file", "0", "512", [warning.replace("drm_atomic_helper.c", "drm_vblank.c")], False, False),
                    ("a program's own commit", "0", "512", [warning.replace("kworker/u16:0/12", "seeddesk/900")], False, False),
                    ("another flag", "0", "128", [warning], False, False),
                    ("a further flag", "0", "640", [warning], False, False),
                    ("a flag on top of another", "128", "640", [warning], False, False)):
                with self.subTest(profile=profile, case=name):
                    before, after = self.pair(profile=profile)
                    before["sysctl"]["kernel.tainted"], after["sysctl"]["kernel.tainted"] = {"value": old}, {"value": new}
                    after["kernel_warnings"] = warnings
                    if ran is not None:
                        after["seeddesk_ran"] = ran
                    self.assertEqual(self.result(before, after)["verdict"], "passed" if ok else "failed")

    def test_the_recorder_knows_the_boots_in_which_the_desktop_ran(self):
        guest = make_guest(self.temp_dir(), mock=False, run=lambda *args, **kwargs: None, argv=lambda command: [command])
        recorder, verdicts = fresh_install.FootprintRecorder(guest), {}
        first, second, third = (f"{digit * 8}-bbbb-bbbb-bbbb-bbbbbbbbbbbb" for digit in "123")
        for label, boot, tainted in (("before-dependencies", first, "0"), ("after-dependencies", first, "512"),
                                     ("running", second, "512"), ("after-stop", second, "512"), ("after-reboot", third, "512")):
            data = self.snapshot(label)
            data.update(boot_id=boot, kernel_warnings=[self.DISPLAY_WARNING] if tainted != "0" else [])
            data["sysctl"]["kernel.tainted"] = {"value": tainted}
            downloaded = SimpleNamespace(returncode=0, stdout=gzip.compress(json.dumps(data).encode()))
            with patch.object(fresh_install.subprocess, "run", return_value=downloaded):
                recorder.capture(label)
            if recorder.installation_results:
                verdicts[label] = "kernel.tainted" in {entry["key"] for entry in recorder.installation_results[-1]["unexpected"]}
        self.assertEqual(verdicts, {"after-dependencies": False, "running": True, "after-stop": True, "after-reboot": False})

    def test_installation_comparisons_use_the_same_measurement(self):
        stock, before, after = self.measured()
        after["label"] = "running"
        after["files"][self.DATA] = file_record(uid=1000, sha256="first")
        after["files"]["/home/seedtest/.cache/early"] = file_record(uid=1000, sha256="seeddesk")
        after["installation_provenance"] = {"packages": [], "owners": {}, "user": [], "unavailable": None,
                                            "controller": {"schema": 1, "entries": []}}
        result = footprint.classify_install(before, after, frozenset(), footprint.stock_variation(before, [stock]))
        self.assertEqual([entry["key"] for entry in result["unexpected"]], ["/home/seedtest/.cache/early"])
        self.assertEqual([entry["key"] for entry in result["measured"]["items"]], [self.DATA])

    def test_the_recorder_measures_against_every_stock_session_and_refuses_seeddesk_in_one(self):
        def recorder():
            guest = make_guest(self.temp_dir(), mock=False, run=lambda *args, **kwargs: None, argv=lambda command: [command])
            return fresh_install.FootprintRecorder(guest, fresh_install.CONTROL_LABELS)
        def capture(target, data):
            downloaded = SimpleNamespace(returncode=0, stdout=gzip.compress(json.dumps(data).encode()))
            with patch.object(fresh_install.subprocess, "run", return_value=downloaded):
                target.capture(data["label"])
        target, (stock, before, after) = recorder(), self.measured()
        second = self.snapshot(footprint.STOCK_LABELS[1])
        second.update(users=before["users"], sysctl=before["sysctl"], files=before["files"])
        after["label"] = fresh_install.CONTROL_LABELS[0]
        after["files"][self.DATA] = file_record(uid=1000, sha256="first")
        for data in (stock, second, before, after):
            capture(target, data)
        self.assertEqual((target.baseline["label"], target.stock), ("before-dependencies", []))
        self.assertEqual([row["label"] for row in target.variation], list(footprint.STOCK_LABELS))
        self.assertEqual((target.uninstall_results[0]["verdict"], target.uninstall_results[0]["measured"]["count"]), ("passed", 1))
        self.assertNotIn("expected", target.uninstall_results[0])
        for label in (footprint.STOCK_LABELS[0], "before-dependencies"):
            with self.subTest(label=label), self.assertRaisesRegex(fresh_install.Failure, "names SeedDesk: files /var/lib/seeddesk"):
                tainted = self.snapshot(label)
                # The checkout and the tool's own guest setup are there on purpose.
                tainted["files"].update({path: file_record() for path in (
                    "/home/seedtest/SeedDesk/README.md", "/etc/ssh/sshd_config.d/00-seeddesk-harness.conf", "/var/lib/seeddesk")})
                capture(recorder(), tainted)

    def test_each_further_session_settles_and_only_the_baseline_waits_for_late_first_writes(self):
        for profile in guest_profiles.PROFILES.values():
            with self.subTest(profile=profile.name):
                events, guest = [], Mock()
                guest.run.side_effect = lambda name, command, *, sudo: events.append((name, command))
                footprints = SimpleNamespace(guest_directory="/var/tmp/tools", capture=events.append, baseline={
                    "files": {"/home/seedtest/" + profile.stock_first_writes[0]: {}}})
                report = fresh_install.stock_sessions(guest, footprints, lambda title, action: action(),
                                                      lambda label: events.append("reboot " + label), profile)
                self.assertEqual([event if isinstance(event, str) else event[0] for event in events], [
                    "stock-session-1", "reboot stock-session-2", "stock-session-2-settle", "stock-session-2",
                    "reboot stock-session-3", "stock-session-3-settle", "before-dependencies"])
                second, last = (event[1] for event in events if not isinstance(event, str))
                self.assertNotIn("wait_until.py", second)
                for path in profile.stock_first_writes:
                    self.assertIn(f"wait_until.py --exists /home/seedtest/{path} --timeout", last)
                self.assertEqual(list(report["first_writes"].values()), [True] + [False] * (len(profile.stock_first_writes) - 1))


class StockSettlingTests(unittest.TestCase):
    def test_stock_settling_deadline_and_profile_declarations(self):
        import stock_settle
        ticks = [0]
        wait = lambda s: ticks.__setitem__(0, ticks[0] + s)
        probes = Mock(side_effect=[["snap download"], ["apt lock"], []])
        with patch("builtins.print") as output:
            stock_settle.settle(("fixture-lock",), "fixture-socket", 15, probe=probes, clock=lambda: ticks[0], wait=wait)
        self.assertEqual(probes.call_count, 3)
        self.assertIn("settled", output.call_args.args[0])
        ticks[0] = 0
        with patch("builtins.print"), self.assertRaisesRegex(RuntimeError, "baseline not taken"):
            stock_settle.settle((), None, 10, probe=lambda *args: ["busy"], clock=lambda: ticks[0], wait=wait)
        self.assertEqual((guest_profiles.MINT.stock_package_locks, guest_profiles.MINT.stock_snap_socket,
                          guest_profiles.UBUNTU.stock_snap_socket, guest_profiles.ARCH.stock_package_locks),
                         (guest_profiles.UBUNTU.stock_package_locks, None, "/run/snapd.socket", ()))


class ManualPackageScenarioTests(FreshInstallTestCase):
    def test_removal_preserves_absent_shared_directories_and_detects_creation(self):
        work = self.temp_dir()
        shared = work / "shared"
        write_json(work / "metadata.json", {"private": {}, "shared": {str(shared): None}})
        self.patch_object(package_guest, "WORK", work)
        package_guest.removed(atomic_file)
        shared.mkdir()
        with self.assertRaisesRegex(RuntimeError, "changed shared"):
            package_guest.removed(atomic_file)

    def test_original_fixture_archive_has_conflict_and_integrity_metadata(self):
        import tarfile
        archive = self.temp_dir() / "fixture.pkg.tar.xz"
        package_guest.package(archive, package_guest.NEW, conflicts=(package_guest.OLD,))
        with tarfile.open(archive) as source:
            metadata = source.extractfile(".PKGINFO").read().decode()
            self.assertIn("conflict = " + package_guest.OLD, metadata)
            self.assertIn("pkgdesc = " + package_guest.QUESTION, metadata)
            leaf = "usr/share/seeddesk-package-diagnostic/" + package_guest.NEW
            payload = source.extractfile(leaf).read()
            mtree = gzip.decompress(source.extractfile(".MTREE").read()).decode()
            self.assertIn("sha256digest=" + hashlib.sha256(payload).hexdigest(), mtree)
            self.assertEqual(source.getmember(leaf).mode, 0o644)

    def test_policy_failure_restores_all_bytes_and_permissions(self):
        config = self.temp_dir() / "pacman.conf"
        original = "# keep\n[options]\nHoldPkg = stock\n[core]\nServer = mirror\n"
        atomic_file.write_text(config, original)
        config.chmod(0o640)
        with patch.object(package_guest, "CONFIG", config), self.assertRaisesRegex(RuntimeError, "refused"):
            with package_guest.policy(atomic_file, IgnorePkg="target"):
                configured = config.read_text()
                self.assertLess(configured.index("IgnorePkg = target"), configured.index("[core]"))
                raise RuntimeError("refused")
        self.assertEqual(config.read_text(), original)
        self.assertEqual(stat.S_IMODE(config.stat().st_mode), 0o640)

    def test_conflict_cancellation_cleanup_and_proxy_evidence(self):
        root = self.temp_dir()
        guest = make_guest(root)
        guest.answer.side_effect = fresh_install.Failure("the guest asked an unexpected question: Remove fixture? [y/N]")
        for answers in (None, [], [{"prompt": "sudo password:", "bytes": 8}, {"prompt": "Remove fixture? [y/N]", "bytes": 2}]):
            guest.command_results = [{"answers": answers}]
            with self.assertRaisesRegex(fresh_install.Failure, "consumed an answer|evidence is absent"):
                package_scenarios.unexpected(fresh_install, guest)
        guest.command_results = [{"answers": [{"prompt": "sudo password:", "bytes": 8}]}]
        package_scenarios.unexpected(fresh_install, guest)
        self.assertEqual(len(json.loads((root / "package-conflict-refusal.json").read_text())["answers"]), 1)
        cg = Mock(command_results=[{"answers": [{"prompt": "sudo password:", "bytes": 8}]}])
        cg.answer.side_effect = fresh_install.CommandFailure("stopped", 130)
        with self.assertRaisesRegex(fresh_install.Failure, "never reached"):
            package_scenarios.cancelled(fresh_install, cg)
        cg.command_results[0]["answers"].append({"prompt": package_guest.QUESTION, "bytes": 1})
        package_scenarios.cancelled(fresh_install, cg)
        cg.answer.side_effect = None
        with self.assertRaisesRegex(fresh_install.Failure, "returned success"):
            package_scenarios.cancelled(fresh_install, cg)
        fg = make_guest(root)
        fg.run.side_effect = fresh_install.Failure("cleanup refused")
        fg.privileged_output.return_value = json.dumps({"metadata.json": '{"checks":[]}\n'})
        with self.assertRaisesRegex(fresh_install.Failure, "cleanup refused"):
            package_scenarios.finish(fresh_install, fg)
        self.assertIn("metadata.json", json.loads((root / "package-evidence.json").read_text()))
        pg = make_guest(self.temp_dir())
        pg.output.return_value = "current-boot\n"
        for boot in (None, "previous-boot", "current-boot"):
            pg.privileged_output.return_value = json.dumps({"proxy.log": json.dumps({"connect": "archive.archlinux.org", "boot_id": boot}) + "\n"})
            if boot == "current-boot":
                package_scenarios.finish(fresh_install, pg, required_proxy=True)
            else:
                with self.assertRaisesRegex(fresh_install.Failure, "from this boot"):
                    package_scenarios.finish(fresh_install, pg, required_proxy=True)

    def test_packages_mode_refuses_missing_declared_driver_before_execution(self):
        for profile in guest_profiles.PROFILES.values():
            fixture = replace(profile, package_scenario_backend=None)
            with patch.dict(guest_profiles.PROFILES, {profile.name: fixture}), patch.object(fresh_install.subprocess, "call") as process:
                with self.assertRaises(SystemExit):
                    fresh_install.main(["--distro", profile.name, "packages"])
                process.assert_not_called()


class RecoveryTests(FreshInstallTestCase):
    def test_native_discovery_checks_run_after_stop_and_still_require_inventory_refusal(self):
        artifacts = self.temp_dir()
        guest = make_guest(artifacts)
        stopped = False
        plans = []
        def run(name, program, **unused):
            nonlocal stopped
            if name == "recovery-stop":
                stopped = True
            if " uninstall " in program:
                self.assertTrue(stopped, "a live desktop prevents even a dry-run uninstall plan")
                plans.append(name)
            if name == "recovery-uninstall-discovery-refusal":
                atomic_file.write_text(artifacts / (name + ".log"),
                                       "could not locate its claims safely; use --keep-packages")
                raise fresh_install.CommandFailure("inventory unavailable", 75)
            if name == "recovery-uninstall-plan":
                atomic_file.write_text(artifacts / (name + ".log"),
                                       "Remove seeddesk-host-install with pacman")
        guest.run.side_effect = run
        guest.output.return_value = "stock-package\ndpkg\n"
        with patch.object(fresh_install, "installed_root_controller", return_value="/maintenance/controller"):
            recovery_scenarios.uninstall(fresh_install, guest)
        self.assertEqual(plans, ["recovery-uninstall-discovery-refusal", "recovery-uninstall-plan", "recovery-uninstall"])
        guest.run.assert_any_call("recovery-native-inventory-restore", recovery_scenarios.command("config-restore"), sudo=True)

    def test_expected_guest_gate_refusal_preserves_output_without_a_host_marker_line(self):
        raw = "SeedDesk host unusable: host distribution unsupported\nmake: check failed\n"
        with patch.object(recovery_guest.subprocess, "run", return_value=SimpleNamespace(returncode=2, stdout=raw)) as run, \
                patch("sys.stdout", new_callable=io.StringIO) as output:
            with self.assertRaises(SystemExit) as ended:
                recovery_guest.gate_refusal(Path("/checkout"))
            self.assertEqual(ended.exception.code, 2)
            self.assertEqual(json.loads(output.getvalue()), {"exit_status": 2, "output": raw})
            self.assertFalse(any(line.startswith("SeedDesk host unusable:") for line in output.getvalue().splitlines()))
            self.assertEqual(run.call_args.args[0], ["make", "check"])
            self.assertEqual(run.call_args.kwargs["cwd"], Path("/checkout"))

    def test_restart_observation_and_cleanup_evidence(self):
        before = {"session_id": "before", "broker_build_id": "build", "desktop_build_id": "build"}
        for replaced in (True, False):
            after = dict(before, session_id="after" if replaced else "before")
            recovery_scenarios.same_identity(fresh_install, before, after, replaced=replaced)
            for key, bad in (("session_id", "before" if replaced else "after"), ("broker_build_id", "foreign"), ("desktop_build_id", None)):
                with self.assertRaises(fresh_install.Failure):
                    recovery_scenarios.same_identity(fresh_install, before, dict(after, **{key: bad}), replaced=replaced)
        root = self.temp_dir()
        guest = make_guest(root)
        for data in ({}, {"session_id": "session", "broker_build_id": "build"}):
            raw = json.dumps(data)
            with patch.object(fresh_install, "observe_desktop", return_value=raw), self.assertRaises(fresh_install.Failure):
                recovery_scenarios.observation(fresh_install, guest, "observed")
            self.assertEqual((root / "observed.json").read_text(), raw)
        guest.run.side_effect = fresh_install.Failure("restoration failed")
        guest.privileged_output.return_value = json.dumps({"policy-unknown.json": '{"status":0}'})
        with self.assertRaises(fresh_install.Failure):
            recovery_scenarios.finish(fresh_install, guest)
        self.assertIn("policy-unknown.json", json.loads((root / "recovery-evidence.json").read_text()))

    def test_identity_restoration_preserves_symlink_target_bytes_owner_and_mode(self):
        root = write_tree(self.temp_dir(), {"vendor": (b"ID=fixture\n", 0o640)})
        target, link = root / "vendor", root / "identity"
        link.symlink_to(target.name)
        original = recovery_guest.record(link)
        atomic_file.write_bytes(link, recovery_guest.UNKNOWN)
        recovery_guest.restore(atomic_file, link, original)
        self.assertTrue(link.is_symlink() and recovery_guest.record(link) == original)
        replacement = root / "replacement"
        atomic_file.write_bytes(replacement, b"ID=other\n")
        link.unlink()
        link.symlink_to(replacement.name)
        with self.assertRaisesRegex(RuntimeError, "changed its target"):
            recovery_guest.restore(atomic_file, link, original)
        self.assertEqual(replacement.read_bytes(), b"ID=other\n")


class InspectTests(FreshInstallTestCase):
    def test_source_requires_own_compatible_recipe_and_regular_guest(self):
        import execution
        import inspect_guest
        root = self.temp_dir()
        directory = write_tree(root / ".artifacts/fresh-install/source", {
            "guest.qcow2": b"fixture", "guest.qcow2.vars.fd": b"fixture", ".run.lock": b"fixture",
        })
        profile = SimpleNamespace(name="fixture", base_name="fixture.qcow2", uefi=True)
        base = dict(schema_version=1, profile=profile.name, image=profile.base_name,
                    verdict="failed", keep=True, working_directory=str(directory))
        for mut in ({}, {"verdict": "running"}, {"verdict": "running", "image": None}, {"verdict": "interrupted", "image": None}):
            rec = {k: v for k, v in {**base, **mut}.items() if v is not None}
            write_json(directory / "summary.json", rec)
            self.assertEqual(inspect_guest.source(root, directory, profile), (directory, rec))
        for mut in ({"image": None}, {"verdict": "interrupted", "image": "foreign.qcow2"}):
            write_json(directory / "summary.json", {k: v for k, v in {**base, **mut}.items() if v is not None})
            with self.assertRaisesRegex(ValueError, "compatible kept"):
                inspect_guest.source(root, directory, profile)
        write_json(directory / "summary.json", base)
        self.assertEqual(execution.last_guest_disk(directory), directory / "guest.qcow2")
        write_tree(directory, {"guest-footprint.qcow2": b"fixture", "guest-footprint.qcow2.vars.fd": b"fixture"})
        inspect_guest.source(root, directory, profile)
        self.assertEqual(execution.last_guest_disk(directory), directory / "guest-footprint.qcow2")
        (directory / "guest-footprint.qcow2.vars.fd").unlink()
        (directory / "guest-footprint.qcow2.vars.fd").symlink_to("guest.qcow2.vars.fd")
        with self.assertRaisesRegex(ValueError, "regular kept"):
            inspect_guest.source(root, directory, profile)
        for name in ("guest-footprint.qcow2", "guest-footprint.qcow2.vars.fd"):
            (directory / name).unlink()
        (directory / "guest.qcow2").unlink()
        (directory / "guest.qcow2").symlink_to("guest.qcow2.vars.fd")
        with self.assertRaisesRegex(ValueError, "regular kept"):
            inspect_guest.source(root, directory, profile)
        with self.assertRaisesRegex(ValueError, "own kept"):
            inspect_guest.source(root, root, profile)

    def test_unfinished_source_cannot_boot_while_its_kernel_run_lease_is_held(self):
        import execution
        import inspect_guest
        root = self.temp_dir()
        directory = write_tree(root / ".artifacts/fresh-install/source", {"guest.qcow2": b"fixture"})
        profile = SimpleNamespace(name="fixture", base_name="fixture.qcow2", uefi=False)
        record = dict(schema_version=1, profile=profile.name, verdict="running", keep=True,
                      working_directory=str(directory))
        f = SimpleNamespace(ROOT=root, guest_profiles=SimpleNamespace(selected=lambda _: profile),
                            require_host=Mock(), Failure=fresh_install.Failure)
        arguments = SimpleNamespace(source_artifacts=directory, cache=root / "cache",
                                    artifact_directory=root / "inspection")
        for verdict in ("running", "interrupted"):
            with self.subTest(verdict=verdict):
                record["verdict"] = verdict
                write_json(directory / "summary.json", record)
                with execution.run_lease(directory), patch.object(inspect_guest.subprocess, "run") as command:
                    with self.assertRaisesRegex(fresh_install.Failure, "still in use; inspect did not boot"):
                        inspect_guest.run(f, arguments)
                    command.assert_not_called()
                self.assertEqual(json.loads((directory / "summary.json").read_text()), record)

    def test_stderr_path_is_bounded_data_and_cannot_be_shell_source(self):
        import inspect_guest
        source = {"target": "/home/fixture/$(not-a-command); 'log'"}
        arguments = shlex.split(inspect_guest.stderr_command(source))
        self.assertEqual(arguments[:3], ["python3", "-B", "-c"])
        self.assertEqual(json.loads(arguments[-1]), source)
        for path in (None, "relative", "/log\ncommand", "/" + "x" * 4096):
            with self.assertRaises(ValueError):
                inspect_guest.stderr_command({"target": path})


class ManualUpdateTests(FreshInstallTestCase):
    def test_update_snapshot_never_locks_the_product_and_retries_changed_publications(self):
        for change in (None, "schedule", "directory", "content", "query-failure", "continuous"):
            with self.subTest(change=change):
                work = self.temp_dir()
                schedule = {"next_refresh": 42, "usable": True, "failures": 0}
                write_tree(work, {"cache/sync/core.db": "old", "cache/.refresh.json": json.dumps(schedule), "requests.json": "[]"})
                cache = work / "cache"
                sync = cache / "sync"
                queries = []
                def query(database=None):
                    queries.append(database)
                    content = (sync / "core.db").read_text()
                    if len(queries) == 1 or change == "continuous":
                        if change == "schedule":
                            write_json(cache / ".refresh.json", {**schedule, "next_refresh": 99})
                        elif change == "directory":
                            sync.rename(cache / "previous-sync")
                            sync.mkdir()
                            atomic_file.write_text(sync / "core.db", "new")
                        elif change in ("content", "query-failure", "continuous"):
                            atomic_file.write_text(sync / "core.db", "new-" + str(len(queries)))
                        if change == "query-failure":
                            raise RuntimeError("native query raced publication")
                    return {"raw": content, "updates": {"fixture": content}}
                actual_tree = update_guest.tree
                def tree(path):
                    return {"host.db": "unchanged"} if path == Path("/var/lib/pacman/sync") else actual_tree(path)
                with patch.object(update_guest, "WORK", work), patch.object(update_guest, "cache", return_value=cache), \
                     patch.object(update_guest, "cache_lease", side_effect=AssertionError("observer took product lease")), \
                     patch.object(update_guest, "tree", side_effect=tree), \
                     patch.object(update_guest, "updates", side_effect=query), patch.object(update_guest, "helpers", return_value=[]):
                    if change == "continuous":
                        with self.assertRaisesRegex(RuntimeError, "no complete evidence"):
                            update_guest.status(full=True)
                        self.assertEqual(len(queries), 16)
                        continue
                    snapshot = update_guest.status(full=True)
                self.assertEqual(snapshot["host"], snapshot["private"])
                self.assertEqual(snapshot["private"]["raw"], (sync / "core.db").read_text())
                self.assertEqual(snapshot["private_sync"], actual_tree(sync))
                self.assertEqual(snapshot["schedule"]["next_refresh"], 99 if change == "schedule" else 42)
                self.assertEqual(len(queries), 2 if change is None else 3 if change == "query-failure" else 4)

    @staticmethod
    def limits():
        return "Limit Soft Limit Hard Limit Units\n" + "\n".join(
            name + (" 2048 4096 files" if name == "Max open files" else " unlimited unlimited")
            for name, _number in update_guest.LIMIT_RESOURCES)

    def test_refresh_context_measures_the_named_worker_and_its_unit_instead_of_the_leader(self):
        uid = os.getuid()
        common = f"Uid:\t{uid} {uid} {uid} {uid}\nGroups:\t{os.getgid()}\nNoNewPrivs:\t1\nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\n"
        proc = write_tree(self.temp_dir(), {
            "123/comm": "seeddesk-deskto\n",
            "123/status": common + "PPid:\t1\nSeccomp:\t0\nSeccomp_filters:\t0\n",
            "123/stat": "123 (seeddesk-desktop) " + " ".join(["S"] + ["0"] * 18 + ["42"]),
            "123/cgroup": "0::/user.slice/session-24.scope/seeddesk-generation\n",
            "123/task/456/comm": "seeddesk-packag\n",
            "123/task/456/status": common + "Seccomp:\t2\nSeccomp_filters:\t3\n",
            "123/task/456/cgroup": "0::/user.slice/session-24.scope/seeddesk-generation\n",
            "123/task/456/limits": self.limits(),
            "123/task/456/environ": b"PATH=/usr/bin:/bin\0TMPDIR=/fixture-private-tmp\0UNRELATED=excluded\0",
            "1/comm": "systemd\n",
            "1/status": common + "PPid:\t0\nSeccomp:\t0\nSeccomp_filters:\t0\n",
            "1/stat": "1 (systemd) " + " ".join(["S"] + ["0"] * 18 + ["1"]),
            "1/cgroup": "0::/init.scope\n",
        })
        for directory in (proc / "123/task/456/ns", proc / "1/ns"):
            directory.mkdir(parents=True)
            for name in ("mnt", "ipc", "net"):
                (directory / name).symlink_to(name + ":[fixture]")
        with patch.object(update_guest, "identity", return_value=SimpleNamespace(pw_uid=uid)), \
             patch.object(update_guest, "native", return_value={"status": 0, "stdout": "SystemCallFilter=~@ipc\n"}) as command:
            context = update_guest.generation_context(proc)
        self.assertEqual((context["pid"], context["tid"], context["start_ticks"]), (123, 456, "42"))
        self.assertEqual(context["status"]["Seccomp"], "2")
        self.assertEqual(context["status"]["Seccomp_filters"], "3")
        self.assertEqual(context["leader_status"]["Seccomp"], "0")
        self.assertEqual(context["unit"], "session-24.scope")
        self.assertEqual(context["unit_properties"]["stdout"], "SystemCallFilter=~@ipc\n")
        self.assertEqual(context["limits"], self.limits())
        self.assertEqual(context["environment"]["TMPDIR"], "/fixture-private-tmp")
        self.assertIsNone(context["environment"]["HOME"])
        self.assertNotIn("UNRELATED", context["environment"])
        self.assertIn("SystemCallFilter", command.call_args.args[0])
        self.assertEqual([(item["pid"], item["ppid"]) for item in context["ancestry"]], [(123, 1), (1, 0)])

    def test_refresh_ancestry_keeps_the_filter_transition_and_parent_unit_properties(self):
        proc = self.temp_dir()
        for pid, parent, filters, unit in ((123, 12, 2, "session-24.scope"),
                                          (12, 1, 1, "greeter.service"), (1, 0, 0, "init.scope")):
            write_tree(proc / str(pid), {
                "comm": "fixture\n",
                "status": f"PPid:\t{parent}\nSeccomp:\t{2 if filters else 0}\nSeccomp_filters:\t{filters}\n",
                "stat": f"{pid} (fixture) " + " ".join(["S"] + ["0"] * 18 + [str(pid)]),
                "cgroup": "0::/" + unit + "\n",
            })
        with patch.object(update_guest, "native", return_value={"status": 0, "stdout": "SystemCallFilter=~@ipc\n"}) as command:
            records = update_guest.process_ancestry(123, proc)
        self.assertEqual([(item["pid"], item["status"]["Seccomp_filters"]) for item in records],
                         [(123, "2"), (12, "1"), (1, "0")])
        self.assertEqual(records[1]["unit_properties"]["greeter.service"]["stdout"], "SystemCallFilter=~@ipc\n")
        for call in command.call_args_list:
            self.assertIn("SystemCallErrorNumber", call.args[0])
            self.assertIn("RestrictSUIDSGID", call.args[0])
        atomic_file.write_text(proc / "1/status", "PPid:\t123\n")
        with patch.object(update_guest, "native", return_value={}), self.assertRaisesRegex(RuntimeError, "invalid parent chain"):
            update_guest.process_ancestry(123, proc)

    def test_refresh_probe_keeps_raw_failures_and_checks_host_indexes_without_reusing_private_dbs(self):
        for changed in (False, True):
            with self.subTest(changed=changed):
                work = self.temp_dir()
                (work / ".cache").mkdir()
                unit = work / "relay.service"
                atomic_file.write_text(unit, "owned fixture unit")
                owner = SimpleNamespace(pw_uid=os.getuid(), pw_gid=os.getgid(), pw_dir=str(work))
                context = {"pid": 123, "start_ticks": "42", "namespaces": {"ipc": "ipc:[fixture]"},
                           "limits": self.limits(), "environment": {},
                           "groups": [os.getgid()], "status": {"Seccomp": "0", "CapEff": "0000000000000000",
                                                           "CapBnd": "0000000000000000", "NoNewPrivs": "0"}}
                host_reads, databases, commands = [], [], []
                def snapshot(path):
                    if path == Path("/var/lib/pacman/sync"):
                        host_reads.append(path)
                        return {"core.db": "changed" if changed and len(host_reads) == 2 else "original"}
                    return {}
                def native(arguments, **kwargs):
                    commands.append(arguments)
                    if arguments[1:3] == ["is-active", unit.name]:
                        return {"status": 3}
                    db = next((arg.split("=", 1)[1] for arg in arguments if arg.startswith("CHECKUPDATES_DB=")), None)
                    if db:
                        databases.append(Path(db))
                        self.assertEqual(os.readlink(Path(db) / "local"), "/var/lib/pacman/local")
                        self.assertEqual((Path(db) / "sync").stat().st_uid, owner.pw_uid)
                        self.assertIn(-9, kwargs["accepted"])
                        return {"arguments": arguments, "status": 1, "stdout": "raw output\n", "stderr": "raw native refusal\n"}
                    return {"arguments": arguments, "status": 0, "stdout": "", "stderr": ""}
                with patch.object(update_guest, "WORK", work), patch.object(update_guest, "UNIT", unit), \
                     patch.object(update_guest, "identity", return_value=owner), \
                     patch.object(update_guest, "read_state", return_value={"unit": update_guest.metadata(unit)}), \
                     patch.object(update_guest, "generation_context", return_value=context), \
                     patch.object(update_guest, "filesystem_context", return_value={"paths": {}}), \
                     patch.object(update_guest, "tree", side_effect=snapshot), \
                     patch.object(update_guest, "native", side_effect=native):
                    if changed:
                        with self.assertRaisesRegex(RuntimeError, "host sync database"):
                            update_guest.refresh_diagnostics()
                    else:
                        update_guest.refresh_diagnostics()
                result = json.loads((work / "refresh-diagnostics.json").read_text())
                self.assertEqual(len(result["commands"]), 6)
                self.assertEqual(result["failures"], [])
                self.assertEqual(len(set(databases)), 6)
                self.assertTrue(all(not path.exists() for path in databases))
                self.assertEqual(commands[-1], ["systemctl", "stop", unit.name])
                for record in result["commands"]:
                    self.assertEqual((record["status"], record["stdout"], record["stderr"]),
                                     (1, "raw output\n", "raw native refusal\n"))
                    if record["probe"].endswith("/pacman"):
                        self.assertIn("--dbpath", record["arguments"])
                        self.assertIn("--logfile", record["arguments"])
                    if record["probe"].startswith("generation/"):
                        self.assertEqual(record["arguments"][:3], ["/usr/bin/nsenter", "--target", "123"])
                self.assertEqual(result["host_before"] == result["host_after"], not changed)

    def test_namespace_probe_guards_limits_and_evidence_export(self):
        import resource
        with self.assertRaisesRegex(RuntimeError, "cannot be copied safely"):
            update_guest.probe_command(["/usr/bin/fakeroot", "--", "/usr/bin/true"], Path("/private-db"),
                                       {"pid": 123, "status": {"Seccomp": "2", "CapEff": "0000000000000000"}})
        ctx = {"status": {"Seccomp": "2", "Seccomp_filters": "1", "CapEff": "0000000000000000"}}
        self.assertEqual(update_guest.probe_reproduction(ctx), "reproduced without the connect-only guard filter")
        for filters in ("0", "2", "3", None):
            with self.subTest(filters=filters), self.assertRaisesRegex(RuntimeError, "cannot be copied safely"):
                ctx["status"]["Seccomp_filters"] = filters
                update_guest.probe_reproduction(ctx)
        limits = dict(update_guest.resource_limits(self.limits()))
        self.assertEqual((limits[resource.RLIMIT_NOFILE], limits[resource.RLIMIT_CPU]),
                         ((2048, 4096), (resource.RLIM_INFINITY, resource.RLIM_INFINITY)))
        with self.assertRaisesRegex(RuntimeError, "limits are incomplete"):
            update_guest.resource_limits("Max open files 2048 4096 files\n")
        root = self.temp_dir()
        guest = make_guest(root)
        guest.run.side_effect = fresh_install.Failure("probe refused")
        raw = json.dumps({"refresh-diagnostics.json": '{"host_before":{},"host_after":{}}'})
        guest.privileged_output.return_value = raw
        with self.assertRaisesRegex(fresh_install.Failure, "probe refused"):
            update_scenarios.diagnose(guest)
        self.assertEqual((root / "native-refresh-evidence.json").read_text(), raw)

    @staticmethod
    def document(rows=(), count=None):
        nodes = [{"control_id": "warnings-title", "role": "label", "value": {
            "kind": "text", "text": f"Warnings ({len(rows) if count is None else count})", "complete": True}}]
        nodes.extend({"control_id": "warning-" + f"{index:032x}.123456789abcdef0", "role": "warning",
                      "value": {"kind": "text", "text": text, "complete": True, "selection": None}}
                     for index, text in enumerate(rows))
        return {"schema": 1, "session_id": "fixture-session", "broker_build_id": "broker-build",
                "desktop_build_id": "desktop-build", "sources": [{"application_id": "seeddesk-desktop",
                "window": None, "build_id": "desktop-build", "status": "complete",
                "nodes_complete": True, "nodes_total": len(nodes), "nodes": nodes}]}

    def test_complete_warning_text_requires_exact_source_and_full_values(self):
        good = self.document(("package\n1 installed; 2 available; source",))
        count, rows, _ = update_scenarios.warning_page(good)
        self.assertEqual(count, 1)
        self.assertEqual(list(rows.values()), ["package\n1 installed; 2 available; source"])
        variants = []
        for change in ({"status": "truncated"}, {"nodes_complete": False},
                       {"nodes_total": 999}, {"build_id": "foreign-build"},
                       {"window": 7}, {"application_id": "another-application"}):
            document = copy.deepcopy(good)
            document["sources"][0].update(change)
            variants.append(document)
        for index, field, value in ((0, "complete", False), (1, "complete", False),
                                   (1, "selection", {"start": 0, "end": 1}), (1, "kind", "number")):
            document = copy.deepcopy(good)
            document["sources"][0]["nodes"][index]["value"][field] = value
            variants.append(document)
        duplicate = copy.deepcopy(good)
        duplicate["sources"].append(duplicate["sources"][0])
        variants.append(duplicate)
        for document in variants:
            with self.subTest(document=document), self.assertRaises(ValueError):
                update_scenarios.warning_page(document)

    def test_native_warnings_require_exact_versions_holds_sources_and_no_extra_rows(self):
        expected = {"pkg": {"installed": "1:2-1", "available": "1:3-2", "held": True}}
        wanted = update_scenarios.expected_text("pkg", expected["pkg"], update_scenarios.FRESH_SOURCE)
        self.assertIsNone(update_scenarios.notice_mismatch({"one": wanted, "other": "Another provider\nOther detail"}, expected, update_scenarios.FRESH_SOURCE))
        for rows in ({}, {"one": wanted.replace("1:3-2", "1:3-1")},
                     {"one": wanted.replace("; held by package configuration", "")},
                     {"one": wanted.replace(update_scenarios.FRESH_SOURCE, "saved package lists; may be out of date")},
                     {"one": wanted, "extra": wanted.replace("pkg\n", "old-package\n")},
                     {"one": wanted, "duplicate": wanted}):
            self.assertIsNotNone(update_scenarios.notice_mismatch(rows, expected, update_scenarios.FRESH_SOURCE))
        self.assertIsNotNone(update_scenarios.notice_mismatch({"one": wanted}, {}, update_scenarios.FRESH_SOURCE))
        self.assertIsNotNone(update_scenarios.notice_mismatch({"one": wanted}, expected, update_scenarios.FRESH_SOURCE, ("pkg",)))

    def test_warning_observation_handles_locked_and_idle_sessions(self):
        locked = self.document()
        locked["sources"][0].update(nodes=[], nodes_total=0, authentication={"phase": "idle", "can_begin": True})
        with patch.object(update_scenarios, "inventory", return_value=locked), self.assertRaisesRegex(ValueError, "Authentication"):
            update_scenarios.all_warnings(SimpleNamespace(seeddesk_login=lambda _: {"LockedHint": "no"}), Mock(), "locked")
        unlocked = self.document()
        unlocked["sources"][0].update(nodes=[], nodes_total=0, authentication={"phase": "inactive", "can_begin": False})
        f, root = SimpleNamespace(seeddesk_login=lambda _: {"LockedHint": "yes"}), self.temp_dir()
        guest = make_guest(root)
        with patch.object(update_scenarios.recovery_scenarios, "unlock") as unlock, \
                patch.object(update_scenarios, "inventory", return_value=unlocked):
            self.assertEqual(update_scenarios.all_warnings(f, guest, "unlocked"), {})
            unlock.assert_called_once_with(f, guest)
        self.assertEqual(json.loads((root / "unlocked-inventory.json").read_text()), [unlocked])

    def test_unlock_wake_receipts_require_a_new_same_source_key_pair(self):
        before = {"session_id": "session", "broker_build_id": "broker", "desktop_build_id": "desktop",
                  "input": {"source_epoch": 2, "ordered": True, "settled": {"source_epoch": 2, "serial": 10}}}
        after = copy.deepcopy(before)
        after["input"]["events"] = [{"event": {"kind": "key", "source_epoch": 2, "serial": serial,
            "device_incarnation": 3, "device_serial": serial}, "broker_routed": True, "generation": "applied"}
            for serial in (11, 12)]
        self.assertEqual(len(recovery_scenarios.wake_key_pair(before, after)), 2)
        variants = []
        for key in ("session_id", "broker_build_id", "desktop_build_id"):
            wrong = copy.deepcopy(after)
            wrong[key] = "foreign"
            variants.append(wrong)
        for patch_value in ({"ordered": False}, {"source_epoch": 3}, {"events": []},
                            {"events": after["input"]["events"][:1]}):
            wrong = copy.deepcopy(after)
            wrong["input"].update(patch_value)
            variants.append(wrong)
        for patch_value in ({"serial": 10}, {"source_epoch": 1}, {"device_incarnation": 4}, {"device_serial": 99}):
            wrong = copy.deepcopy(after)
            wrong["input"]["events"][1]["event"].update(patch_value)
            variants.append(wrong)
        for wrong in variants:
            with self.subTest(wrong=wrong):
                self.assertEqual(recovery_scenarios.wake_key_pair(before, wrong), [])

    def test_schedule_completion_query_parsing_and_file_restoration(self):
        value = {"now": 1000, "schedule_mtime_ns": 42, "schedule": {"usable": True, "failures": 0, "next_refresh": 0}}
        self.assertFalse(update_scenarios.schedule_completed(value, True, 0, 41))
        value["schedule"]["next_refresh"] = 4600
        for ok, fails, mtime, expected in ((True, 0, 42, False), (True, 1, 41, False), (False, 0, 41, False), (True, 0, 41, True)):
            self.assertEqual(update_scenarios.schedule_completed(value, ok, fails, mtime), expected)
        record = {"status": 0, "stdout": "pkg 1 -> 2 [ignored]\n", "stderr": ""}
        self.assertEqual(update_guest.parse_updates(record)["updates"], {"pkg": {"installed": "1", "available": "2", "held": True}})
        self.assertEqual(update_guest.parse_updates({"status": 1, "stdout": "", "stderr": ""})["updates"], {})
        for bad in ({**record, "status": 1}, {**record, "stderr": "error: database unavailable"},
                    {**record, "stdout": "", "status": 2}, {**record, "stdout": record["stdout"] * 2},
                    {**record, "stdout": "pkg 1 -> 2 [unknown]\n"}, {**record, "stdout": "pkg -> 2\n"}):
            with self.assertRaises(RuntimeError):
                update_guest.parse_updates(bad)
        work = write_tree(self.temp_dir(), {"original": (b"fixture bytes\n", 0o640)})
        original = work / "original"
        with patch.object(update_guest, "WORK", work):
            saved = update_guest.save_file(original, "saved")
            atomic_file.write_bytes(original, b"changed")
            original.chmod(0o600)
            update_guest.restore_file(saved)
        self.assertEqual((update_guest.metadata(original), original.read_bytes()),
                         ({k: saved[k] for k in update_guest.metadata(original)}, b"fixture bytes\n"))

    def test_withheld_helper_restores_exactly_and_refuses_foreign_replacements(self):
        work = write_tree(self.temp_dir(), {"program": (b"original helper\n", 0o755), "state.json": "{}"})
        program = work / "program"
        original = update_guest.metadata(program)
        self.patch_object(update_guest, "WORK", work)
        update_guest.withhold_program(program)
        self.assertFalse(program.exists())
        update_guest.restore_program()
        self.assertEqual(update_guest.metadata(program), original)
        update_guest.withhold_program(program)
        atomic_file.write_bytes(program, b"foreign replacement")
        with self.assertRaisesRegex(RuntimeError, "Refusing to replace"):
            update_guest.restore_program()
        self.assertEqual(program.read_bytes(), b"foreign replacement")
        program.unlink()
        program.symlink_to(work / "absent-target")
        with self.assertRaisesRegex(RuntimeError, "regular diagnostic input"):
            update_guest.restore_program()
        self.assertTrue(program.is_symlink())
        program.unlink()
        update_guest.restore_program()
        # Cleanup must also accept an interrupted unlink's exact original.
        record = update_guest.save_file(program, "helper.executable.original")
        update_guest.update_state(withheld_program=record)
        update_guest.restore_program()
        self.assertEqual(update_guest.metadata(program), original)

    def test_cleanup_attempts_other_inputs_after_one_restore_fails_and_keeps_evidence(self):
        work = self.temp_dir()
        state = {"unit": None, "routes": [], "removed": [], "archives": {}, "created_marker_parents": [],
                 "inputs": [{"path": "one"}, {"path": "two"}]}
        write_json(work / "state.json", state)
        with patch.object(update_guest, "WORK", work), patch.object(update_guest, "UNIT", work / "missing-unit"), \
             patch.object(update_guest, "network"), patch.object(update_guest, "restore_file", side_effect=(RuntimeError("refused"), None)) as restore:
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                update_guest.cleanup()
            self.assertEqual(restore.call_count, 2)
        result = json.loads((work / "cleanup.json").read_text())
        self.assertFalse(result["complete"])
        self.assertEqual(result["failures"], [{"operation": "one", "error": "refused"}])
        guest = make_guest(work)
        guest.run.side_effect = fresh_install.Failure("cleanup refused")
        guest.privileged_output.return_value = json.dumps({"cleanup.json": json.dumps(result)})
        with self.assertRaisesRegex(fresh_install.Failure, "cleanup refused"):
            update_scenarios.finish(fresh_install, guest)
        self.assertIn("cleanup.json", json.loads((work / "update-evidence.json").read_text()))

    def test_update_mode_refuses_missing_recipe_facts_and_incompatible_modes_before_execution(self):
        for profile in guest_profiles.PROFILES.values():
            for change in ({"update_scenario_backend": None}, {"update_mirror": None},
                           {"update_mirror": "http://insecure"}, {"update_mirror": "https://mirror/other-path"},
                           {"update_prepare_steps": ()}):
                with patch.dict(guest_profiles.PROFILES, {profile.name: replace(profile, **change)}), patch.object(fresh_install.subprocess, "call") as process:
                    with self.assertRaises(SystemExit):
                        fresh_install.main(["--distro", profile.name, "run", "--update-notices"])
                    process.assert_not_called()
        for flag in ("--footprint", "--answer-prompt", "--validated", "--installed-recovery"):
            with patch.object(fresh_install.subprocess, "call") as process:
                with self.assertRaises(SystemExit):
                    fresh_install.main(["--distro", "arch", "run", "--update-notices", flag])
                process.assert_not_called()
