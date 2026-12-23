"""Fedora profile, kickstart and rpm/dnf fixtures; these tests never boot a guest."""

import base64
import copy
import dataclasses
import hashlib
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import atomic_file
import desktop_checks
import develop_guest
import fedora_install
import footprint
import footprint_collect
import fresh_install
import guest_profiles
import inspect_guest
import probe_packages
import ubuntu_install
from fixture_support import (
    FootprintTestCase,
    FreshInstallTestCase,
    admitted_sds,
    control_evidence_snapshots,
    dir_record,
    file_record,
    make_guest,
    make_kept_run,
    make_sds_cache_parts,
    symlink_record,
    write_stubs,
    write_tree,
)

KEY = b"ssh-ed25519 Zml4dHVyZQ== seeddesk-fresh-install\n"
GRUB = ("search --no-floppy --set=root -l 'Fedora-E-dvd-x86_64-44'\n"
        "menuentry 'Install Fedora 44' {\n"
        "\tlinux /images/pxeboot/vmlinuz inst.stage2=hd:LABEL=Fedora-E-dvd-x86_64-44 quiet\n"
        "\tinitrd /images/pxeboot/initrd.img\n}\n")


class FedoraProfileTests(FreshInstallTestCase):
    def test_an_emptied_release_tree_passes_the_download_to_fedoras_archive(self):
        payload = b"netinstall medium"
        profile = dataclasses.replace(guest_profiles.FEDORA, iso_sha256=hashlib.sha256(payload).hexdigest())
        self.patch_object(fresh_install, "log")
        for status, fetched in ((22, [profile.iso_url, *profile.iso_archive_urls]), (7, [profile.iso_url])):
            calls = []

            def run(command, **options):
                calls.append(command[-1])
                if command[-1] == profile.iso_url:
                    return subprocess.CompletedProcess(command, status)
                atomic_file.write_bytes(Path(command[command.index("--output") + 1]), payload)
                return subprocess.CompletedProcess(command, 0)

            with self.subTest(status=status), patch.object(fresh_install.subprocess, "run", side_effect=run):
                directory = self.temp_dir()
                if status == 22:
                    self.assertEqual(fresh_install.ensure_iso(directory, None, profile).read_bytes(), payload)
                else:
                    # Curl's HTTP error alone means the tree may have moved; a network failure does not.
                    with self.assertRaises(subprocess.CalledProcessError):
                        fresh_install.ensure_iso(directory, None, profile)
                self.assertEqual(calls, fetched)

    def test_netinstall_pin_and_stock_recipe(self):
        profile = guest_profiles.FEDORA
        self.assertIs(guest_profiles.PROFILES["fedora"], profile)
        self.assertEqual((profile.package_backend, profile.installer, profile.display_manager), ("rpm", "anaconda", "gdm"))
        self.assertTrue(profile.uefi)
        self.assertEqual(profile.iso_name, "Fedora-Everything-netinst-x86_64-44-1.7.iso")
        self.assertEqual(profile.iso_sha256, "bd285201494dd0ba09b54d05ac707de1401668b8512a573edb5922dcf9d7067e")
        self.assertTrue(profile.iso_url.endswith("/releases/44/Everything/x86_64/iso/" + profile.iso_name))
        self.assertEqual(profile.iso_archive_urls, (profile.iso_url.replace(
            "/pub/fedora/linux/", "/pub/archive/fedora/linux/", 1),))
        self.assertEqual(profile.boot_members, ("images/pxeboot/vmlinuz", "images/pxeboot/initrd.img", "EFI/BOOT/grub.cfg"))
        self.assertIn("/usr/lib/sysimage/rpm/.rpm.lock", profile.stock_package_locks)
        self.assertEqual([step[1] for step in profile.stock_steps], ["stock-package-service", "dnf-upgrade", "git-and-make"])
        # A runtime mask ends with the reboot after the stock steps.
        self.assertIn("mask --runtime --now dnf5daemon-server.service", profile.stock_steps[0][2])
        self.assertIn("rpm -qa", profile.package_inventory)
        self.assertTrue(all(profile.seeddesk_unsupported is None for profile in guest_profiles.PROFILES.values()))
        self.assertTrue(all(profile.development_unsupported is None for profile in guest_profiles.PROFILES.values()))
        self.assertEqual([step[1] for step in profile.development_steps], ["development-overlay-tools"])
        self.assertIn("cloud-utils-growpart btrfs-progs", profile.development_steps[0][2])

    def test_access_denials_search_every_boot_and_keep_no_match_successful(self):
        command = guest_profiles.FEDORA.access_denials_command
        self.assertTrue(all(profile.access_denials_command is None for profile in guest_profiles.PROFILES.values()
                            if profile.name != "fedora"))
        self.assertNotIn("-ts", command)
        self.assertNotIn("setenforce", command)
        bin_directory = self.temp_dir()
        for mode, ausearch_status, expected in (("Enforcing", 1, 0), ("Enforcing", 0, 0),
                                                ("Enforcing", 10, 1), (None, 0, 1)):
            with self.subTest(mode=mode, ausearch_status=ausearch_status):
                write_stubs(bin_directory, {
                    "getenforce": "#!/bin/sh\n" + (f"echo {mode}\n" if mode else "exit 1\n"),
                    "ausearch": f"#!/bin/sh\necho \"$*\"\nexit {ausearch_status}\n",
                })
                result = subprocess.run(["/bin/sh", "-c", command], capture_output=True, text=True,
                                        env={"PATH": f"{bin_directory}:/usr/bin:/bin"})
                self.assertEqual(result.returncode != 0, expected != 0, result.stdout)
                if mode:
                    self.assertIn("--input-logs -m AVC,USER_AVC,SELINUX_ERR,USER_SELINUX_ERR -i", result.stdout)
                    self.assertIn(f"ausearch exit status {ausearch_status}", result.stdout)

    def test_installed_evidence_runs_in_the_session_before_the_login_reboot(self):
        profile = guest_profiles.FEDORA
        self.assertEqual([name for _, name, _, _ in profile.installed_evidence_steps],
                         ["openh264-provider", "rustup-selector", "claim-scriptlets", "dnf-account-check-upgrade",
                          "seeddesk-selinux-context"])
        self.assertEqual([name for _, name, _, _ in profile.login_evidence_steps], ["seeddesk-selinux-context-display-manager"])
        self.assertFalse(any(sudo for *_, sudo in profile.installed_evidence_steps + profile.login_evidence_steps))
        # A footprint run reads this one beside the measured state, so it only lists processes.
        self.assertEqual([(name, command) for _, name, command, _ in profile.running_evidence_steps],
                         [("seeddesk-selinux-context", guest_profiles.SELINUX_ACCOUNT_CONTEXT_CHECK)])
        self.assertEqual([(name, sudo) for _, name, _, sudo in profile.pre_upgrade_evidence_steps], [("dnf-check-upgrade", True)])
        self.assertTrue(all(not other.installed_evidence_steps and not other.pre_upgrade_evidence_steps
                            and not other.login_evidence_steps and not other.running_evidence_steps
                            for other in guest_profiles.PROFILES.values() if other.name != "fedora"))
        order = []
        guest = SimpleNamespace(run=lambda name, command, sudo=False: order.append(("run", name, sudo)))
        with patch.object(fresh_install, "post_install_stages", lambda guest, step: order.append(("desktop checks",))), \
                patch.object(fresh_install, "record_screen_with_sound", lambda guest: order.append(("recording",))), \
                patch.object(fresh_install, "log_in_at_login_screen", lambda guest, profile: order.append(("login",))):
            fresh_install.desktop_stages(guest, lambda title, action: action(), profile)
        self.assertEqual(order, [("desktop checks",), *(("run", name, sudo) for _, name, _, sudo in profile.installed_evidence_steps),
                                 ("recording",), ("login",), ("run", "seeddesk-selinux-context-display-manager", False)])

    def test_the_selinux_context_check_needs_every_seeddesk_program_in_unconfined_t(self):
        listing = "\n".join
        cases = (
            (listing(["unconfined_u:unconfined_r:unconfined_t:s0-s0:c0.c1023 seeddesk-sessio",
                      "unconfined_u:unconfined_r:unconfined_t:s0-s0:c0.c1023 seeddesk"]), 0),
            (listing(["system_u:system_r:unconfined_service_t:s0 seeddesk-sessio",
                      "unconfined_u:unconfined_r:unconfined_t:s0-s0:c0.c1023 seeddesk"]), 1),
            ("unconfined_u:unconfined_r:unconfined_t:s0-s0:c0.c1023 bash", 1),
        )
        tools = write_stubs(self.temp_dir(), {"ps": "#!/bin/sh\ncase \"$*\" in *comm=*) printf '%s\\n' \"$ROWS\";; esac\n"})
        for rows, status in cases:
            with self.subTest(rows=rows):
                result = subprocess.run(["/bin/sh", "-c", guest_profiles.SELINUX_ACCOUNT_CONTEXT_CHECK],
                                        env={"PATH": f"{tools}:/usr/bin:/bin", "ROWS": rows},
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, status, result.stdout + result.stderr)

    def test_recording_needs_h264_video_audible_sound_and_only_libopenh264(self):
        self.assertTrue(guest_profiles.FEDORA.recording_evidence)
        self.assertTrue(all(not other.recording_evidence for other in guest_profiles.PROFILES.values() if other.name != "fedora"))
        encoders = " V....D libopenh264          OpenH264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)\n"
        streams = {"streams": [{"index": 0, "codec_type": "video", "codec_name": "h264"},
                               {"index": 1, "codec_type": "audio", "codec_name": "aac"},
                               {"index": 2, "codec_type": "audio", "codec_name": "aac"}]}
        problem = fresh_install.recording_problem
        self.assertIsNone(problem(streams, {1: None, 2: -9.1}, encoders))
        self.assertIn("libx264", problem(streams, {2: -9.1}, encoders + " V....D libx264  libx264 H.264 (codec h264)\n"))
        self.assertIn("no libopenh264", problem(streams, {2: -9.1}, ""))
        self.assertIn("no H.264 video", problem({"streams": streams["streams"][1:]}, {2: -9.1}, encoders))
        self.assertIn("no audio stream", problem({"streams": streams["streams"][:1]}, {}, encoders))
        self.assertIn("tone", problem(streams, {1: None, 2: -60.0}, encoders))
        # Only the run that records gets the sound card; QEMU places it itself.
        self.assertIn("hda-duplex,audiodev=recording-audio", fresh_install.RECORDING_AUDIO_DEVICES)
        self.assertFalse(any("addr=" in value for value in fresh_install.RECORDING_AUDIO_DEVICES))

    def test_installation_modes_reach_admission_but_packages_refuses(self):
        # The Fedora host profile lets run, upgrade and develop install
        # SeedDesk; no rpm transaction scenario driver is declared, so
        # packages refuses before admission.
        environment = {name: value for name, value in os.environ.items() if not name.startswith("SEEDDESK_")}
        for argv, expected_key in (
            (["run", "--revision", "HEAD"], "fresh-install-fedora-run"),
            (["run", "--revision", "HEAD", "--footprint", "--footprint-reboot", "--uninstall"],
             "fresh-install-fedora-run-uninstall"),
            (["upgrade"], "fresh-install-fedora-upgrade"),
            (["develop", "--revision", "HEAD"], "fresh-install-fedora-develop"),
        ):
            with self.subTest(argv=argv), admitted_sds(env=environment) as (process, _):
                self.assertEqual(fresh_install.main(["--distro", "fedora", *argv]), 0)
                process.assert_called_once()
                self.assertEqual(process.call_args.kwargs["label"], f"fresh-install-{argv[0]}")
                self.assertEqual(process.call_args.kwargs["history_key"], expected_key)
                self.assertEqual(process.call_args.kwargs["cache"], "fresh-install")
                self.assertEqual(shlex.split(process.call_args.args[1])[2], "tools/fresh-install/fresh_install.py")
        for argv, message in ((["packages"], "transaction scenario driver"),):
            with self.subTest(argv=argv):
                self.assertMainRefusedAdhoc(["--distro", "fedora", *argv], env=environment, pattern=message)


class StockTransactionTests(FreshInstallTestCase):
    def test_a_stock_dnf_step_waits_out_another_transactions_lock_and_nothing_else(self):
        locked = "Running transaction\nTransaction failed: Failed to obtain rpm transaction lock. Another transaction is in progress.\n"
        for replies, status, attempts in ((["locked", "ok"], 0, 2), (["broken"], 3, 1), (["locked"] * 3, 1, 3)):
            with self.subTest(replies=replies):
                tools = self.temp_dir()
                atomic_file.write_text(tools / "replies", "\n".join(replies) + "\n")
                write_stubs(tools, {
                    "dnf": "#!/bin/sh\necho \"$@\" >> " + str(tools / "calls") + "\n"  # atomic-write: exempt the fake dnf's recorder and replies are read after it exits
                    "reply=$(head -n1 " + str(tools / "replies") + "); sed -i 1d " + str(tools / "replies") + "\n"  # atomic-write: exempt the fake dnf's recorder and replies are read after it exits
                    "case $reply in locked) printf '" + locked.replace("\n", "\\n") + "'; exit 1;; "
                    "broken) echo 'No match for argument'; exit 3;; esac\necho Complete!\n",
                })
                command = guest_profiles.dnf_waiting_for_lock("--refresh upgrade", wait_seconds=0, attempts=3)
                result = subprocess.run(["/bin/sh", "-c", command.replace("/tmp/seeddesk-dnf.log", str(tools / "log"))],
                                        env={"PATH": f"{tools}:/usr/bin:/bin"}, capture_output=True, text=True)
                self.assertEqual(result.returncode, status, result.stdout + result.stderr)
                self.assertEqual((tools / "calls").read_text().splitlines(), ["--assumeyes --refresh upgrade"] * attempts)
        self.assertEqual([step[2] for step in guest_profiles.FEDORA.stock_steps[1:]],
                         [guest_profiles.dnf_waiting_for_lock("--refresh upgrade"), guest_profiles.dnf_waiting_for_lock("install git make")])


class DevelopmentRootTests(FreshInstallTestCase):
    def grow(self, mount):
        root = write_tree(self.temp_dir(), {"sys/class/block/vda3/partition": "3\n"})
        calls = root / "calls"
        tools = write_stubs(root / "bin", {
            name: f"#!/bin/sh\necho {name} \"$@\" >> {calls}\nprintf '%s\\n' '{reply}'\n"  # atomic-write: exempt the recorder is read after its process exits
            for name, reply in (("findmnt", mount), ("lsblk", "vda"), ("growpart", "CHANGED: partition=3"),
                                ("btrfs", ""), ("resize2fs", ""), ("df", ""))
        })
        source = develop_guest.GROW_ROOT.replace("'/sys/class/block'", repr(str(root / "sys/class/block")))
        result = subprocess.run([sys.executable, "-c", source], env={"PATH": f"{tools}:/usr/bin:/bin"},
                                capture_output=True, text=True)
        return result, calls.read_text().splitlines() if calls.exists() else []

    def test_a_btrfs_subvolume_root_grows_its_partition_and_file_system(self):
        result, calls = self.grow("/dev/vda3[/root] btrfs")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("growpart /dev/vda 3", calls)
        self.assertIn("btrfs filesystem resize max /", calls)
        self.assertFalse(any(call.startswith("resize2fs") for call in calls))

    def test_an_ext4_root_still_grows_with_resize2fs_and_others_refuse(self):
        result, calls = self.grow("/dev/vda3 ext4")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("resize2fs /dev/vda3", calls)
        for mount in ("/dev/vda3 xfs", "/dev/mapper/root btrfs", "/dev/vda3[/root] ext4"):
            with self.subTest(mount=mount):
                result, calls = self.grow(mount)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(any(call.startswith("growpart") for call in calls))


class KickstartTests(FreshInstallTestCase):
    def test_kickstart_installs_the_workstation_group_unattended(self):
        payload = fresh_install.installer_payloads(guest_profiles.FEDORA, KEY, 256)
        text = payload["ks.cfg"].decode()
        lines = text.splitlines()
        for line in ("cmdline", "poweroff", "xconfig --startxonboot", "@^workstation-product-environment", "autopart --type=btrfs --noswap",
                     "url --metalink=https://mirrors.fedoraproject.org/metalink?repo=fedora-44&arch=x86_64",
                     'sshkey --username=seedtest "' + KEY.decode().strip() + '"',
                     'bootloader --append="console=tty0 console=ttyS0,115200 systemd.tty.rows.console=50 systemd.tty.columns.console=160"'):
            self.assertIn(line, lines)
        self.assertIn(f"--iscrypted --password={ubuntu_install.PASSWORD_HASH}", text)
        post = text.split("%post --nochroot --erroronfail --interpreter=/bin/bash\n", 1)[1].split("%end", 1)[0]
        words = shlex.split(post.splitlines()[1])
        self.assertEqual(base64.b64decode(words[2]), payload["fedora-setup.sh"])
        self.assertIn(hashlib.sha256(payload["fedora-setup.sh"]).hexdigest(), post)
        self.assertIn(fedora_install.FAILED + "installer:", text.split("%onerror", 1)[1])
        result = subprocess.run(["bash", "-n"], input=payload["fedora-setup.sh"], capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        for key in (b"not a key", b"ssh-rsa AAAA fixture", b'ssh-ed25519 AAAA "quoted"'):
            with self.assertRaisesRegex(ValueError, "public key"):
                fedora_install.payloads(key)

    def test_boot_uses_the_isos_own_stage2_label(self):
        boot = self.temp_dir()
        atomic_file.write_text(boot / "grub.cfg", GRUB)
        args = fresh_install.installer_boot_arguments(guest_profiles.FEDORA, boot, {}, 1234)
        self.assertEqual(args[:2], ["inst.stage2=hd:LABEL=Fedora-E-dvd-x86_64-44", "inst.ks=http://10.0.2.2:1234/ks.cfg"])
        self.assertIn("console=ttyS0,115200", args)
        self.assertIn(fedora_install.CONSOLE_SIZE, args)
        atomic_file.write_text(boot / "grub.cfg", GRUB.replace("x86_64-44", "x86_64-43"))
        with self.assertRaisesRegex(fresh_install.Failure, "does not name"):
            fresh_install.installer_boot_arguments(guest_profiles.FEDORA, boot, {}, 1234)

    def test_login_screen_preparation_edits_the_recipes_gdm_configuration(self):
        profile = guest_profiles.FEDORA
        self.assertEqual((profile.display_manager, profile.display_manager_configuration), ("gdm", "/etc/gdm/custom.conf"))
        root = write_tree(self.temp_dir(), {
            "etc/gdm/custom.conf": "[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=seedtest\n#WaylandEnable=false\n\n[security]\n",
        })
        arguments = ["prepare-greeter", "--display-manager", profile.display_manager, "--account", "seedtest",
                     "--root", str(root), "--configuration", profile.display_manager_configuration]
        with patch("sys.stdout"):
            self.assertEqual(desktop_checks.main(arguments), 0)
        self.assertEqual((root / "etc/gdm/custom.conf").read_text(),
                         "[daemon]\n#AutomaticLoginEnable=True\n#AutomaticLogin=seedtest\n#WaylandEnable=false\n\n[security]\n")
        self.assertFalse((root / "etc/gdm3").exists())
        self.assertIn("Session=seeddesk", (root / "var/lib/AccountsService/users/seedtest").read_text())
        for refused in (arguments[:-2], [*arguments[:-1], "etc/gdm/custom.conf"], [*arguments[:-1], "/etc/gdm/../shadow"]):
            with self.subTest(arguments=refused[-2:]), self.assertRaises(SystemExit):
                desktop_checks.main(refused)

    def test_post_install_setup_enables_autologin_and_reports_on_serial(self):
        root = self.temp_dir()
        target = write_tree(root / "sysroot", {
            "etc/gdm/custom.conf": "[daemon]\n#WaylandEnable=false\nAutomaticLoginEnable=False\n\n[security]\n",
            "home/seedtest/.ssh/authorized_keys": KEY.decode(),
            "etc/default/grub": 'GRUB_CMDLINE_LINUX="console=ttyS0,115200 console=tty0 rhgb quiet ' + fedora_install.CONSOLE_SIZE + '"\n',
        })
        # The installed system's answers, as chroot gives them inside Anaconda.
        tools = write_stubs(root / "bin", {
            "chroot": '#!/bin/sh\nshift\ncase "$*" in\n'
                      '"systemctl is-enabled --quiet sshd.service") exit 0 ;;\n'
                      '"id -nG seedtest") echo "seedtest wheel" ;;\n*) exit 9 ;;\nesac\n',
        })
        console = root / "serial.log"
        environment = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"])
        script = fedora_install.setup_script(str(target), str(console)).encode()
        result = subprocess.run(["bash"], input=script, env=environment, capture_output=True)
        self.assertEqual(result.returncode, 0, console.read_text())
        self.assertEqual((target / "etc/gdm/custom.conf").read_text(),
                         "[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=seedtest\n#WaylandEnable=false\n\n[security]\n")
        self.assertIn("\n" + fedora_install.READY + "\n", console.read_text())
        (target / "home/seedtest/.ssh/authorized_keys").unlink()
        result = subprocess.run(["bash"], input=script, env=environment, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("\n" + fedora_install.FAILED + "installer-setup: checking the installed system", console.read_text())


class RpmBackendTests(FreshInstallTestCase):
    def test_package_rows_keep_every_install_only_instance(self):
        packages = footprint_collect.parse_rpm_packages(
            "bash\t0:5.3.0-2.fc44.x86_64\nkernel-core\t0:6.19.4-200.fc44.x86_64\n"
            "kernel-core\t0:6.18.9-200.fc44.x86_64\ngpg-pubkey\t0:36f612dc-6786af3b.(none)\n")
        self.assertEqual(packages["kernel-core"], {"version": "0:6.18.9-200.fc44.x86_64 0:6.19.4-200.fc44.x86_64",
                                                   "state": "installed"})
        self.assertEqual(packages["gpg-pubkey"]["version"], "0:36f612dc-6786af3b.(none)")
        for row in ("bash 0:5.3.0-2.fc44.x86_64", "bash\t5.3.0-2", "bash\t0:1.x86_64\nbash\t0:1.x86_64", "ba sh\t0:1.x86_64"):
            with self.subTest(row=row), self.assertRaises(ValueError):
                footprint_collect.parse_rpm_packages(row)

    def test_install_reasons_and_shared_owners(self):
        packages = {"bash": {}, "glibc": {}, "fixture": {}}
        self.assertEqual(footprint_collect.parse_dnf_reasons("bash User\nglibc Weak Dependency\nfixture External User\n", packages),
                         {"bash": "User", "glibc": "Weak Dependency", "fixture": "External User"})
        for row in ("unknown User", "bash", "bash user", "bash User\nbash Dependency"):
            with self.subTest(row=row), self.assertRaises(ValueError):
                footprint_collect.parse_dnf_reasons(row, packages)
        index = footprint_collect.parse_rpm_file_list(
            "bash\t/usr/bin/bash\nbash\t/usr/share/doc/\nglibc\t/usr/share/doc\nfixture\t/usr/share/shared\nglibc\t/usr/share/shared\n", packages)
        self.assertEqual(index["/usr/share/doc"], ["bash", "glibc"])
        with self.assertRaises(ValueError):
            footprint_collect.parse_rpm_file_list("unknown\t/usr/bin/x\n", packages)
        collector = SimpleNamespace(files={"/usr/bin/bash": {"type": "file"}, "/usr/share/shared": {"type": "symlink"},
                                           "/usr/share/doc": {"type": "directory"}},
                                    command=lambda *argv: "bash\t/usr/bin/bash\nfixture\t/usr/share/shared\nglibc\t/usr/share/shared\n")
        versions = {name: {"version": "0:1-1.x86_64", "state": "installed"} for name in packages}
        owners = footprint_collect.RpmFootprintBackend().rpm_owners(collector, versions)
        self.assertEqual(owners, {"/usr/bin/bash": {"package": "bash", "version": "0:1-1.x86_64"},
                                  "/usr/share/shared": {"packages": ["fixture", "glibc"]}})

    def test_unneeded_baseline_needs_automatic_reasons_and_exclusive_paths(self):
        backend = footprint_collect.RpmFootprintBackend()
        snapshot = {"packages": {"orphan": {"version": "0:1-1.noarch", "state": "installed"},
                                 "kept": {"version": "0:2-1.noarch", "state": "installed"}},
                    "dnf_reasons": {"orphan": "Dependency", "kept": "User"}}
        collector = SimpleNamespace(command=lambda *argv: "orphan\n", files={"/usr/share/orphan": {}, "/usr/share/both": {}},
                                    package_file_index={"/usr/share/orphan": ["orphan"], "/usr/share/both": ["kept", "orphan"]})
        self.assertEqual(backend.baseline(collector, snapshot), {"packages": {"orphan": snapshot["packages"]["orphan"]},
                                                                  "dnf_reasons": ["orphan"], "files": ["/usr/share/orphan"]})
        collector.command = lambda *argv: "kept\n"
        with self.assertRaisesRegex(ValueError, "another reason"):
            backend.baseline(collector, snapshot)
        self.assertEqual(backend.installation(collector, snapshot), {"packages": [], "owners": {}})

    def test_rich_dependencies_parse_nested_terms_and_keep_parenthesized_names(self):
        parse = footprint_collect.parse_rpm_dependency
        self.assertEqual(parse("libc.so.6()(64bit)"), ("capability", "libc.so.6()(64bit)"))
        self.assertEqual(parse("(pipewire-pulseaudio or pulseaudio >= 17)"),
                         ("or", [("capability", "pipewire-pulseaudio"), ("capability", "pulseaudio")]))
        self.assertEqual(parse("((perl(Foo::Bar) and font(:lang=en)) if systemd else (a unless b))"),
                         ("if", ("and", [("capability", "perl(Foo::Bar)"), ("capability", "font(:lang=en)")]),
                          ("capability", "systemd"), ("unless", ("capability", "a"), ("capability", "b"), None)))
        self.assertEqual(parse("(a without b)"), ("without", [("capability", "a"), ("capability", "b")]))
        for text in ("(a or b and c)", "(a or)", "(a", "(a or b))", "(or a)", "(a >= )", "(a ~ 1)", "(a if b if c)", "(perl(Foo or b)"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                parse(text)
        rows = "bash\tP\tbash\nbash\tR\t/usr/bin/sh\n"
        self.assertEqual(footprint_collect.parse_rpm_dependencies(rows, {"bash": {}})["bash"]["requires"], {"/usr/bin/sh"})
        for row in ("bash\tX\tbash", "unknown\tP\tbash", "bash\tP", "bash\tP\t "):
            with self.subTest(row=row), self.assertRaises(ValueError):
                footprint_collect.parse_rpm_dependencies(row, {"bash": {}})

    def test_claim_closure_follows_requires_weak_and_supplementing_dependencies(self):
        rows = {
            "seeddesk-host-install": {"P": ["seeddesk-host-install"],
                                      "R": ["(pipewire-pulseaudio or pulseaudio)", "openh264", "/usr/bin/sh",
                                            "rpmlib(CompressedFileNames)", "(gstreamer1 if pipewire)"]},
            "pipewire-pulseaudio": {"P": ["pipewire-pulseaudio", "pulseaudio-daemon"], "R": ["pipewire"],
                                    "W": ["(wireplumber if systemd)", "absent-recommendation"]},
            "pipewire": {"P": ["pipewire", "libpipewire-0.3.so.0()(64bit)"]},
            "wireplumber": {"P": ["wireplumber"]},
            "systemd": {"P": ["systemd"]},
            "openh264": {"P": ["openh264", "libopenh264.so.7()(64bit)"], "R": ["libc.so.6()(64bit)"]},
            "glibc": {"P": ["glibc", "libc.so.6()(64bit)"]},
            "bash": {"P": ["bash"]},
            "gstreamer1": {"P": ["gstreamer1"]},
            "mozilla-openh264": {"P": ["mozilla-openh264"], "S": ["(openh264 and firefox)"]},
            "gstreamer1-plugin-openh264": {"P": ["gstreamer1-plugin-openh264"], "S": ["(openh264 and gstreamer1)"]},
            "pulseaudio-utils": {"P": ["pulseaudio-utils"], "R": ["pulseaudio-daemon"]},
        }
        packages = {name: {"version": "0:1-1.x86_64", "state": "installed"} for name in rows}
        output = "".join(f"{name}\t{kind}\t{value}\n" for name, kinds in rows.items()
                         for kind, values in kinds.items() for value in values)
        files = {"/usr/bin/sh": {"type": "symlink"}, "/usr/lib64/libopenh264.so.7": {"type": "file"},
                 "/usr/bin/pactl": {"type": "file"}}
        index = {"/usr/bin/sh": ["bash"], "/usr/lib64/libopenh264.so.7": ["openh264"], "/usr/bin/pactl": ["pulseaudio-utils"]}
        commands = []
        collector = SimpleNamespace(files=files, package_file_index=index,
                                    command=lambda *argv: commands.append(argv) or output)
        owners = {path: {"package": names[0], "version": "0:1-1.x86_64"} for path, names in index.items()}
        snapshot = {"packages": packages, "package_owners": owners}
        result = footprint_collect.RpmFootprintBackend().installation(collector, snapshot)
        self.assertEqual(commands, [("rpm", "-qa", "--qf", footprint_collect.RPM_DEPENDENCY_QUERY)])
        self.assertEqual(result["packages"], ["bash", "glibc", "gstreamer1", "gstreamer1-plugin-openh264", "openh264",
                                              "pipewire", "pipewire-pulseaudio", "seeddesk-host-install", "wireplumber"])
        # A condition selects its consequence but is no dependency itself.
        self.assertNotIn("systemd", result["packages"])
        self.assertEqual(result["owners"], {"/usr/bin/sh": owners["/usr/bin/sh"],
                                            "/usr/lib64/libopenh264.so.7": owners["/usr/lib64/libopenh264.so.7"]})
        rows["openh264"]["R"].append("libmissing.so.1()(64bit)")
        output = "".join(f"{name}\t{kind}\t{value}\n" for name, kinds in rows.items()
                         for kind, values in kinds.items() for value in values)
        with self.assertRaisesRegex(ValueError, "no installed provider"):
            footprint_collect.RpmFootprintBackend().installation(collector, snapshot)
        with self.assertRaisesRegex(ValueError, "rpm file index"):
            footprint_collect.RpmFootprintBackend().installation(SimpleNamespace(files=files, command=lambda *argv: output), snapshot)

    def test_inspect_guest_commands_retain_each_output_with_its_status(self):
        directory = self.temp_dir()
        ran = []

        def privileged_output(command, timeout):
            ran.append(command)
            if "fail" in command:
                raise fresh_install.Failure("ssh went away")
            return "dependent packages\nexit status 1\n"

        guest = make_guest(directory, mock=False, privileged_output=privileged_output)
        inspect_guest.guest_commands(fresh_install, guest, ["dnf remove glfw", "fail"])
        self.assertEqual(ran[0], '( dnf remove glfw ) 2>&1; echo "exit status $?"')
        self.assertEqual((directory / "guest-command-1.log").read_text(),
                         "$ dnf remove glfw\ndependent packages\nexit status 1\n")
        self.assertEqual((directory / "guest-command-2.log").read_text(), "$ fail\nfailed: ssh went away\n")

    def test_inspect_source_accepts_sdscheduler_cache_kept_guest_and_queries_rpm(self):
        directory = self.temp_dir()
        root = directory / "checkout"
        cache, _, part_a, _, env = make_sds_cache_parts(directory, cache_name="sds-cache")
        artifacts = cache / "artifacts/20261127-fedora-develop-abc"
        working = cache / "working/20261127-fedora-develop-abc"
        make_kept_run(artifacts, working, guest_profiles.FEDORA, verdict="incomplete")
        with patch.dict(os.environ, {"SDSCHEDULER_CACHE_DIR": str(cache)}):
            resolved_working, record = inspect_guest.source(root, artifacts, guest_profiles.FEDORA)
        self.assertEqual((resolved_working, record["profile"]), (working, "fedora"))

        working_part_a = part_a / "working/20261127-fedora-develop-def"
        artifacts_part_a = cache / "artifacts/20261127-fedora-develop-def"
        make_kept_run(artifacts_part_a, working_part_a, guest_profiles.FEDORA, verdict="incomplete")
        with patch.dict(os.environ, env, clear=True):
            resolved_working, record = inspect_guest.source(root, artifacts_part_a, guest_profiles.FEDORA)
        self.assertEqual((resolved_working, record["profile"]), (working_part_a, "fedora"))
        self.assertIn("pipewire-pulseaudio", inspect_guest.native_test_prerequisites())

    def test_claim_ownership_names_owned_directories_and_wholly_shared_leaves(self):
        packages = {name: {"version": "0:1-1.x86_64", "state": "installed"}
                    for name in ("claim", "dependency", "stock")}
        files = {path: {"type": kind} for path, kind in (
            ("/usr/include/claim", "directory"), ("/usr/include/claim/a.h", "file"),
            ("/usr/lib/.build-id/ab/cd", "symlink"), ("/usr/share/shared", "file"),
            ("/usr/share/doc", "directory"))}
        index = {"/usr/include/claim": ["claim"], "/usr/include/claim/a.h": ["claim"],
                 "/usr/lib/.build-id/ab/cd": ["claim", "dependency"], "/usr/share/shared": ["dependency", "stock"],
                 "/usr/share/doc": ["stock"], "/usr/share/unmeasured": ["claim"]}
        collector = SimpleNamespace(files=files, package_file_index=index)
        result = footprint_collect.RpmFootprintBackend().ownership(collector, {"packages": packages}, {"claim", "dependency"})
        self.assertEqual(result["owners"], {
            "/usr/include/claim": {"package": "claim", "version": "0:1-1.x86_64"},
            "/usr/include/claim/a.h": {"package": "claim", "version": "0:1-1.x86_64"},
            "/usr/lib/.build-id/ab/cd": {"packages": ["claim", "dependency"]}})
        with self.assertRaisesRegex(ValueError, "rpm file index"):
            footprint_collect.RpmFootprintBackend().ownership(SimpleNamespace(files=files), {"packages": packages}, {"claim"})

    def test_policy_measures_dnf_state_without_debian_or_mint_rules(self):
        coverage = footprint.coverage("rpm", "fedora")
        self.assertIn("/var/cache/libdnf5", coverage["roots"])
        self.assertIn("/var/spool/anacron", coverage["roots"])
        self.assertFalse(any(root.startswith(("/var/cache/apt", "/var/cache/debconf")) for root in coverage["roots"]))
        self.assertEqual(coverage["package_backend"], "rpm")
        self.assertIsNotNone(footprint.filter_index("files", "/usr/lib/sysimage/rpm/rpmdb.sqlite-shm", "rpm"))
        self.assertIsNone(footprint.filter_index("files", "/usr/lib/sysimage/rpm/rpmdb.sqlite", "rpm"))
        self.assertIn("dnf_reasons", footprint.sections("rpm"))
        rules = footprint.EXPECTED_BY_PROFILE["fedora"]
        self.assertFalse(any(rule.condition in ("touchegg-lock", "hint-kept", "coredump-account", "arch-desktop") for rule in rules))
        self.assertFalse(any(rule.pattern.startswith(("/home/seedtest/.linuxmint", "/var/lib/dpkg")) for rule in rules))

    def test_probe_marks_and_removal_simulation(self):
        self.assertEqual(probe_packages.automatic_marks({"dnf_reasons": {"a": "Dependency", "b": "User", "c": "Weak Dependency"}}, "rpm"),
                         {"a": True, "b": False, "c": True})
        self.assertEqual(probe_packages.automatic_marks({"pacman_dependencies": {"a": True}}, "pacman"), {"a": True})
        output = ("Package Arch   Version         Repository  Size\nRemoving:\n bzip2  x86_64 0:1.0.8-23.fc44 @System 95.0 KiB\n"
                  "Removing dependent packages:\n bzip2-libs x86_64 0:1.0.8-23.fc44 @System 80.0 KiB\n\n"
                  "Transaction Summary:\n Removing:           2 packages\nOperation aborted by the user.\n")
        self.assertEqual(probe_packages.parse_dnf_removals(output, {"bzip2": {}, "bzip2-libs": {}}), ["bzip2", "bzip2-libs"])
        with self.assertRaises(ValueError):
            probe_packages.parse_dnf_removals(output, {"bzip2": {}})


def control_evidence(control=0):
    return control_evidence_snapshots("fedora_control_evidence.json", profile="fedora", backend="rpm", control=control)


class FedoraControlTests(FootprintTestCase):
    def test_recorded_stock_controls_are_fully_declared(self):
        for control in (0, 1, 2):
            before, *observations = control_evidence(control)
            self.assertEqual([after["label"] for after in observations], list(fresh_install.CONTROL_LABELS))
            for after in observations:
                with self.subTest(control=control, stage=after["label"]):
                    verdict = self.result(before, after)
                    self.assertTrue(verdict["complete"])
                    self.assertEqual(verdict["unexpected"], [])
                    self.assertTrue(verdict["expected"])

    def test_removed_dependency_leftovers_bookkeeping_and_tombstones_are_declared_and_nothing_else(self):
        before, after = copy.deepcopy(control_evidence(0)[0]), copy.deepcopy(control_evidence(0)[1])
        after["label"] = "after-uninstall"
        after["files"].update({
            "/usr/lib64/cmake/OpenSSL": dir_record(), "/var/lib/dbus": dir_record(),
            "/var/lib/dbus/machine-id": symlink_record("/etc/machine-id", mode="0777", size=15, sha256="link"),
            "/usr/lib64/held": dir_record(), "/usr/lib64/held/kept.h": file_record(size=1, sha256="x"),
            "/usr/share/stray": dir_record(),
            "/run/seeddesk-ddc-access": dir_record(mode="0700"),
            "/run/seeddesk-ddc-access/grants.json": file_record(mode="0600", size=48, sha256="x")})
        for path in ("/usr/lib/sysimage/rpm/rpmdb.sqlite", "/usr/lib/sysimage/libdnf5/transaction_history.sqlite"):
            before["files"][path] = file_record(size=1, sha256="old")
            after["files"][path] = file_record(size=2, sha256="new")
        directories = {"/usr/lib64/cmake/OpenSSL", "/var/lib/dbus", "/usr/lib64/held"}

        def unexpected(packages):
            diff = footprint.compare(before, after)
            diff["expectation_context"]["dependency_leftovers"] = footprint.dependency_leftovers(
                before, after, directories, packages)
            return {row["key"] for row in footprint.classify_uninstall(diff)["unexpected"]}

        # A directory still holding anything, or one no removed dependency had, stays.
        self.assertEqual(unexpected({"openssl-devel", "dbus-daemon"}),
                         {"/usr/lib64/held", "/usr/lib64/held/kept.h", "/usr/share/stray"})
        # dbus-daemon still installed: its link and directory are not leftovers.
        after.setdefault("packages", {})["dbus-daemon"] = {"state": "installed", "version": "1"}
        self.assertTrue({"/var/lib/dbus", "/var/lib/dbus/machine-id"} <= unexpected({"openssl-devel", "dbus-daemon"}))

    def test_gvfs_rotates_only_the_journal_kind_the_baseline_held(self):
        before, *_, after = control_evidence()
        journal = file_record(mode=footprint.GVFS_JOURNAL_MODES["fedora"], uid=1000, gid=1000, size=32768, sha256="j")
        old, new = copy.deepcopy(before), copy.deepcopy(after)
        new["files"]["/home/seedtest/.local/share/gvfs-metadata/home-0123abcd.log"] = dict(journal)
        for path in [path for path in old["files"] if path.startswith("/home/seedtest/.local/share/gvfs-metadata/home-")]:
            del old["files"][path]
        self.assertIn("/home/seedtest/.local/share/gvfs-metadata/home-0123abcd.log", self.unexpected_keys(old, new))
        old["files"]["/home/seedtest/.local/share/gvfs-metadata/home-89abcdef.log"] = dict(journal)
        self.assertNotIn("/home/seedtest/.local/share/gvfs-metadata/home-0123abcd.log", self.unexpected_keys(old, new))

    def test_the_selinux_login_module_and_its_rebuild_qualify_only_while_installed_and_leave_the_counter(self):
        # As a Fedora footprint run measured them.
        before, *_, after = control_evidence()
        module = footprint.SELINUX_LOGIN_MODULE
        rebuilt = [footprint.SELINUX_STORE + "/policy.kern", footprint.SELINUX_COMMIT_COUNTER,
                   "/etc/selinux/targeted/policy/policy.35"]

        def stage(installed, module_present, owner=0):
            old, new = copy.deepcopy(before), copy.deepcopy(after)
            if installed:
                new["packages"]["seeddesk-host-install"] = {"version": "0:1-1.noarch", "state": "installed"}
            if module_present:
                new["files"][module] = dir_record(mode="0700")
                new["files"][module + "/cil"] = file_record(mode="0600", size=507, sha256="module")
            for path in rebuilt:
                old["files"][path] = file_record(mode="0600", size=32, sha256="baseline")
                new["files"][path] = file_record(mode="0600", uid=owner, size=32, sha256="rebuilt")
            return self.unexpected_keys(old, new)

        self.assertFalse(stage(True, True) & {module, module + "/cil", *rebuilt})
        self.assertLessEqual({module, module + "/cil", *rebuilt}, stage(False, True))
        self.assertEqual(stage(False, False) & set(rebuilt), set(rebuilt) - {footprint.SELINUX_COMMIT_COUNTER})
        self.assertLessEqual(set(rebuilt), stage(True, True, owner=1000))

    def test_the_fontconfig_fallback_and_passims_firmware_copy_need_their_stock_source(self):
        before, *_, after = control_evidence()
        user = {"uid": 1000, "gid": 1000}
        fallback, fonts, metadata = footprint.FONTCONFIG_FALLBACK, "/etc/fonts/fonts.conf", footprint.LVFS_METADATA
        cache = fallback + "/6fcb01a03a016cc71057b587cdea6709-le64.cache-9"
        old_digest, digest = "1" * 64, "2" * 64
        stale, shared = (footprint.PASSIM_DATA + "/" + name + "-firmware.xml.zst" for name in (old_digest, digest))
        passim = {"uid": 968, "gid": 968}
        for data, name in ((before, old_digest), (after, digest)):
            data["files"][fonts] = file_record()
            data["files"][metadata] = file_record(sha256=name)
            data["files"]["/etc/fwupd/remotes.d/lvfs.conf"] = file_record()
            data["users"]["passim"] = {**passim}
        before["files"][stale] = file_record(**passim, sha256=old_digest)
        after["files"].update({fallback: dir_record(**user), fallback + "/CACHEDIR.TAG": file_record(**user), cache: file_record(**user),
                               shared: file_record(**passim, sha256=digest)})
        added = {fallback, fallback + "/CACHEDIR.TAG", cache}
        self.assertFalse((added | {stale, shared}) & self.unexpected_keys(before, after))
        for name, mutate, expected in (
                ("changed font configuration", lambda b, a: a["files"][fonts].update(sha256="edited"), added),
                ("foreign file", lambda b, a: a["files"].update({fallback + "/seeddesk": file_record(**user)}), {fallback + "/seeddesk"}),
                ("root's cache", lambda b, a: a["files"][cache].update(uid=0), {cache}),
                ("other content", lambda b, a: a["files"][shared].update(sha256="3" * 64), {shared}),
                ("not fwupd's copy", lambda b, a: a["files"][metadata].update(sha256="3" * 64), {shared}),
                ("another owner", lambda b, a: a["files"][shared].update(uid=1000), {shared}),
                ("another file", lambda b, a: a["files"].update({footprint.PASSIM_DATA + "/" + digest + "-seeddesk": file_record(**passim, sha256=digest)}),
                 {footprint.PASSIM_DATA + "/" + digest + "-seeddesk"})):
            with self.subTest(change=name):
                old, new = copy.deepcopy(before), copy.deepcopy(after)
                mutate(old, new)
                self.assertLessEqual(expected, self.unexpected_keys(old, new))

    def test_dconf_changes_qualify_only_with_stock_gnome_keys_in_both_dumps(self):
        self.assertEqual(footprint.dconf_keys("[org/gnome/software]\ncheck-timestamp=int64 1\n\n[/]\ntop=1\n"),
                         {"/org/gnome/software/check-timestamp": "int64 1", "/top": "1"})
        before, *_, after = control_evidence()
        for dump, verdict in (("[org/gnome/software]\ncheck-timestamp=int64 2\n", True),
                              ("[org/seeddesk/desktop]\ntheme='dark'\n", False),
                              ("[org/gnome/desktop/interface]\ngtk-theme='SeedDesk-dark'\n", False),
                              (None, False)):
            with self.subTest(dump=dump):
                old, new = copy.deepcopy(before), copy.deepcopy(after)
                old["files"][footprint.DCONF_DATABASE] = file_record(uid=1000, gid=1000, size=3217, sha256="old")
                new["files"][footprint.DCONF_DATABASE] = file_record(uid=1000, gid=1000, size=3217, sha256="new")
                old["dconf_user"] = "[org/gnome/software]\ncheck-timestamp=int64 1\n"
                new["dconf_user"] = dump
                self.assertEqual(footprint.DCONF_DATABASE not in self.unexpected_keys(old, new), verdict)

    def test_dconf_dump_keeps_its_change_marker_out_of_the_accounts_cache(self):
        # Without XDG_RUNTIME_DIR, GLib sends dconf's marker to ~/.cache/dconf.
        seen = []

        def command(*argv):
            runtime = next(word.split("=", 1)[1] for word in argv if word.startswith("XDG_RUNTIME_DIR="))
            seen.append((argv, runtime, os.path.isdir(runtime)))
            return "[org/gnome/software]\ncheck-timestamp=int64 1\n"

        collector = SimpleNamespace(command=command)
        account = SimpleNamespace(pw_uid=os.getuid(), pw_gid=os.getgid())
        with patch.object(footprint_collect.pwd, "getpwnam", return_value=account) as lookup:
            dump = footprint_collect.Collector.dconf_dump(collector)
        lookup.assert_called_once_with("seedtest")
        self.assertIn("check-timestamp", dump)
        [(argv, runtime, existed)] = seen
        self.assertTrue(existed)
        self.assertFalse(os.path.exists(runtime))
        self.assertNotIn("/home/seedtest", runtime)
        self.assertEqual(argv[:6], ("runuser", "--user", "seedtest", "--", "env", "HOME=/home/seedtest"))
        self.assertEqual(argv[-3:], ("dconf", "dump", "/"))

    def test_a_reboot_may_move_udp_memory_alone_by_the_kernels_page_rounding(self):
        # A Fedora footprint run showed this: UDP's middle
        # threshold (pages / 8) moved by one, TCP's (pages / 16) did not.
        before, *_, after = control_evidence()
        before["boot_id"], after["boot_id"] = "6402def7-2313-4e20-95f4-39af24709c68", "a8ebf648-eef7-47b6-9909-2e72baa07477"
        names = ("net.ipv4.tcp_mem", "net.ipv4.udp_mem")
        for data, values in ((before, ("93258\t124344\t186516", "186516\t248689\t373032")),
                             (after, ("93258\t124344\t186516", "186516\t248688\t373032"))):
            for name, value in zip(names, values):
                data["sysctl"][name] = {"value": value}
        self.assertFalse(set(names) & self.unexpected_keys(before, after))
        for name, value in ((names[0], "93258\t124345\t186516"), (names[1], "186516\t248686\t373032")):
            with self.subTest(value=value):
                candidate = copy.deepcopy(after)
                candidate["sysctl"][name]["value"] = value
                self.assertIn(name, self.unexpected_keys(before, candidate))
        candidate = copy.deepcopy(after)
        candidate["boot_id"] = before["boot_id"]
        self.assertIn(names[1], self.unexpected_keys(before, candidate))

    def test_midnight_timer_rules_keep_owner_target_and_package(self):
        # The second control crossed UTC midnight, when the daily stock timers ran.
        before, *_, after = control_evidence(1)
        for change in ("anchor-owner", "anchor-target", "plocate-owner", "rotated-mode", "rotated-name", "logrotate-owner"):
            with self.subTest(change=change):
                old, new = copy.deepcopy(before), copy.deepcopy(after)
                if change == "anchor-owner":
                    new["files"][footprint.UNBOUND_ROOT_KEY]["uid"] = 0
                elif change == "anchor-target":
                    old["files"][footprint.UNBOUND_ROOT_KEY]["target"] = "/tmp/key"
                elif change == "plocate-owner":
                    new["package_owners"]["/var/lib/plocate/plocate.db"] = {"package": "seeddesk-host-install", "version": "0:1-1.x86_64"}
                elif change == "rotated-mode":
                    path = next(path for path in new["files"] if path.startswith(footprint.TYPING_BOOSTER_LOG + "."))
                    new["files"][path]["mode"] = "0666"
                elif change == "logrotate-owner":
                    before, *_, after = control_evidence(2)
                    old, new = copy.deepcopy(before), copy.deepcopy(after)
                    new["files"]["/var/lib/logrotate/logrotate.status"]["uid"] = 1000
                else:
                    new["files"][footprint.TYPING_BOOSTER_LOG + ".seeddesk"] = dict(new["files"][footprint.TYPING_BOOSTER_LOG])
                self.assertFails(old, new)

    def test_fedora_rules_keep_owner_mode_unit_and_activation_evidence(self):
        before, *_, after = control_evidence()
        for change in ("drift-owner", "grubenv-size", "journal-mode", "unknown-dbus", "failed-unit", "changed-unit-file",
                       "changed-activation-file", "seeddesk-scope"):
            with self.subTest(change=change):
                old, new = copy.deepcopy(before), copy.deepcopy(after)
                if change == "drift-owner":
                    new["files"]["/var/lib/chrony/drift"]["uid"] = 0
                elif change == "grubenv-size":
                    new["files"]["/boot/grub2/grubenv"]["size"] = 2048
                elif change == "journal-mode":
                    path = next(path for path in new["files"] if re.fullmatch(r".*/gvfs-metadata/root-[0-9a-f]{8}\.log", path)
                                and path not in old["files"])
                    new["files"][path]["mode"] = "0664"
                elif change == "unknown-dbus":
                    new["runtime_user_units"]["dbus-:1.2-org.example.Unknown@0.service"] = dict(footprint.SERVICE_STATES[0])
                elif change == "failed-unit":
                    new["runtime_system_units"]["malcontent-timerd.service"] = {"load": "loaded", "active": "failed", "sub": "failed", "result": "exit-code"}
                elif change == "changed-unit-file":
                    new["system_units"]["virtqemud.service"] = {"state": "disabled", "preset": "enabled"}
                elif change == "changed-activation-file":
                    path = "/usr/share/dbus-1/services/org.gnome.Settings.GlobalShortcutsProvider.service"
                    new["files"][path] = {**new["files"][path], "sha256": "0" * 64}
                else:
                    new["runtime_user_units"]["app-gnome-seeddesk-77.scope"] = dict(footprint.SERVICE_STATES[0])
                self.assertFails(old, new)

    def test_the_daily_file_search_run_qualifies_only_while_healthy(self):
        before, *_, after = control_evidence()
        idle = {"load": "loaded", "active": "inactive", "sub": "dead"}
        for data in (before, after):
            data["system_units"].update({"plocate-updatedb.timer": {"state": "enabled", "preset": "enabled"},
                                         "plocate-updatedb.service": {"state": "static", "preset": "-"}})
        before["runtime_system_units"].update({"plocate-updatedb.timer": dict(footprint.TIMER_STATES[0]), "plocate-updatedb.service": idle})
        after["runtime_system_units"].update({"plocate-updatedb.timer": dict(footprint.TIMER_STATES[1]),
                                              "plocate-updatedb.service": {"load": "loaded", "active": "activating", "sub": "start"}})
        self.assertEqual(self.unexpected_keys(before, after), set())
        after["runtime_system_units"]["plocate-updatedb.service"] = {"load": "loaded", "active": "failed", "sub": "failed"}
        self.assertEqual(self.unexpected_keys(before, after), {"plocate-updatedb.service"})

    def test_fedora_stock_user_units_notifications_and_login_mask(self):
        before, *_, after = control_evidence()
        old, new = copy.deepcopy(before), copy.deepcopy(after)
        new["label"] = "after-uninstall"
        old["global_user_units"].update({
            "dconf.service": {"state": "static", "preset": "disabled"},
            "systemd-tmpfiles-clean.timer": {"state": "enabled", "preset": "enabled"},
            "systemd-tmpfiles-clean.service": {"state": "static", "preset": "disabled"},
        })
        new["global_user_units"].update(old["global_user_units"])
        old["runtime_user_units"]["dconf.service"] = dict(footprint.SERVICE_STATES[0])
        old["runtime_user_units"]["systemd-tmpfiles-clean.timer"] = dict(footprint.TIMER_STATES[0])
        new["runtime_user_units"]["systemd-tmpfiles-clean.timer"] = dict(footprint.TIMER_STATES[1])
        old["runtime_user_units"]["systemd-tmpfiles-clean.service"] = dict(footprint.SERVICE_STATES[1])
        new["runtime_user_units"]["systemd-tmpfiles-clean.service"] = {"load": "loaded", "active": "activating", "sub": "start"}
        notif = "/home/seedtest/.local/share/gnome-shell/notifications"
        old["files"][notif] = file_record(uid=1000, gid=1000, mode="0644", size=311, sha256="notif")
        new["system_units"]["seeddesk-login@.service"] = {"state": "masked-runtime", "preset": "disabled"}
        self.assertEqual(self.unexpected_keys(old, new), set())

        for mutate, expected_key in (
            (lambda s: s.update(label="after-uninstall-reboot"), "seeddesk-login@.service"),
            (lambda s: s["runtime_user_units"].update(
                {"systemd-tmpfiles-clean.service": {"load": "loaded", "active": "failed", "sub": "failed"}}),
             "systemd-tmpfiles-clean.service"),
            (lambda s: s["files"].update({notif: file_record(uid=1000, gid=1000, mode="0644", sha256="new")}),
             None),
        ):
            bad = copy.deepcopy(new)
            mutate(bad)
            if expected_key is None:
                # Re-creating a file when baseline also had it is an allowed "changed", while adding when absent fails.
                old_absent = copy.deepcopy(old)
                old_absent["files"].pop(notif)
                self.assertIn(notif, self.unexpected_keys(old_absent, bad))
            else:
                self.assertIn(expected_key, self.unexpected_keys(old, bad))


class DistributionFactTests(unittest.TestCase):
    def test_fact_probe_is_one_bounded_read_only_program(self):
        argv = shlex.split(inspect_guest.distribution_facts())
        self.assertEqual(argv[:3], ["python3", "-B", "-c"])
        compile(argv[3], "distribution-facts", "exec")
        self.assertNotRegex(argv[3], r"\b(?:install|remove|mark|upgrade|versionlock|write_text|unlink)\b")
        self.assertIn("LIMIT = 65536", argv[3])
        self.assertIn("gio/modules/libgvfsdbus.so", argv[4])
        self.assertTrue(re.search(r"/usr/share/fonts/X11/misc", argv[5]))

    def test_authorization_facts_only_read(self):
        facts = inspect_guest.AUTHORIZATION_FACTS
        self.assertNotRegex(facts.replace("2>&1", ""),
                            r"systemctl (?:start|stop|restart|enable|disable)|chcon|restorecon|setenforce|\brm\b|>")
        for fact in ("loginctl show-session", "-p Remote", "ls -lZ /usr/share/polkit-1/rules.d", "ps -eZ"):
            self.assertIn(fact, facts)
        result = subprocess.run(["sh", "-n", "-c", facts], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        check = inspect_guest.ACCOUNT_AUTHORIZATION_CHECK
        self.assertIn("pkcheck --action-id org.freedesktop.systemd1.manage-units --process $$", check)
        self.assertNotIn("--allow-user-interaction", check)
        self.assertNotRegex(check, r"systemctl (?:start|stop)")
        self.assertEqual(subprocess.run(["sh", "-n", "-c", check], capture_output=True, text=True).returncode, 0)

    def test_authorization_probe_logs_and_decides_nothing(self):
        rule = inspect_guest.AUTHORIZATION_PROBE_RULE
        self.assertIn("return polkit.Result.NOT_HANDLED;", rule)
        self.assertNotRegex(rule, r"Result\.(?:YES|NO|AUTH)\b")
        self.assertTrue(inspect_guest.AUTHORIZATION_PROBE_RULE_PATH.startswith("/etc/polkit-1/rules.d/00-"))
        self.assertEqual(subprocess.run(["sh", "-n", "-c", inspect_guest.AUTHORIZATION_PROBE_STOP]).returncode, 0)
        self.assertIn("--no-ask-password stop", inspect_guest.AUTHORIZATION_PROBE_STOP)
        with patch("sys.stderr"), self.assertRaises(SystemExit):
            fresh_install.main(["--distro", "fedora", "run", "--authorization-probe"])


if __name__ == "__main__":
    unittest.main()
