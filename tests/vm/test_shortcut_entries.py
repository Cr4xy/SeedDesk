"""Finite desktop fixture publication and cleanup; filesystem commands are real, and the shared
scenario bridge is never asked to launch anything.
"""
from pathlib import Path
import re
import subprocess
import tempfile
from types import SimpleNamespace
import unittest

from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.operation import Deadline, ObservationAuthority
from vm_acceptance.operation_executor import CaseLedger
from vm_acceptance.scenario_bridge import GuestScenarioBridge
from vm_acceptance.scenario_driver import ReceiverRegistry
from vm_acceptance.shortcut_fixture_backend import GuestShortcutFixtures
import atomic_file


class EntryGuest:
    def __init__(self, directory):
        self.home = Path(directory) / "home"
        self.applications = Path(directory) / "applications"
        self.home.mkdir()
        self.applications.mkdir()
        self.observation_authority = ObservationAuthority()
        self.commands = []
        self.lose_publication = False

    def translate(self, text):
        return text.replace("/home/seedtest/", str(self.home) + "/").replace(
            "/usr/share/applications/", str(self.applications) + "/")

    def ssh(self, command, **kwargs):
        self.commands.append(command)
        if command == "id -u seedtest":
            return subprocess.CompletedProcess(command, 0, "1000\n", "")
        translated = self.translate(command)
        translated = translated.replace("sudo sh -c ", "sh -c ")
        translated = re.sub(r"chown seedtest:seedtest [^ &]+", "true", translated)
        result = subprocess.run(["/bin/bash", "-c", translated], capture_output=True,
                                text=True, timeout=5, check=kwargs.get("check", True))
        if self.lose_publication and "/usr/share/applications/." in command and "ln -- " in command:
            raise ConnectionError("lost successful entry publication reply")
        return result

    def observe_json_state(self, path):
        pass

    def observe_desktop(self):
        return {"session_id": "session"}


class EntryBridge(GuestScenarioBridge):
    def __init__(self, guest):
        self.guest = guest
        token = guest.observation_authority.capture()
        registry = ReceiverRegistry(token)
        executor = SimpleNamespace(ledger=CaseLedger())
        super().__init__(guest, SimpleNamespace(token=token), executor,
                         object(), registry, lambda seconds, dilate: Deadline.after(seconds))
        self.instance = ApplicationInstance("desktop-entry", "session", 1,
                                             ProcessIdentity(101, 400), 7, token)


class ShortcutEntryContracts(unittest.TestCase):
    def fixture(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        guest = EntryGuest(directory.name)
        bridge = EntryBridge(guest)
        backend = GuestShortcutFixtures(guest, bridge, object())
        return guest, bridge, backend

    def test_lost_publication_reply_retains_exact_source_for_cleanup(self):
        guest, bridge, backend = self.fixture()
        guest.lose_publication = True
        with self.assertRaisesRegex(ConnectionError, "lost successful entry"):
            backend.prepare_entries()
        published = list(guest.applications.iterdir())
        self.assertEqual(len(published), 1)
        records = list(backend._entries.values())
        self.assertEqual(len(records), 1)
        source = Path(guest.translate(records[0].entry_source))
        # A copy, not a link: Fedora keeps /home on another filesystem.
        self.assertFalse(source.samefile(published[0]))
        self.assertEqual(published[0].read_text(), source.read_text())
        self.assertEqual(published[0].stat().st_mode, source.stat().st_mode)
        backend.remove_entries(tuple(record.public for record in records))
        self.assertEqual(list(guest.applications.iterdir()), [])
        self.assertTrue(source.exists())

    def test_concurrent_entry_collision_is_neither_overwritten_nor_removed(self):
        guest, bridge, backend = self.fixture()
        path = guest.applications / "org.seeddesk.ShortcutAmber.desktop"
        atomic_file.write_text(path, "another exact entry\n")
        with self.assertRaises(subprocess.CalledProcessError):
            backend.prepare_entries()
        self.assertEqual(path.read_text(), "another exact entry\n")
        self.assertEqual(backend._entries, {})
        # An entry replaced after this fixture published it is not its own.
        path.unlink()
        entries = backend.prepare_entries()
        path.unlink()
        atomic_file.write_text(path, "another exact entry\n")
        with self.assertRaises(subprocess.CalledProcessError):
            backend.remove_entries(entries)
        self.assertEqual(path.read_text(), "another exact entry\n")
