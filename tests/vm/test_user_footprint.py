"""An unprivileged purge preserves content and removes only its declared plan."""
from contextlib import contextmanager, redirect_stderr, redirect_stdout
import fcntl
import io
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
from gate_script_fixture import copy_gate_scripts
import repo_test_support as support

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import user_footprint as footprint
import atomic_file


class UserFootprintTests(unittest.TestCase):
    def setUp(self):
        self.base = support.temp_dir(self)
        self.home = self.base / "home"
        self.home.mkdir()
        self.environ = {
            "HOME": str(self.home),
            "XDG_CONFIG_HOME": str(self.home / "config"),
            "XDG_STATE_HOME": str(self.home / "state"),
            "XDG_DATA_HOME": str(self.home / "data"),
            "XDG_CACHE_HOME": str(self.home / "cache"),
            "XDG_RUNTIME_DIR": str(self.home / "runtime"),
        }
        self.enterContext(patch.object(footprint.pwd, "getpwuid", return_value=SimpleNamespace(pw_dir=str(self.home))))
        self.locations = footprint.roots(self.environ)
        self.output = io.StringIO()
        self.errors = io.StringIO()
        self.enterContext(patch.dict(os.environ, self.environ, clear=True))
        # Tests of the running-service evidence override this real command seam.
        self.proc = self.base / "proc"
        self.proc.mkdir()
        support.enter_patches(
            self,
            footprint,
            PROC=self.proc,
            SYSTEM_STATE=self.base / "system-state",
            USER_RUNTIME_ROOT=self.base / "run-user",
            LOGIN_RECORD=self.base / "login-record",
        )
        self.enterContext(patch.object(footprint.subprocess, "run", side_effect=self.probe()))

    def write(self, relative, contents=b"keep me"):
        return support.write_file(self.home / relative, contents)

    def run_command(self, *arguments, repository=False):
        with redirect_stdout(self.output), redirect_stderr(self.errors):
            if repository:
                return footprint.main(list(arguments))
            with patch.object(footprint, "repository_report"):
                return footprint.main(list(arguments))

    def assert_purge_ok(self, *args):
        self.assertEqual(self.run_command("purge", "--yes", *args), 0, self.errors.getvalue())

    def assert_purge_refused(self, *args, msg=None):
        self.assertEqual(self.run_command("purge", "--yes", *args), 1, msg)

    def assert_all_exist(self, paths):
        self.assertEqual([path for path in paths if not path.exists()], [])

    def assert_all_absent(self, paths):
        self.assertEqual([path for path in paths if path.exists()], [])

    @staticmethod
    def clear_stream(stream):
        stream.seek(0)
        stream.truncate(0)

    def with_probe(self, *args, **kwargs):
        return patch.object(footprint.subprocess, "run", side_effect=self.probe(*args, **kwargs))

    @contextmanager
    def hold_flock(self, path, mode):
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
        try:
            fcntl.flock(descriptor, mode | fcntl.LOCK_NB)
            yield
        finally:
            os.close(descriptor)

    @contextmanager
    def fake_mount_ids(self, inodes, offset):
        real_mount_id = footprint.mount_id

        def fake_mount_id(descriptor):
            base = real_mount_id(descriptor)
            return base + offset if os.fstat(descriptor).st_ino in inodes else base

        with patch.object(footprint, "mount_id", side_effect=fake_mount_id):
            yield

    @contextmanager
    def tty_input(self, answer):
        kwargs = {"side_effect": answer} if callable(answer) else {"return_value": answer}
        with patch.object(footprint.sys, "stdin") as terminal, patch("builtins.input", **kwargs):
            terminal.isatty.return_value = True
            yield

    def write_runtime_locks(self, root, saved_build_id):
        locks = [
            self.write(f"{root}installations/{saved_build_id}/.load.lock", b""),
            self.write(f"{root}installations/installations.lock", b""),
            self.write(f"{root}install.lock", b""),
            self.write(f"{root}data-import.lock", b""),
        ]
        for lock in locks:
            os.chmod(lock, 0o600)
        return locks

    def recording_user_probe(self, services, seen_envs):
        base_probe = self.probe(services)

        def recording(arguments, **kwargs):
            if len(arguments) > 2 and arguments[1] == "--user":
                seen_envs.append(kwargs.get("env"))
            return base_probe(arguments, **kwargs)

        return recording

    @contextmanager
    def deny_os_lstat(self, target, message):
        original_lstat = os.lstat

        def denied(path, *args, **kwargs):
            if Path(path) == target:
                raise PermissionError(message)
            return original_lstat(path, *args, **kwargs)

        with patch.object(footprint.os, "lstat", side_effect=denied):
            yield

    def test_report_sizes_every_existing_entry_and_never_removes(self):
        files = [self.write("config/mimeapps.list"), self.write("state/seeddesk-task-manager/history/sample"),
                 self.write(".config/seeddesk/appearance/preferences.json"),
                 self.write(".claude/seeddesk-accounts/auth.json")]
        self.assertEqual(self.run_command("report"), 0)
        text = self.output.getvalue()
        for entry, path in footprint.inventory(self.locations):
            self.assertIn(str(path), text)
            self.assertIn(entry.writer, text)
            self.assertIn(entry.kind, text)
        self.assertIn(" B", text)
        self.assertIn("REMOVE on purge", text)
        self.assertIn("KEEP", text)
        self.assertIn("rustup toolchain uninstall " + footprint.rust_toolchain.checkout_toolchain(ROOT), text)
        self.assertIn("Repository app state", text)
        self.assertTrue(all(path.exists() for path in files))

    def test_purge_removes_declared_paths_and_keeps_personal_files(self):
        removed = [self.write("runtime/seeddesk/scratch"),
                   self.write("state/seeddesk-task-manager/frame-stalls-v3.json"),
                   self.write(".local/state/seeddesk/warnings/settings.json"),
                   self.write("runtime/seeddesk/helpers/file"),
                   self.write(".local/share/seeddesk/app-repositories/.installed/example/build")]
        kept = [self.write("Videos/SeedDesk-recording.mp4"),
                self.write(".local/state/seeddesk/recordings/.draft.mp4"),
                self.write(".local/state/seeddesk/unknown-folder/my-work"),
                self.write(".local/state/seeddesk/unknown-state"),
                self.write(".local/state/seeddesk/warnings/dismissed/settings.json"),
                self.write(".local/state/seeddesk-lock-cards/pinned.json"),
                self.write("config/mimeapps.list"), self.write(".cups/lpoptions"),
                self.write("data/keyrings/login.keyring"), self.write(".rustup/toolchains/other/file"),
                self.write(".config/seeddesk/appearance/preferences.json"),
                self.write("data/seeddesk-notepad/unsaved.txt"),
                self.write("state/seeddesk-paint/unsaved/work.png"),
                self.write("state/seeddesk-stopwatch/session.json"),
                self.write("state/seeddesk-stopwatch/timers.json"),
                self.write("state/seeddesk-calculator/layout.json"),
                self.write("state/seeddesk-calculator/panes.json"),
                self.write("state/seeddesk-calculator/unsaved/0123456789abcdef"),
                self.write(".local/share/seeddesk/app-repositories/example/uncommitted.txt"),
                self.write("cache/seeddesk-unknown-app/file"),
                self.write("unrelated/file"), self.write(".git/seeddesk/mutator-chats/chat.jsonl")]
        before = {path: path.read_bytes() for path in kept}
        self.assert_purge_ok()
        self.assert_all_absent(removed)
        self.assertEqual({path: path.read_bytes() for path in kept}, before)

    def bind_socket(self, relative):
        path = self.home / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        # Bind via a short relative path so long tempdir names fit sun_path.
        previous = os.getcwd()
        try:
            os.chdir(path.parent)
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
                listener.bind(path.name)
        finally:
            os.chdir(previous)
        return path

    def test_stopwatch_locks_go_and_its_directory_only_without_laps_or_timers(self):
        locks = [self.write(f"state/seeddesk-stopwatch/{name}.lock", b"") for name in ("window", "window-instance", "tray", "half")]
        owner = self.bind_socket("state/seeddesk-stopwatch/owner.socket")
        self.assert_purge_ok()
        self.assert_all_absent((*locks, owner, self.home / "state/seeddesk-stopwatch"))
        locks = [self.write(f"state/seeddesk-stopwatch/{name}.lock", b"") for name in ("window", "half")]
        owner = self.bind_socket("state/seeddesk-stopwatch/owner.socket")
        kept = [self.write("state/seeddesk-stopwatch/session.json"), self.write("state/seeddesk-stopwatch/unknown")]
        before = {path: path.read_bytes() for path in kept}
        self.assert_purge_ok("--include-settings")
        self.assert_all_absent((*locks, owner))
        self.assertEqual({path: path.read_bytes() for path in kept}, before)
        self.assertIn("still contains retained or unknown", self.output.getvalue())

    def test_calculator_settings_go_and_its_unfinished_sessions_stay(self):
        layout = self.write("state/seeddesk-calculator/panes.json", b'{"panes":{"keypad":240}}')
        write_lock = self.write("state/seeddesk-calculator/panes.json.write-lock", b"")
        sessions = [self.write("state/seeddesk-calculator/unsaved/0123456789abcdef", b"SeedDesk Calculator session\n1+2"),
                    self.write("state/seeddesk-calculator/unsaved/0123456789abcdef.lock", b"")]
        before = {path: path.read_bytes() for path in sessions}
        self.assertEqual(self.run_command("report", "--include-settings"), 0, self.errors.getvalue())
        plan = self.output.getvalue()
        unsaved = str(self.home / "state/seeddesk-calculator/unsaved")
        unsaved_line = next(i for i, line in enumerate(plan.splitlines()) if line.strip().startswith(unsaved + ":"))
        self.assertIn("Unfinished sessions", plan.splitlines()[unsaved_line])
        self.assertIn("KEEP — the person's unfinished sessions", plan.splitlines()[unsaved_line + 1])
        self.assertIn("unfinished Calculator sessions", plan)
        self.assert_all_exist((layout, write_lock, *sessions))

        self.assert_purge_ok()
        self.assert_all_absent((write_lock,))
        self.assertEqual(layout.read_bytes(), b'{"panes":{"keypad":240}}')
        self.assertEqual({path: path.read_bytes() for path in sessions}, before)

        self.assert_purge_ok("--include-settings")
        self.assert_all_absent((layout,))
        self.assertEqual({path: path.read_bytes() for path in sessions}, before)
        self.assertIn(f"Kept {self.home / 'state/seeddesk-calculator'}: still contains retained or unknown", self.output.getvalue())

        for path in sessions:
            path.unlink()
        sessions[0].parent.rmdir()
        self.write("state/seeddesk-calculator/panes.json", b"{}")
        self.write("state/seeddesk-calculator/panes.json.write-lock", b"")
        self.assert_purge_ok("--include-settings")
        self.assertFalse((self.home / "state/seeddesk-calculator").exists())

    def test_task_manager_measurements_go_and_its_view_preferences_only_as_a_setting(self):
        state = "state/seeddesk-task-manager"
        measured = [self.write(f"{state}/{name}", b"") for name in (
            "history-v13.log", "history-v15.log", "measurement-v14.json", "measurement-v14.json.write-lock",
            "recorder-v14.lock", "frame-stalls-v3.json", "frame-stalls-clear.json",
            "frame-stalls-v3.json.write-lock", "install/install.sh", "preferences.json.write-lock")]
        preferences = [self.write(f"{state}/preferences.json", b'{"schema":1}'),
                       self.write(f"{state}/preferences.json.unreadable", b"damaged")]
        self.assertEqual(self.run_command("report"), 0, self.errors.getvalue())
        lines = self.output.getvalue().splitlines()
        for path, verdict in ((preferences[0], "KEEP"), (measured[1], "REMOVE on purge"),
                              (self.home / f"{state}/install", "REMOVE on purge")):
            index = next(i for i, line in enumerate(lines) if line.strip().startswith(f"{path}:"))
            self.assertIn(verdict, lines[index + 1])
        # The newest reading and the lock stand in memory, beside the frame-stall socket.
        live = [self.write(f"runtime/seeddesk-task-manager/{name}", b"")
                for name in ("measurement-v15.json", "measurement-v15.json.write-lock", "recorder-v15.lock")]
        self.output.seek(0)
        self.output.truncate()
        self.assertEqual(self.run_command("report"), 0, self.errors.getvalue())
        self.assertIn(f"{self.home / 'runtime/seeddesk-task-manager'}:", self.output.getvalue())
        self.assert_purge_ok()
        self.assert_all_absent(measured + live)
        self.assertFalse((self.home / "runtime/seeddesk-task-manager").exists())
        self.assertEqual(preferences[0].read_bytes(), b'{"schema":1}')
        self.assert_purge_ok("--include-settings")
        self.assertFalse((self.home / state).exists())

    def test_include_settings_help_promises_what_purge_keeps(self):
        with redirect_stdout(self.output), self.assertRaises(SystemExit):
            footprint.main(["--help"])
        self.assertIn("Calculator sessions", " ".join(self.output.getvalue().split()))

    def test_declared_runtime_sockets_remove_only_real_sockets(self):
        for relative in ("state/seeddesk-stopwatch/owner.socket", "runtime/seeddesk-task-manager-frame-stalls-v3"):
            with self.subTest(relative=relative):
                sock = self.bind_socket(relative)
                self.assert_purge_ok()
                self.assertFalse(sock.exists())
                # A regular file, directory, or symlink at the socket's name is kept.
                regular = self.write(relative, b"personal note")
                self.assert_purge_ok()
                self.assertEqual(regular.read_bytes(), b"personal note")
                regular.unlink()
                directory = self.home / relative
                directory.mkdir(parents=True)
                self.assert_purge_ok()
                self.assertTrue(directory.is_dir())
                directory.rmdir()
                target = self.write("unrelated/kept", b"do not delete")
                directory.symlink_to(target)
                self.assert_purge_ok()
                self.assertTrue(directory.is_symlink())
                self.assertEqual(target.read_bytes(), b"do not delete")
                directory.unlink()
                target.unlink()

    def test_account_runtime_purge_keeps_settings_recovery_and_unknown_data(self):
        root = ".local/share/seeddesk/runtime/"
        removed = [self.write(root + name) for name in (
            "artifact/session/program", "artifact-previous/binary", "installations/aaaa/saved-build.json",
            "loaded-build.json", "suppress-ready-record.json", ".install-fixture/binary",
            "staged/bundles/build", "root-helpers/spawner/rustup/toolchains/private/bin/rustc",
            "install.lock", "data-import.lock", "data/reports/crash", "data/performance/history",
            "data/application-crashes/crash")]
        for lock_name in ("install.lock", "data-import.lock"):
            os.chmod(self.home / root / lock_name, 0o600)
        settings = self.write(root + "data/state/desktop.json")
        kept = [self.write(root + name) for name in (
            "data/unknown-content",
            "data/state/unknown-layout", "data/state/user-applications/build", "unknown-runtime", "data/legacy-import-v1.json")]
        before = {path: path.read_bytes() for path in kept}
        self.assert_purge_ok()
        self.assert_all_absent(removed)
        self.assertTrue(settings.exists())
        self.assert_purge_ok("--include-settings")
        self.assertFalse(settings.exists())
        self.assertEqual({path: path.read_bytes() for path in kept}, before)
        self.assertIn("still contains retained or unknown", self.output.getvalue())

    def test_clipboard_history_is_named_and_purged_with_its_empty_state_parent(self):
        root = ".local/share/seeddesk/runtime/data/state/"
        history = [self.write(root + "clipboard-history/0000000000000001/entry.json", b'{"preview": "secret"}'),
                   self.write(root + "clipboard-history/0000000000000001/form-0", b"copied bytes")]
        spool = self.home / root / "clipboard-spool"
        spool.mkdir()
        self.assertEqual(self.run_command("report"), 0)
        text = self.output.getvalue()
        for name in ("clipboard-history", "clipboard-spool"):
            row = next(line for line in text.splitlines() if line.startswith(f"  {self.home / root / name}:"))
            self.assertIn("Clipboard", row)
        self.assert_purge_ok()
        self.assert_all_absent((*history, spool, self.home / root))

    def test_account_runtime_and_cache_parents_are_removed_only_when_empty(self):
        root = ".local/share/seeddesk/runtime/"
        self.write(root + "root-helpers/spawner/build")
        self.write("cache/seeddesk/package-updates/pacman/sync/refresh")
        self.write(".cache/seeddesk/package-updates/apt/scan")
        target = self.write("unrelated/package-database", b"keep target")
        (self.home / "cache/seeddesk/package-updates/pacman/local").symlink_to(target.parent, target_is_directory=True)
        unknown = self.write("cache/seeddesk/unknown/work")
        self.assert_purge_ok()
        self.assert_all_absent((self.home / ".local/share/seeddesk", self.home / ".cache/seeddesk",
                                self.home / "cache/seeddesk/package-updates"))
        self.assertEqual(target.read_bytes(), b"keep target")
        self.assertTrue(unknown.exists())

    def test_account_runtime_records_are_exact_and_unknown_neighbours_are_kept(self):
        root = ".local/share/seeddesk/runtime/"
        names = ("login-build-notice-v1", "loaded-build.json", "suppress-ready-record.json",
                 "runtime-layout-v1.json", "socket-directory-v1.json",
                 "socket-directory.lock", "session-provenance/ledger-v1.json", "data/state/login-checkout")
        records = [self.write(root + name) for name in names]
        kept = [self.write(root + name, b"personal work") for name in (
            "login-build-notice-v2", "runtime-layout-v2.json", "socket-directory-v2.json",
            "session-provenance/unknown.json")]
        rows = dict((path, entry) for entry, path in footprint.inventory(self.locations))
        for record in records:
            self.assertTrue(rows[record].file)
            self.assertTrue(rows[record].purge)
        parent = self.home / root / "session-provenance"
        self.assertTrue(rows[parent].empty_only)
        self.assertFalse(any(path in rows for path in kept))
        self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
        self.assertTrue(all(not path.exists() for path in records))
        self.assertEqual([path.read_bytes() for path in kept], [b"personal work"] * len(kept))
        self.assertTrue(parent.exists())
        kept[-1].unlink()
        self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
        self.assertFalse(parent.exists())

    def test_account_runtime_uses_nss_home_and_active_session_blocks_purge(self):
        path = self.write(".local/share/seeddesk/runtime/root-helpers/spawner/build")
        with patch.dict(os.environ, {"HOME": str(self.home / "elsewhere")}), \
                patch.object(footprint.subprocess, "run", return_value=SimpleNamespace(
                    returncode=0, stdout="LoadState=loaded\nActiveState=active\nMainPID=12\n")):
            self.assertEqual(footprint.roots(dict(os.environ))["account"][0], self.home / ".local/share/seeddesk/runtime")
            self.assertEqual(self.run_command("purge", "--yes", "--include-settings"), 1)
        self.assertTrue(path.exists())

    def test_table_app_ids_exist_in_the_current_tree(self):
        builtin = {path.name for path in (ROOT / "apps").iterdir() if path.is_dir() and (path / "Cargo.toml").is_file()}
        for entry in footprint.FOOTPRINT:
            if entry.root in ("state", "data", "cache") and entry.pattern.startswith("seeddesk-"):
                self.assertEqual(entry.app, entry.pattern.split("/")[0].removeprefix("seeddesk-"))
                self.assertIn(entry.app, builtin)

    def test_settings_opt_in_removes_settings_and_preserves_all_content(self):
        settings = [self.write(".config/seeddesk/preferences.json"), self.write("state/seeddesk-calculator/panes.json"),
                    self.write("state/seeddesk-file-explorer/layout"), self.write("state/seeddesk-hardware-inspector/layout"),
                    self.write("state/seeddesk-settings/layout"), self.write("state/seeddesk-notepad/recent-files.json"),
                    self.write("state/seeddesk-stopwatch/panes.json"),
                    self.write("state/seeddesk-task-manager/preferences.json"),
                    self.write(".local/state/seeddesk-lock-cards/pinned.json"),
                    self.write(".local/state/seeddesk/warnings/dismissed/example.json")]
        kept = [self.write("data/seeddesk-notepad/unsaved.txt"), self.write("state/seeddesk-paint/unsaved/work.png"),
                self.write("state/seeddesk-calculator/unsaved/0123456789abcdef"),
                self.write("state/seeddesk-stopwatch/session.json"), self.write("Videos/recording.mp4"),
                self.write(".local/state/seeddesk/recordings/draft.mp4"),
                self.write(".local/state/seeddesk/unknown/work"), self.write("config/mimeapps.list"),
                self.write("config/seeddesk-mimeapps.list"), self.write("config/seeddesk-xdg-terminals.list"),
                self.write(".cups/lpoptions"), self.write("data/keyrings/login"), self.write(".rustup/toolchain"),
                self.write(".local/share/seeddesk/app-repositories/example/local-work"),
                self.write(".codex/seeddesk-accounts/profile/auth.json")]
        before = {path: path.read_bytes() for path in kept}
        self.assert_purge_ok()
        self.assert_all_exist(settings)
        self.assert_purge_ok("--include-settings")
        self.assert_all_absent(settings)
        self.assertEqual({path: path.read_bytes() for path in kept}, before)
        self.assertIn("--include-settings", self.output.getvalue())
        self.assertIn("still contains retained or unknown", self.output.getvalue())

    def test_settings_opt_in_removes_the_shared_parent_only_when_empty(self):
        removed = self.write(".local/state/seeddesk/warnings/dismissed/example.json")
        self.assertEqual(self.run_command("report", "--include-settings"), 0)
        self.assertTrue(removed.exists())
        self.assertIn("remove only if empty", self.output.getvalue())
        self.assertEqual(self.run_command("purge", "--yes", "--include-settings"), 0)
        self.assertFalse((self.home / ".local/state/seeddesk").exists())

    def installation_records(self):
        return [self.write(name) for name in (
            ".local/share/seeddesk/app-repositories/.installed/example/installation.json",
            ".local/share/seeddesk/app-repositories/.installed/example/clone-hold",
            ".local/share/seeddesk/app-repositories/.installed/example/last-good/build",
            ".local/state/seeddesk/session-program",
            ".local/state/seeddesk/.session-program-interrupted")]

    def test_installation_records_are_kept_while_only_account_state_exists(self):
        records = self.installation_records()
        records.append(self.write(".local/share/seeddesk/runtime/data/state/user-applications/app/build"))
        settings = self.write(".local/share/seeddesk/runtime/data/state/desktop.json")
        self.assertFalse(footprint.SYSTEM_STATE.exists())
        before = {path: path.read_bytes() for path in records}
        self.assert_purge_ok("--include-settings")
        self.assert_all_exist(records)
        self.assertEqual({path: path.read_bytes() for path in records}, before)
        self.assertFalse(settings.exists())
        self.assertIn("needed while " + str(self.locations["account"][0] / "data/state"), self.output.getvalue())
        self.assertIn("retained content needs manual review", self.output.getvalue())

    def test_installation_records_are_purged_after_full_account_uninstall(self):
        records = self.installation_records()
        desktop = self.write(".local/share/seeddesk/runtime/data/state/desktop.json")
        application = self.write(".local/share/seeddesk/runtime/data/state/user-applications/app")
        # Model the account-side uninstall --purge: remove its declared files,
        # then the empty state parent. Never invoke uninstall on the host.
        desktop.unlink()
        application.unlink()
        application.parent.rmdir()
        desktop.parent.rmdir()
        self.assertFalse(desktop.parent.exists())
        self.assertFalse(footprint.SYSTEM_STATE.exists())
        self.assert_all_exist(records)
        self.assert_purge_ok("--include-settings")
        self.assert_all_absent(records)

    def test_installation_records_are_reported_when_full_uninstall_keeps_unknown_state(self):
        records = self.installation_records()
        unknown = self.write(".local/share/seeddesk/runtime/data/state/unknown-content", b"personal work")
        state = unknown.parent
        # The account uninstaller retains unknown content and its nonempty parent.
        rows = [(entry, path) for entry, path in footprint.inventory(self.locations) if entry.installation]
        self.assert_purge_ok("--include-settings")
        self.assert_all_exist(records)
        self.assertEqual(unknown.read_bytes(), b"personal work")
        lines = self.output.getvalue().splitlines()
        for entry, path in rows:
            row = next(i for i, line in enumerate(lines) if line.startswith(f"  {path}:"))
            self.assertIn("KEEP", lines[row + 1])
            self.assertIn(f"needed while {state} exists", lines[row + 1])
            self.assertIn("retained content needs manual review", lines[row + 1])

    def test_installation_records_are_purged_when_both_state_directories_are_absent(self):
        records = self.installation_records()
        self.assertFalse((self.locations["account"][0] / "data/state").exists())
        self.assertFalse(footprint.SYSTEM_STATE.exists())
        self.assert_purge_ok("--include-settings")
        self.assert_all_absent(records)

    def test_installation_records_are_kept_while_only_legacy_state_exists(self):
        records = self.installation_records()
        self.assertFalse((self.locations["account"][0] / "data/state").exists())
        footprint.SYSTEM_STATE.mkdir()
        self.assert_purge_ok("--include-settings")
        self.assert_all_exist(records)
        self.assertIn("needed while " + str(footprint.SYSTEM_STATE), self.output.getvalue())

    def test_installation_records_are_kept_when_either_state_path_is_unreadable(self):
        original_lstat = Path.lstat
        for state in (self.locations["account"][0] / "data/state", footprint.SYSTEM_STATE):
            with self.subTest(state=state):
                records = self.installation_records()
                self.clear_stream(self.output)
                def inspect(path, *args, **kwargs):
                    if path == state:
                        raise PermissionError("state inspection denied")
                    return original_lstat(path, *args, **kwargs)
                with patch.object(Path, "lstat", autospec=True, side_effect=inspect):
                    self.assert_purge_ok("--include-settings")
                self.assert_all_exist(records)
                self.assertIn(f"cannot establish that state at {state} is absent", self.output.getvalue())

    def process(self, identity, key, path):
        process = self.proc / str(identity)
        process.mkdir()
        atomic_file.write_bytes(process / "environ", f"{key}={path}\0".encode())
        return process

    def test_provider_profiles_in_use_by_chats_or_terminals_refuse(self):
        managed = self.write(".codex/seeddesk-accounts/profile/projects/memory.md")
        gemini = self.write(".gemini/seeddesk-accounts/profile/.gemini/antigravity-cli/antigravity-oauth-token")
        profile = self.home / ".gemini/seeddesk-accounts/profile"
        for key, path in (("CODEX_HOME", managed.parent.parent), ("CLAUDE_CONFIG_DIR", managed.parent.parent),
                          ("ANTIGRAVITY_GEMINI_DIR", profile / ".gemini"),
                          ("ANTIGRAVITY_APP_DATA_DIR", profile / ".gemini/antigravity-cli"), ("HOME", profile)):
            process = self.process(123, key, path)
            self.assertEqual(self.run_command("purge", "--yes", "--provider-accounts"), 1, key)
            self.assertTrue(managed.exists())
            self.assertTrue(gemini.exists())
            (process / "environ").unlink()
            process.rmdir()
        # Every ordinary process has the plain home, which holds the stores but is not inside one.
        process = self.process(124, "HOME", self.home)
        self.assertEqual(self.run_command("purge", "--yes", "--provider-accounts"), 0, self.errors.getvalue())
        self.assertFalse(managed.exists())
        self.assertFalse(gemini.exists())
        (process / "environ").unlink()
        process.rmdir()
        managed = self.write(".codex/seeddesk-accounts/profile/projects/memory.md")
        process = self.process(123, "CODEX_HOME", self.home / ".codex")
        with patch.object(Path, "read_bytes", side_effect=PermissionError("denied")):
            self.assertEqual(self.run_command("purge", "--yes", "--provider-accounts"), 1)
        self.assertTrue(managed.exists())
        self.assertEqual(self.run_command("purge", "--yes", "--provider-accounts"), 0)
        self.assertFalse(managed.exists())

    def test_provider_profiles_are_rechecked_after_confirmation(self):
        kept = self.write(".claude/seeddesk-accounts/profile/CLAUDE.md")
        def answer(prompt):
            self.process(123, "CLAUDE_CONFIG_DIR", kept.parent)
            return "yes"
        with self.tty_input(answer):
            self.assertEqual(self.run_command("purge", "--provider-accounts"), 1)
        self.assertTrue(kept.exists())

    def test_provider_accounts_are_opt_in_and_default_profiles_stay(self):
        managed = [self.write(".claude/seeddesk-accounts/profile/credentials.json"),
                   self.write(".claude/seeddesk-accounts/profile/CLAUDE.md"),
                   self.write(".claude/seeddesk-accounts/profile/projects/memory.md"),
                   self.write(".claude/seeddesk-accounts/profile/skills/example"),
                   self.write(".claude/seeddesk-accounts/profile/plugins/example"),
                   self.write(".codex/seeddesk-accounts/profile/auth.json")]
        ordinary = [self.write(".claude/settings.json"), self.write(".claude.json"),
                    self.write(".codex/auth.json")]
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue(all(path.exists() for path in managed))
        self.assertEqual(self.run_command("purge", "--yes", "--provider-accounts"), 0)
        self.assertTrue(all(not path.exists() for path in managed))
        self.assertTrue(all(path.exists() for path in ordinary))
        for text in ("whole profiles", "CLAUDE.md", "projects/", "skills/", "plugins/", "credentials.json"):
            self.assertIn(text, self.output.getvalue())

    def test_gemini_profiles_are_reported_and_removed_only_with_the_flag(self):
        store = self.home / ".gemini/seeddesk-accounts"
        managed = [self.write(".gemini/seeddesk-accounts/accounts.json"),
                   self.write(".gemini/seeddesk-accounts/profile/.gemini/antigravity-cli/antigravity-oauth-token")]
        ordinary = [self.write(".gemini/antigravity-cli/antigravity-oauth-token"), self.write(".gemini/settings.json")]
        self.assertEqual(self.run_command("report"), 0)
        lines = self.output.getvalue().splitlines()
        row = next(i for i, line in enumerate(lines) if line.startswith(f"  {store}:"))
        self.assertIn("Managed Gemini account profiles", lines[row])
        self.assertIn("KEEP", lines[row + 1])
        self.assertIn("requires --provider-accounts", lines[row + 1])
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue(all(path.exists() for path in managed))
        self.assertEqual(self.run_command("purge", "--yes", "--provider-accounts"), 0, self.errors.getvalue())
        self.assertTrue(all(not path.exists() for path in managed))
        self.assertTrue(all(path.exists() for path in ordinary))

    def test_gemini_overrides_are_reported_and_a_profile_names_its_store(self):
        override = self.home / "gemini-elsewhere"
        with patch.dict(os.environ, {"ANTIGRAVITY_GEMINI_DIR": str(override)}):
            self.write("gemini-elsewhere/seeddesk-accounts/accounts.json")
            self.write(".gemini/seeddesk-accounts/accounts.json")
            self.assertEqual(self.run_command("report"), 0)
        self.assertIn(str(override / "seeddesk-accounts"), self.output.getvalue())
        self.assertIn(str(self.home / ".gemini/seeddesk-accounts"), self.output.getvalue())
        profile = self.home / ".gemini/seeddesk-accounts/profile/.gemini"
        with patch.dict(os.environ, {"ANTIGRAVITY_GEMINI_DIR": str(profile)}):
            self.assertIn(self.home / ".gemini", footprint.roots(dict(os.environ))["gemini"])
        with patch.dict(os.environ, {"ANTIGRAVITY_GEMINI_DIR": "relative/.gemini"}):
            with self.assertRaises(footprint.Refusal):
                footprint.roots(dict(os.environ))

    def test_provider_overrides_and_old_xdg_homes_are_reported(self):
        override = self.home / "providers"
        with patch.dict(os.environ, {"CODEX_HOME": str(override)}):
            self.write("providers/seeddesk-accounts/login")
            self.write(".codex/seeddesk-accounts/login")
            self.write(".local/state/seeddesk-task-manager/history")
            self.assertEqual(self.run_command("report"), 0)
        self.assertIn(str(override / "seeddesk-accounts"), self.output.getvalue())
        self.assertIn(str(self.home / ".codex/seeddesk-accounts"), self.output.getvalue())
        self.assertIn(str(self.home / ".local/state/seeddesk-task-manager"), self.output.getvalue())

    def test_provider_override_inside_a_profile_reports_the_containing_store(self):
        managed = self.write(".codex/seeddesk-accounts/profile/projects/memory.md")
        with patch.dict(os.environ, {"CODEX_HOME": str(managed.parent.parent)}):
            locations = footprint.roots(dict(os.environ))
            self.assertIn(self.home / ".codex", locations["codex"])
            self.assertEqual(self.run_command("report", "--provider-accounts"), 0)
        self.assertIn("projects/", self.output.getvalue())

    def test_confirmation_is_required_and_declining_keeps_the_plan(self):
        kept = self.write("state/seeddesk-task-manager/install/file")
        with patch.object(footprint.sys, "stdin", io.StringIO("yes\n")):
            self.assertEqual(self.run_command("purge"), 1)
        self.assertIn("--yes", self.errors.getvalue())
        with self.tty_input("no"):
            self.assertEqual(self.run_command("purge"), 0)
        self.assertTrue(kept.exists())
        with self.tty_input("yes"):
            self.assertEqual(self.run_command("purge"), 0)
        self.assertFalse(kept.exists())

    def service_result(self, state, uid=None, pid="45"):
        return SimpleNamespace(returncode=0, stdout=f"LoadState=loaded\nActiveState={state}\nMainPID={pid}\n", stderr="")

    def probe(self, services=None, launchers="", sessions="", details=None):
        def run(arguments, **kwargs):
            command_index = 2 if len(arguments) > 2 and arguments[1] == "--user" else 1
            if arguments[command_index] == "show":
                return (services or {}).get(arguments[command_index + 1], self.service_result("inactive", pid="0"))
            if arguments[command_index] == "list-units":
                return SimpleNamespace(returncode=0, stdout=launchers, stderr="")
            if arguments[command_index] == "list-sessions":
                return SimpleNamespace(returncode=0, stdout=sessions, stderr="")
            return SimpleNamespace(returncode=0, stdout=(details or {}).get(arguments[command_index + 1], "Desktop=other\nService=login\n"), stderr="")
        return run

    def test_each_running_service_refuses_even_for_another_account(self):
        kept = self.write("state/seeddesk-task-manager/install/file")
        for unit in ("seeddesk.service", "seeddesk-login.service", "seeddesk-restart.service", "seeddesk-background-work.service"):
            for state in ("active", "activating", "deactivating", "reloading"):
                with self.subTest(unit=unit, state=state), self.with_probe({unit: self.service_result(state, os.getuid() + 1)}):
                    self.assert_purge_refused()
                    self.assertTrue(kept.exists())
        self.assertIn("Stop SeedDesk first", self.errors.getvalue())

    def test_unknown_service_state_or_failed_query_refuses(self):
        kept = self.write("state/seeddesk-task-manager/install/file")
        replies = [self.service_result("unknown"), SimpleNamespace(returncode=1, stdout="", stderr="failed"),
                   self.service_result("inactive", pid="45"), self.service_result("inactive", pid="")]
        for reply in replies:
            with self.with_probe({"seeddesk.service": reply}):
                self.assert_purge_refused()
                self.assertTrue(kept.exists())

    def test_absent_units_after_uninstall_allow_purge(self):
        removed = self.write("state/seeddesk-task-manager/install/file")
        reply = SimpleNamespace(returncode=4, stdout="LoadState=not-found\nActiveState=inactive\nMainPID=0\n", stderr="not found")
        services = {unit: reply for unit in ("seeddesk.service", "seeddesk-login.service", "seeddesk-restart.service", "seeddesk-background-work.service")}
        with self.with_probe(services):
            self.assert_purge_ok()
        self.assertFalse(removed.exists())

    def test_launchers_and_logind_sessions_are_checked(self):
        kept = self.write("state/seeddesk-task-manager/install/file")
        for launcher in ("seeddesk-launcher@1.service loaded active running text", "broken", "seeddesk-launcher@1.service loaded unknown running text",
                         "seeddesk-login@another-user.service loaded activating start text",
                         "seeddesk-login@person.service loaded unknown running text"):
            with self.with_probe(launchers=launcher):
                self.assert_purge_refused()
        for detail in ("Desktop=Other:SeedDesk\nService=login\n", "Desktop=\nService=seeddesk-login\n", "Desktop=other\n"):
            with self.with_probe(sessions="c2 1000 person", details={"c2": detail}):
                self.assert_purge_refused()
        atomic_file.write_text(footprint.LOGIN_RECORD, "/sys/fs/cgroup/user.slice/session-c2.scope")
        with self.with_probe(sessions="c2 1000 person"):
            self.assert_purge_refused()
        self.assertTrue(kept.exists())
        footprint.LOGIN_RECORD.unlink()
        with self.with_probe(launchers="seeddesk-launcher@1.service loaded inactive dead text", sessions="c2 1000 person"):
            self.assert_purge_ok()
        self.assertFalse(kept.exists())

    def test_launcher_and_login_probe_errors_fail_closed(self):
        kept = self.write("state/seeddesk-task-manager/install/file")
        for command in ("list-units", "list-sessions", "show-session"):
            normal = self.probe(sessions="c2 1000 person")
            def failed(arguments, **kwargs):
                return SimpleNamespace(returncode=1, stdout="", stderr="failed") if arguments[1] == command else normal(arguments, **kwargs)
            with patch.object(footprint.subprocess, "run", side_effect=failed):
                self.assertEqual(self.run_command("purge", "--yes"), 1)
        self.assertTrue(kept.exists())

    def test_mutator_purge_refuses_even_when_systemd_is_hidden(self):
        kept = self.write("state/seeddesk-task-manager/install/file")
        with patch.dict(os.environ, {"SEEDDESK_MUTATOR_CHAT_ID": "example"}):
            self.assertEqual(self.run_command("purge", "--yes"), 1)
        self.assertTrue(kept.exists())

    def test_purge_refuses_active_saved_build_load_unit_and_locks(self):
        root = ".local/share/seeddesk/runtime/"
        saved_build_id = "a" * 64
        saved_build_json = self.write(f"{root}installations/{saved_build_id}/saved-build.json", b'{"version":1}')
        load_lock, store_lock, install_lock, import_lock = self.write_runtime_locks(root, saved_build_id)

        with self.with_probe({"seeddesk-load-saved-build.service": self.service_result("active", pid="42")}):
            self.assert_purge_refused()
        self.assertTrue(saved_build_json.exists())
        self.assertIn("seeddesk-load-saved-build.service", self.errors.getvalue())

        for lock_path, lock_mode, expected_msg in (
            (load_lock, fcntl.LOCK_SH, "saved-build load is active"),
            (store_lock, fcntl.LOCK_EX, "saved-build operation is active"),
            (install_lock, fcntl.LOCK_EX, "installation or data import is active"),
            (import_lock, fcntl.LOCK_EX, "installation or data import is active"),
        ):
            self.clear_stream(self.errors)
            with self.hold_flock(lock_path, lock_mode):
                self.assert_purge_refused()
                self.assertTrue(saved_build_json.exists())
                self.assertIn(expected_msg, self.errors.getvalue())

        outside = self.write("outside/target", b"untouched")
        for bad_mode in (0o640, 0o644, 0o660):
            os.chmod(load_lock, bad_mode)
            self.assert_purge_refused(msg=f"mode {oct(bad_mode)} must be refused")
            self.assertTrue(saved_build_json.exists())
        load_lock.unlink()

        for plant in (lambda: os.link(outside, load_lock), lambda: load_lock.symlink_to(outside),
                      lambda: os.mkfifo(load_lock, 0o600)):
            plant()
            self.assert_purge_refused()
            self.assertTrue(saved_build_json.exists())
            load_lock.unlink()
            self.assertEqual(outside.read_bytes(), b"untouched")

        extra_entries = []
        inst_root = self.home / root / "installations"
        for i in range(footprint.MAX_INSTALLATIONS_ENTRIES):
            extra = inst_root / f"extra-{i:04d}"
            extra.mkdir()
            extra_entries.append(extra)
        self.clear_stream(self.errors)
        self.assert_purge_refused()
        self.assertIn("entry inspection limit", self.errors.getvalue())
        self.assertTrue(saved_build_json.exists())
        for extra in extra_entries:
            extra.rmdir()

        self.write(f"{root}installations/{saved_build_id}/.load.lock", b"")
        os.chmod(load_lock, 0o600)
        self.assert_purge_ok()
        self.assertFalse((self.home / root / "installations").exists())
        self.assertEqual(outside.read_bytes(), b"untouched")

    def test_user_bus_probe_uses_fixed_runtime_bus_and_fails_closed(self):
        # (a) Bare TTY without /run/user/<uid>/bus or XDG_RUNTIME_DIR/bus allows no-bus errors
        # on both systemd <= 255 and systemd >= 256.
        systemd_255_no_bus = SimpleNamespace(returncode=1, stdout="", stderr="Failed to connect to bus: No medium found\n")
        systemd_256_no_bus = SimpleNamespace(
            returncode=1,
            stdout="",
            stderr="Failed to connect to user scope bus via local transport: No such file or directory\n",
        )
        no_xdg_env = {k: v for k, v in self.environ.items() if k != "XDG_RUNTIME_DIR"}
        for no_bus_reply in (systemd_255_no_bus, systemd_256_no_bus):
            removable = self.write("state/seeddesk-task-manager/install/file")
            with patch.dict(os.environ, no_xdg_env, clear=True), \
                    self.with_probe({"seeddesk-load-saved-build.service": no_bus_reply}):
                self.assert_purge_ok()
            self.assertFalse(removable.exists())

        # (b) Existing fixed /run/user/<uid>/bus forces explicit user bus env and fails closed even if XDG_RUNTIME_DIR is unset.
        kept = self.write("state/seeddesk-task-manager/install/file")
        fixed_dir = self.base / "run-user" / str(os.getuid())
        fixed_dir.mkdir(parents=True)
        fixed_bus = fixed_dir / "bus"
        atomic_file.write_bytes(fixed_bus, b"")
        seen_envs = []
        for no_bus_reply in (systemd_255_no_bus, systemd_256_no_bus):
            with patch.dict(os.environ, no_xdg_env, clear=True), \
                    patch.object(footprint.subprocess, "run", side_effect=self.recording_user_probe(
                        {"seeddesk-load-saved-build.service": no_bus_reply}, seen_envs)):
                self.assert_purge_refused()
            self.assertTrue(kept.exists())
        self.assertTrue(seen_envs)
        self.assertEqual(seen_envs[0]["LC_ALL"], "C")
        self.assertEqual(seen_envs[0]["XDG_RUNTIME_DIR"], str(fixed_dir))
        self.assertEqual(seen_envs[0]["DBUS_SESSION_BUS_ADDRESS"], f"unix:path={fixed_bus}")

        # When fixed /run/user/<uid>/bus exists and is healthy, an unreadable XDG_RUNTIME_DIR is not inspected.
        bad_runtime = self.base / "unreadable-runtime"
        bad_runtime.mkdir()
        with patch.dict(os.environ, {**self.environ, "XDG_RUNTIME_DIR": str(bad_runtime)}, clear=True), \
                self.deny_os_lstat(bad_runtime / "bus", "declared bus denied"):
            self.assert_purge_ok()
        self.assertFalse(kept.exists())
        kept = self.write("state/seeddesk-task-manager/install/file")

        # (c) Dangling symlink at /run/user/<uid>/bus is treated as present (lstat) and fails closed.
        fixed_bus.unlink()
        fixed_bus.symlink_to(self.base / "nonexistent-target")
        for dangling_reply in (systemd_255_no_bus, systemd_256_no_bus):
            with self.with_probe({"seeddesk-load-saved-build.service": dangling_reply}):
                self.assert_purge_refused()
            self.assertTrue(kept.exists())
        fixed_bus.unlink()

        with self.deny_os_lstat(fixed_bus, "bus stat denied"):
            self.assert_purge_refused()
        self.assertTrue(kept.exists())

        # (e) When fixed /run/user/<uid>/bus is absent but XDG_RUNTIME_DIR/bus exists,
        # require_stopped targets XDG_RUNTIME_DIR/bus and fails closed on no-bus errors.
        declared_dir = self.home / "runtime"
        declared_dir.mkdir(parents=True, exist_ok=True)
        declared_bus = declared_dir / "bus"
        atomic_file.write_bytes(declared_bus, b"")
        declared_envs = []
        with patch.object(footprint.subprocess, "run", side_effect=self.recording_user_probe(
                {"seeddesk-load-saved-build.service": systemd_256_no_bus}, declared_envs)):
            self.assert_purge_refused()
        self.assertTrue(kept.exists())
        self.assertTrue(declared_envs)
        self.assertEqual(declared_envs[0]["XDG_RUNTIME_DIR"], str(declared_dir))
        self.assertEqual(declared_envs[0]["DBUS_SESSION_BUS_ADDRESS"], f"unix:path={declared_bus}")
        declared_bus.unlink()

    def test_account_runtime_removal_orders_installations_before_artifact_and_locks_last(self):
        root = ".local/share/seeddesk/runtime/"
        saved_build_id = "a" * 64
        self.write(root + "artifact/seeddeskctl", b"active")
        self.write(f"{root}installations/{saved_build_id}/artifact/seeddeskctl", b"frozen")
        self.write(f"{root}installations/{saved_build_id}/saved-build.json", b"{}")
        self.write(root + "loaded-build.json", b"{}")
        self.write(root + "suppress-ready-record.json", b"{}")
        self.write_runtime_locks(root, saved_build_id)

        removed_names = []
        real_unlink = os.unlink
        real_rmdir = os.rmdir

        def record_unlink(name, *args, **kwargs):
            removed_names.append(("unlink", str(name)))
            return real_unlink(name, *args, **kwargs)

        def record_rmdir(name, *args, **kwargs):
            removed_names.append(("rmdir", str(name)))
            return real_rmdir(name, *args, **kwargs)

        with patch.object(footprint.os, "unlink", side_effect=record_unlink), \
                patch.object(footprint.os, "rmdir", side_effect=record_rmdir):
            self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())

        self.assertLess(removed_names.index(("rmdir", "artifact")), removed_names.index(("unlink", ".load.lock")))
        self.assertLess(removed_names.index(("unlink", "saved-build.json")), removed_names.index(("unlink", ".load.lock")))
        self.assertLess(removed_names.index(("rmdir", saved_build_id)), removed_names.index(("unlink", "installations.lock")))

        removed_order = [
            Path(line.removeprefix("Removed "))
            for line in self.output.getvalue().splitlines()
            if line.startswith("Removed ")
        ]
        account_root = self.locations["account"][0]
        pos = {path: idx for idx, path in enumerate(removed_order)}
        for early in (
            account_root / "installations",
            account_root / "loaded-build.json",
            account_root / "suppress-ready-record.json",
        ):
            self.assertLess(pos[early], pos[account_root / "artifact"], f"{early} must precede artifact")
        for lock in (account_root / "install.lock", account_root / "data-import.lock"):
            self.assertLess(pos[account_root / "artifact"], pos[lock], f"artifact must precede {lock}")
            self.assertLess(pos[lock], pos[account_root], f"{lock} must precede empty runtime parent")

    def test_unrelated_purge_succeeds_with_symlinked_local_or_bind_mounted_installations(self):
        target_local = self.base / "external-local"
        (target_local / "share/seeddesk/runtime/artifact").mkdir(parents=True)
        atomic_file.write_bytes(target_local / "share/seeddesk/runtime/artifact/bin", b"kept")
        (self.home / ".local").symlink_to(target_local, target_is_directory=True)
        unrelated = self.write("state/seeddesk-task-manager/install/history", b"removable")
        self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
        self.assertFalse(unrelated.exists())
        self.assertTrue((target_local / "share/seeddesk/runtime/artifact/bin").exists())
        (self.home / ".local").unlink()

        # (b) Bind-mounted runtime/installations (kept by report) does not abort purging unrelated or sibling paths
        # when no saved build load is active, while STILL refusing if a saved build's .load.lock is held.
        saved_build_id = "a" * 64
        mounted_saved_build = self.write(f".local/share/seeddesk/runtime/installations/{saved_build_id}/saved-build.json", b"mounted")
        mounted_load_lock = self.write(f".local/share/seeddesk/runtime/installations/{saved_build_id}/.load.lock", b"")
        os.chmod(mounted_load_lock, 0o600)
        artifact = self.write(".local/share/seeddesk/runtime/artifact/seeddeskctl", b"active")
        loaded_marker = self.write(".local/share/seeddesk/runtime/loaded-build.json", b"{}")
        notice = self.write(".local/share/seeddesk/runtime/login-build-notice-v1", b"removable-notice")
        unrelated2 = self.write("state/seeddesk-task-manager/install/history2", b"removable")
        inst_root = self.home / ".local/share/seeddesk/runtime/installations"
        mounted_inodes = {
            inst_root.stat().st_ino,
            mounted_saved_build.parent.stat().st_ino,
            mounted_load_lock.stat().st_ino,
        }

        with self.hold_flock(mounted_load_lock, fcntl.LOCK_SH), self.fake_mount_ids(mounted_inodes, 3):
            self.assert_purge_refused()
            self.assert_all_exist((artifact, loaded_marker, notice))
            self.assertIn("saved-build load is active", self.errors.getvalue())

        with self.fake_mount_ids(mounted_inodes, 3):
            self.assert_purge_ok()
        self.assert_all_absent((unrelated2, notice, artifact, loaded_marker))
        self.assertEqual(mounted_saved_build.read_bytes(), b"mounted")

        # (c) Bind-mounted runtime/ itself keeps the runtime/ mountpoint while still honoring .load.lock
        # contention and purging eligible children inside the mount once idle.
        rt_root = self.locations["account"][0]
        rt_artifact = self.write(".local/share/seeddesk/runtime/artifact/seeddeskctl", b"mounted-active")
        rt_saved_build_json = self.write(f".local/share/seeddesk/runtime/installations/{saved_build_id}/saved-build.json", b"mounted-saved-build")
        rt_load_lock = self.write(f".local/share/seeddesk/runtime/installations/{saved_build_id}/.load.lock", b"")
        os.chmod(rt_load_lock, 0o600)
        rt_inodes = {
            rt_root.stat().st_ino,
            rt_artifact.parent.stat().st_ino,
            rt_artifact.stat().st_ino,
            (rt_root / "installations").stat().st_ino,
            rt_saved_build_json.parent.stat().st_ino,
            rt_saved_build_json.stat().st_ino,
            rt_load_lock.stat().st_ino,
        }

        with self.hold_flock(rt_load_lock, fcntl.LOCK_SH), self.fake_mount_ids(rt_inodes, 4):
            self.clear_stream(self.errors)
            self.assert_purge_refused()
            self.assert_all_exist((rt_artifact, rt_saved_build_json))
            self.assertIn("saved-build load is active", self.errors.getvalue())

        with self.fake_mount_ids(rt_inodes, 4):
            self.assert_purge_ok()
        self.assert_all_absent((rt_artifact, rt_saved_build_json))
        self.assertTrue(rt_root.exists())

        # (d) Individually bind-mounted saved build subdir inside installations/ still refuses purge when .load.lock is held.
        sub_artifact = self.write(".local/share/seeddesk/runtime/artifact/seeddeskctl", b"active")
        sub_saved_build_json = self.write(f".local/share/seeddesk/runtime/installations/{saved_build_id}/saved-build.json", b"sub-mounted")
        sub_load_lock = self.write(f".local/share/seeddesk/runtime/installations/{saved_build_id}/.load.lock", b"")
        os.chmod(sub_load_lock, 0o600)
        sub_inodes = {
            sub_saved_build_json.parent.stat().st_ino,
            sub_saved_build_json.stat().st_ino,
            sub_load_lock.stat().st_ino,
        }

        with self.hold_flock(sub_load_lock, fcntl.LOCK_SH), self.fake_mount_ids(sub_inodes, 5):
            self.clear_stream(self.errors)
            self.assert_purge_refused()
            self.assertTrue(sub_artifact.exists())
            self.assertIn("saved-build load is active", self.errors.getvalue())

        with self.fake_mount_ids(sub_inodes, 5):
            self.assert_purge_ok()
        self.assertFalse(sub_artifact.exists())
        self.assertEqual(sub_saved_build_json.read_bytes(), b"sub-mounted")

    def test_session_starting_during_confirmation_is_rechecked(self):
        kept = self.write("state/seeddesk-task-manager/install/file")
        normal = self.probe()
        checks = 0
        def starting(arguments, **kwargs):
            nonlocal checks
            if arguments[:3] == ["/usr/bin/systemctl", "show", "seeddesk.service"]:
                checks += 1
                if checks == 2:
                    return self.service_result("active")
            return normal(arguments, **kwargs)
        with patch.object(footprint.subprocess, "run", side_effect=starting):
            self.assertEqual(self.run_command("purge", "--yes"), 1)
        self.assertTrue(kept.exists())

    def test_symlinks_cannot_redirect_removal_outside_the_table(self):
        outside = self.write("outside/precious")
        cache = self.home / "state"
        cache.mkdir()
        (cache / "seeddesk-task-manager").symlink_to(outside.parent, target_is_directory=True)
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue(outside.exists())
        self.assertTrue((cache / "seeddesk-task-manager").is_symlink())
        (cache / "seeddesk-task-manager").unlink()
        (cache / "seeddesk-task-manager").mkdir()
        (cache / "seeddesk-task-manager/install").mkdir()
        (cache / "seeddesk-task-manager/install/link").symlink_to(outside.parent, target_is_directory=True)
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue(outside.exists())
        self.assertFalse((cache / "seeddesk-task-manager").exists())

    def test_symlinked_ancestor_is_kept(self):
        outside = self.write("outside/seeddesk-task-manager/precious")
        (self.home / "state").symlink_to(self.home / "outside", target_is_directory=True)
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue(outside.exists())
        self.assertIn("No files below this parent will be removed", self.output.getvalue())

    def test_symlinked_home_or_cache_explains_why_its_files_are_kept(self):
        cache = self.home / ".cache"
        target = self.home / "cache-target"
        target.mkdir()
        cache.symlink_to(target, target_is_directory=True)
        (target / "seeddesk").mkdir()
        atomic_file.write_text(target / "seeddesk/helper", "kept")
        with patch.dict(os.environ, {"XDG_RUNTIME_DIR": str(cache)}):
            self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue((target / "seeddesk/helper").exists())
        alias = self.base / "home-alias"
        alias.symlink_to(self.home, target_is_directory=True)
        kept = self.write(".local/state/seeddesk/mutator-events/file")
        with patch.dict(os.environ, {"HOME": str(alias)}):
            self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue(kept.exists())
        self.assertIn("purge does not follow symlinked parents", self.output.getvalue())

    def test_cursor_themes_need_a_generated_name_and_marker(self):
        good = self.write(".local/share/icons/SeedDesk-0123456789abcdef/index.theme", b"[Icon Theme]\nX-SeedDesk-Generated=true\n")
        kept = [self.write(".local/share/icons/SeedDesk-aaaaaaaaaaaaaaaa/index.theme", b"person's theme"),
                self.write(".local/share/icons/SeedDesk-personal/index.theme", b"X-SeedDesk-Generated=true\n"),
                self.write(".local/share/icons/.seeddesk-cursor-theme-incomplete/file")]
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertFalse(good.exists())
        self.assertTrue(all(path.exists() for path in kept))

    def test_gtk_themes_need_a_generated_name_and_marker(self):
        good = self.write(".local/share/themes/SeedDesk-0123456789abcdef/index.theme", b"[Desktop Entry]\nX-SeedDesk-Generated=true\n")
        css = self.write(".local/share/themes/SeedDesk-0123456789abcdef/gtk-4.0/gtk.css", b"generated CSS")
        kept = [self.write(".local/share/themes/SeedDesk-aaaaaaaaaaaaaaaa/index.theme", b"person's theme"),
                self.write(".local/share/themes/SeedDesk-personal/index.theme", b"X-SeedDesk-Generated=true\n"),
                self.write(".local/share/themes/.seeddesk-gtk-theme-incomplete/file")]
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertFalse(good.exists())
        self.assertFalse(css.exists())
        self.assertTrue(all(path.exists() for path in kept))

    def test_theme_faces_need_a_generated_name_and_marker(self):
        good = self.write(".local/share/fonts/SeedDesk-0123456789abcdef/SeedDesk.txt", b"Installed by SeedDesk.\nX-SeedDesk-Generated=true\n")
        face = self.write(".local/share/fonts/SeedDesk-0123456789abcdef/Orbitron.ttf", b"a face")
        kept = [self.write(".local/share/fonts/SeedDesk-aaaaaaaaaaaaaaaa/SeedDesk.txt", b"person's note"),
                self.write(".local/share/fonts/SeedDesk-bbbbbbbbbbbbbbbb/index.theme", b"X-SeedDesk-Generated=true\n"),
                self.write(".local/share/fonts/SeedDesk-personal/SeedDesk.txt", b"X-SeedDesk-Generated=true\n"),
                self.write(".local/share/fonts/Personal/Mine.ttf", b"a person's own face"),
                self.write(".local/share/fonts/.seeddesk-fonts-incomplete/Cabin.ttf")]
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertFalse(good.exists())
        self.assertFalse(face.exists())
        self.assertTrue(all(path.exists() for path in kept))

    def test_wrong_file_types_are_kept(self):
        kept = self.write("state/seeddesk-task-manager", b"personal file")
        directory = self.home / ".local/state/seeddesk/dependency-updates.json"
        directory.mkdir(parents=True)
        self.assertEqual(self.run_command("purge", "--yes"), 0)
        self.assertTrue(kept.exists())
        self.assertTrue(directory.exists())

    def test_every_default_purge_entry_is_reached_and_no_unknown_paths_are_removed(self):
        for entry in footprint.FOOTPRINT:
            if not entry.purge:
                continue
            base = self.locations[entry.root][0]
            name = entry.pattern.replace("*", "0123456789abcdef")
            path = base / name
            if entry.theme:
                path.mkdir(parents=True)
                atomic_file.write_text(path / entry.marker, "X-SeedDesk-Generated=true\n")
            elif entry.file:
                path.parent.mkdir(parents=True, exist_ok=True)
                atomic_file.write_text(path, "{}")
                if entry.root == "account" and entry.pattern in ("install.lock", "data-import.lock"):
                    os.chmod(path, 0o600)
            elif entry.socket:
                self.bind_socket(path.relative_to(self.home))
            elif entry.empty_only:
                path.mkdir(parents=True, exist_ok=True)
            else:
                path.mkdir(parents=True, exist_ok=True)
                atomic_file.write_text(path / "sample", "expendable")
        outside = self.write("cache/seeddesk-mystery-app/own-work")
        rows = footprint.inventory(self.locations)
        planned = [path for entry, path in rows if entry.purge]
        self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
        # Account state keeps installation records and their nonempty parents;
        # every other declared expendable entry is still removed.
        retained = self.home / ".local/share/seeddesk"
        account = self.locations["account"][0]
        kept = {retained, account, account / "data", account / "data/state"}
        kept.update(path for entry, path in rows if entry.installation)
        self.assertEqual({path for path in planned if path.exists()}, kept)
        self.assertEqual(set(retained.iterdir()), {retained / "app-repositories", account})
        self.assertTrue(outside.exists())

    def test_camera_placeholders_purge_only_when_empty_and_keep_flatpak_db(self):
        empty_wp_cfg = self.home / ".config/wireplumber"
        empty_wp_data = self.home / ".local/share/wireplumber"
        populated_pw = self.home / ".config/pipewire"
        override = populated_pw / "custom.conf"
        flatpak_db = self.home / ".local/share/flatpak/db"
        empty_wp_cfg.mkdir(parents=True)
        empty_wp_data.mkdir(parents=True)
        populated_pw.mkdir(parents=True)
        atomic_file.write_text(override, "# user override\n")
        flatpak_db.mkdir(parents=True)
        self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
        self.assertFalse(empty_wp_cfg.exists())
        self.assertFalse(empty_wp_data.exists())
        self.assertTrue(override.exists())
        self.assertTrue(flatpak_db.exists())

    def test_root_and_relative_home_are_refused(self):
        with patch.object(footprint.os, "getuid", return_value=0), patch.object(footprint.os, "geteuid", return_value=0):
            self.assertEqual(self.run_command("report"), 1)
        with patch.dict(os.environ, {"HOME": "relative"}):
            self.assertEqual(self.run_command("purge", "--yes"), 1)

    def test_transcript_header_does_not_replay_answers_or_read_the_tail(self):
        class HeaderOnly(io.StringIO):
            def __next__(self):
                if self.tell():
                    raise AssertionError("read past the header")
                return super().__next__()
        with patch.object(Path, "open", return_value=HeaderOnly('{"kind":"created","worktree":"/workspace"}\n')), patch.object(footprint.chat_transcript, "read", side_effect=AssertionError("replayed")):
            self.assertEqual(footprint.transcript_header(self.base / "chat"), {"kind": "created", "worktree": "/workspace"})

    def test_repository_report_includes_current_and_historical_external_storage(self):
        canonical = self.base / "checkout"
        common = canonical / ".git"
        shared = common / "seeddesk"
        shared.mkdir(parents=True)
        current, historical = self.base / "current", self.base / "historical"
        storage_paths = [base / ".seeddesk-mutator-worktrees" / canonical.name
                         for base in (canonical.parent, current, historical)]
        for storage in storage_paths:
            storage.mkdir(parents=True)
            atomic_file.write_text(storage / "local-work", "keep")
        atomic_file.write_text(shared / "mutator-settings.json", json.dumps({"worktree_storage_bases": [str(current)]}))
        placements = shared / "mutator-storage"
        placements.mkdir()
        atomic_file.write_text(placements / "example.json", json.dumps({"worktree": str(storage_paths[2] / "chat-old")}))
        logs = shared / "mutator-chats"
        logs.mkdir()
        conversation = logs / ("a" * 32 + ".jsonl")
        atomic_file.write_text(conversation, json.dumps({"kind": "created", "worktree": str(storage_paths[2] / "chat-old")}) + "\n")
        atomic_file.write_text(logs / ("0" * 32 + ".jsonl"), '{"kind":"created","worktree":"relative"}\n')
        atomic_file.write_bytes(logs / ("1" * 32 + ".jsonl"), b"broken\xff\n")
        for path in (canonical / "target", shared / "compiler-cache", self.home / ".cache/seeddesk-fresh-install"):
            path.mkdir(parents=True)
            atomic_file.write_text(path / "sample", "rebuildable")
        def fake_git(root, *arguments):
            if "rev-parse" in arguments:
                return str(common)
            return f"worktree {canonical}\0\0worktree {storage_paths[1] / 'chat-current/SeedDesk'}\0\0"
        with patch.object(footprint, "git", side_effect=fake_git), redirect_stdout(self.output):
            footprint.repository_report(canonical, self.home)
        text = self.output.getvalue()
        for path in (*storage_paths, canonical, shared, self.home / ".cache/seeddesk-fresh-install"):
            self.assertIn(str(path), text)
            self.assertTrue(path.exists())
        commands = [line.strip() for line in text.splitlines() if line.strip().startswith("rm -rf")]
        self.assertTrue(commands)
        self.assertFalse(any(str(logs) in line for line in commands))
        self.assertIn("worktree remove --", text)
        self.assertIn("KEEP conversations", text)
        self.assertIn("Repository coverage incomplete for", text)
        self.assertTrue(conversation.exists())

    def quarantine_layout(self, canonical):
        """A checkout with Quarantine storage beside it, as the Mutator places it."""
        canonical.mkdir(parents=True, exist_ok=True)
        storage = canonical.parent / ".seeddesk-mutator-quarantine" / canonical.name
        sign_in = support.write_file(storage / "cells" / ("c" * 32) / ".provider-state/claude/.credentials.json", b"secret")
        bundle = support.write_file(storage / "bundles" / ("b" * 32) / "fact_sheet.json", b"{}")
        return storage, [sign_in, bundle]

    def report_repository(self, canonical, root=None):
        common = canonical / ".git"
        (common / "seeddesk").mkdir(parents=True, exist_ok=True)

        def fake_git(_root, *arguments):
            return str(common) if "rev-parse" in arguments else f"worktree {canonical}\0\0"
        self.clear_stream(self.output)
        with patch.object(footprint, "git", side_effect=fake_git), redirect_stdout(self.output):
            footprint.repository_report(root or canonical, self.home)
        return self.output.getvalue()

    def test_repository_report_names_quarantine_storage_and_its_sign_in_copies(self):
        canonical = self.base / "projects" / "SeedDesk"
        storage, contents = self.quarantine_layout(canonical)
        text = self.report_repository(canonical)
        lines = text.splitlines()
        shown = next(line for line in lines if line.strip().startswith(f"{storage}:"))
        self.assertIn("Quarantine", shown)
        self.assertIn("KEEP while a Quarantine chat runs", shown)
        self.assertIn(f"{storage / 'cells'} holds a copy of a provider sign-in: these are credentials", text)
        self.assertIn("Once no Quarantine chat runs", text)
        self.assertIn(f"rm -rf -- {storage}", [line.strip() for line in lines])
        self.assertIn(f"rmdir -- {storage.parent}", text)
        self.assert_all_exist(contents)

    def test_repository_report_finds_quarantine_storage_beside_the_real_checkout(self):
        real = self.base / "disk" / "SeedDesk"
        storage, contents = self.quarantine_layout(real)
        link = self.base / "linked"
        link.symlink_to(real, target_is_directory=True)
        text = self.report_repository(link)
        self.assertIn(f"rm -rf -- {storage}", [line.strip() for line in text.splitlines()])
        self.assertNotIn(str(self.base / ".seeddesk-mutator-quarantine"), text)
        self.assert_all_exist(contents)

    def test_repository_report_without_quarantine_storage_says_nothing_of_it(self):
        canonical = self.base / "projects" / "SeedDesk"
        (canonical.parent / ".seeddesk-mutator-quarantine" / "OtherCheckout").mkdir(parents=True)
        text = self.report_repository(canonical)
        self.assertNotIn("Quarantine", text)

    def test_aliased_xdg_state_and_data_retains_notepad_drafts_even_with_include_settings(self):
        shared = self.home / "shared"
        draft = self.write("shared/seeddesk-notepad/unsaved.txt", b"important draft")
        layout = self.write("shared/seeddesk-notepad/layout.json", b"{}")
        calc = self.write("shared/seeddesk-calculator/panes.json", b"{}")
        with patch.dict(os.environ, {"XDG_STATE_HOME": str(shared), "XDG_DATA_HOME": str(shared)}):
            self.assertEqual(self.run_command("purge", "--yes", "--include-settings"), 0, self.errors.getvalue())
        self.assertEqual(draft.read_bytes(), b"important draft")
        self.assertEqual(layout.read_bytes(), b"{}")
        self.assertFalse(calc.exists())
        self.assertIn("the person's tabs and unsaved drafts", self.output.getvalue())

        # Symlinked XDG_DATA_HOME pointing to XDG_STATE_HOME also vetoes removal.
        link = self.home / "data-link"
        link.symlink_to(shared, target_is_directory=True)
        with patch.dict(os.environ, {"XDG_STATE_HOME": str(shared), "XDG_DATA_HOME": str(link)}):
            self.assertEqual(self.run_command("purge", "--yes", "--include-settings"), 0, self.errors.getvalue())
        self.assertEqual(draft.read_bytes(), b"important draft")

    def test_aliased_xdg_config_state_and_cache_runtime_honor_strictest_declaration(self):
        shared = self.home / "shared-cfg"
        cfg = self.write("shared-cfg/sdscheduler/config.json", b"scheduler config")
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(shared), "XDG_STATE_HOME": str(shared)}):
            self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
            self.assertEqual(cfg.read_bytes(), b"scheduler config")
            self.assertEqual(self.run_command("purge", "--yes", "--include-settings"), 0, self.errors.getvalue())
            self.assertFalse(cfg.exists())

        shared_cache = self.home / "shared-cache"
        unknown = self.write("shared-cache/seeddesk/unknown-user-file", b"keep unknown")
        update_cache = self.write("shared-cache/seeddesk/package-updates/scan", b"expendable")
        synced_servers = self.write("shared-cache/seeddesk/rust-toolchain-hosts-synced.json", b"{}")
        with patch.dict(os.environ, {"XDG_CACHE_HOME": str(shared_cache), "XDG_RUNTIME_DIR": str(shared_cache)}):
            self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
        self.assertFalse(update_cache.exists())
        self.assertFalse(synced_servers.exists())
        self.assertEqual(unknown.read_bytes(), b"keep unknown")

    def test_same_dev_mount_id_mismatch_is_refused_in_plan_inspect_and_remove(self):
        # Nested bind mount (same st_dev, different mnt_id) inside a removable tree.
        nested = self.write("state/seeddesk-task-manager/install/sub/precious", b"mounted data")
        sub_ino = nested.parent.stat().st_ino

        with self.fake_mount_ids({sub_ino}, 1):
            self.assert_purge_ok()
            self.assertEqual(nested.read_bytes(), b"mounted data")
            self.assertIn("crosses into another mount", self.output.getvalue())
            with footprint.parent_directory(self.home / "state/seeddesk-task-manager/install") as parent:
                with self.assertRaisesRegex(footprint.Refusal, "crosses into another mount"):
                    footprint.inspect_tree(parent, "install")
                with self.assertRaisesRegex(footprint.Refusal, "crosses into another mount"):
                    footprint.remove_at(parent, "install", os.fstat(parent).st_dev)
            self.assertEqual(nested.read_bytes(), b"mounted data")

        top_dir = self.write("runtime/seeddesk/mounted-file", b"top mount").parent
        leaf_file = self.write(".local/share/seeddesk/runtime/login-build-notice-v1", b"bind file")
        empty_dir = self.home / "cache/seeddesk"
        empty_dir.mkdir(parents=True, exist_ok=True)
        mounted_inodes = {top_dir.stat().st_ino, leaf_file.stat().st_ino, empty_dir.stat().st_ino}

        with self.fake_mount_ids(mounted_inodes, 2):
            self.assert_purge_ok()
        self.assert_all_exist((top_dir / "mounted-file", leaf_file, empty_dir))

    def test_missing_or_malformed_fdinfo_mnt_id_fails_closed_without_st_dev_fallback(self):
        fake_fdinfo = self.base / "fdinfo"
        fake_fdinfo.mkdir()
        kept = self.write("state/seeddesk-task-manager/install/file", b"keep me")
        with patch.object(footprint, "FDINFO", fake_fdinfo):
            with self.assertRaises(footprint.Refusal):
                footprint.mount_id(999)
            for body in (
                "pos:\t0\nflags:\t02000000\n",
                "mnt_id:\tabc\n",
                "mnt_id:\t\n",
                "mnt_id: 42\n",
                "mnt_id:\t-1\n",
            ):
                atomic_file.write_text(fake_fdinfo / "999", body)
                with self.assertRaises(footprint.Refusal, msg=repr(body)):
                    footprint.mount_id(999)
            atomic_file.write_text(fake_fdinfo / "999", "pos:\t0\nmnt_id:\t42\nino:\t7\n")
            self.assertEqual(footprint.mount_id(999), 42)
            # With missing fdinfo for real descriptors, purge must fail closed (keep files).
            self.assertEqual(self.run_command("purge", "--yes"), 0, self.errors.getvalue())
        self.assertEqual(kept.read_bytes(), b"keep me")
        self.assertIn("cannot prove safe removal", self.output.getvalue())


class UninstallHelperTests(unittest.TestCase):
    def stage_script(self, base, script_name, *, account, os_release=None):
        (base / "scripts").mkdir(exist_ok=True)
        (base / "src").mkdir(exist_ok=True)
        legacy = base / "legacy-seeddeskctl"
        controller = base / "maintenance-seeddeskctl"
        marker = base / "executed"
        identity = base / "id"
        spawner = base / "spawner"
        for path, body in (
            (controller, f"touch '{marker}'"),
            # Relocate the fixed paths into this fixture, keeping the real shell
            # behavior. The ID fixture represents an ordinary, unprivileged caller.
            (identity, "echo 1000"),
            (spawner, "echo " + ("account-v1" if account else "legacy-v1")),
        ):
            support.write_script(path, "#!/bin/sh\n" + body + "\n")
        support.write_file(
            base / "src/locations.conf",
            (ROOT / "src/locations.conf").read_text()
            .replace("/var/lib/seeddesk/artifact/seeddeskctl", str(legacy))
            .replace("/var/lib/seeddesk/maintenance/seeddeskctl", str(controller)),
        )
        script_text = ((ROOT / script_name).read_text()
                       .replace("/usr/bin/id", str(identity))
                       .replace("/usr/lib/seeddesk/spawner/seeddesk-spawner", str(spawner)))
        if os_release is not None:
            host_identity = support.write_file(base / "os-release", os_release)
            script_text = script_text.replace("/etc/os-release", str(host_identity))
        script = support.write_file(base / script_name, script_text)
        return script, controller, identity, marker

    def test_helper_prints_options_and_never_executes_the_controller(self):
        for os_release, manager, removal, review in (
            ("ID=ubuntu\nVERSION_ID=24.04\n", "apt",
             "sudo apt remove seeddesk-host-development seeddesk-host-install", "Review unused dependencies separately"),
            ("ID=arch\n", "pacman",
             "sudo pacman -R seeddesk-host-development seeddesk-host-install", "Review unused dependencies separately"),
            ("ID=unrecognised\nVERSION_ID=99\n", "unknown",
             "seeddesk-host-development seeddesk-host-install", "Review unused dependencies separately"),
        ):
            for account in (False, True):
                with self.subTest(manager=manager, account=account):
                    self.check_helper(os_release, manager, removal, review, account)

    def check_helper(self, os_release, manager, removal, review, account):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            copy_gate_scripts(base, "scripts/uninstall.sh")
            script, controller, identity, marker = self.stage_script(
                base, "scripts/uninstall.sh", account=account, os_release=os_release)
            result = subprocess.run(["sh", str(script)], capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(f"sudo {controller} uninstall", result.stdout)
            self.assertIn("uninstall [--dry-run] [--disable | --purge] [--keep-packages] [--yes]", result.stdout)
            self.assertIn("unsupported", result.stdout)
            self.assertIn("sudo make run-fast refreshes the maintenance controller", result.stdout)
            for option in ("--dry-run", "--disable", "--purge", "--keep-packages", "--yes"):
                self.assertIn(option, result.stdout)
            self.assertIn("make uninstall-report", result.stdout)
            self.assertIn("seeddesk-host-* claim packages", result.stdout)
            self.assertFalse(marker.exists())
            controller.unlink()
            result = subprocess.run(["sh", str(script)], capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("No system installation", result.stdout)
            self.assertIn(removal, result.stdout)
            self.assertIn(review, result.stdout)
            atomic_file.write_text(identity, "#!/bin/sh\necho 0\n")
            (base / "src/locations.conf").unlink()
            result = subprocess.run(["sh", str(script)], capture_output=True, text=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Refusing", result.stderr)

    def test_stop_helper_names_fixed_maintenance_without_executing_it(self):
        for account in (False, True):
            with self.subTest(account=account), tempfile.TemporaryDirectory() as temporary:
                base = Path(temporary)
                script, controller, identity, marker = self.stage_script(base, "scripts/stop.sh", account=account)
                result = subprocess.run(["sh", str(script)], capture_output=True, text=True, check=False)
                self.assertEqual(result.returncode, 1)
                self.assertIn(f"sudo {controller} stop", result.stderr)
                self.assertFalse(marker.exists())
                atomic_file.write_text(identity, "#!/bin/sh\necho 0\n")
                (base / "src/locations.conf").unlink()
                result = subprocess.run(["sh", str(script)], capture_output=True, text=True, check=False)
                self.assertEqual(result.returncode, 1)
                self.assertIn("Refusing to interpret", result.stderr)
                self.assertNotIn("cannot open", result.stderr)
