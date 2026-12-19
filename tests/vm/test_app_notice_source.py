"""Verifies 1:1 parity between `scripts/app_notice_source.py` and `scripts/third_party_notices.py`:
for every app and in a fixture with every file kind, the source digest reads and changes on the
exact same files as the exported inventory.
"""

from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest import mock

from test_third_party_notices import NoticeFixture

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import app_notice_source as source  # noqa: E402
import atomic_file  # noqa: E402
import build_inputs  # noqa: E402
import checked_test_reuse as reuse  # noqa: E402
import third_party_notices as notices  # noqa: E402

# Every file opened and every directory listed while `_recording` holds a
# list. Python's audit events see each one whatever function makes it, so a
# reader that `compute` starts to use is seen without this test naming it.
_recording: list[tuple[str, str]] | None = None
_hooked = False


def _audit(event: str, arguments: tuple) -> None:
    found = _recording
    if found is None:
        return
    try:
        if event == "open":
            path, mode, flags = arguments
            if isinstance(path, int) or path is None:
                return
            writes = (any(letter in mode for letter in "wax+") if isinstance(mode, str)
                      else bool(flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT)))
            found.append(("write" if writes else "read", os.fsdecode(path)))
        elif event in ("os.scandir", "os.listdir"):
            path = arguments[0]
            if not isinstance(path, int):
                found.append(("list", os.fsdecode(path if path is not None else ".")))
    except Exception:  # noqa: BLE001 - an audit hook that raises would fail the operation it watches
        found.append(("unreadable", event))


@contextmanager
def recorded():
    global _recording, _hooked
    if not _hooked:
        sys.addaudithook(_audit)  # Hooks stay for the process; outside `recorded` this one returns at once.
        _hooked = True
    _recording = found = []
    try:
        yield found
    finally:
        _recording = None


def opened(function, *arguments) -> set[tuple[str, str]]:
    """What `function(*arguments)` opens and lists, after a first call has imported what it imports."""
    function(*arguments)
    with recorded() as found:
        function(*arguments)
    return set(found)


def apps(root: Path) -> list[Path]:
    """Every app of the checkout a build exports a notice inventory for: one with a lockfile of its own
    (`checked_test_reuse.notice_exports`)."""
    return sorted(directory for directory in (root / notices.APPS_DIRECTORY).iterdir()
                  if all((directory / name).is_file() for name in ("Cargo.toml", "seeddesk-app.toml", "Cargo.lock")))


def evidence(_cache, checksum: str, identity: tuple[str, str] | None) -> tuple[dict, dict]:
    """A locked archive's evidence made from its checksum alone. The inventory is a function of each archive's
    evidence, which is a function of its checksum; what this compares needs no archive, kept evidence or network."""
    name, version = identity or ("native", "0")
    manifest = {"name": name, "version": version, "license": "MIT", "authors": []}
    if name == notices.SQLITE_CRATE:
        manifest.update(_bundled_files={}, _bundled_version=None)
    return manifest, {"LICENSE": f"The licence in the archive {checksum}\n"}


class EveryAppTests(unittest.TestCase):

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.temporary = Path(temporary.name)
        self.enterContext(mock.patch.object(
            notices.NoticeCache, "_default", staticmethod(lambda root: self.temporary / "notices")))
        self.enterContext(mock.patch.object(notices.NoticeCache, "get", evidence))
        self.enterContext(mock.patch.object(notices, "crate_archive", side_effect=AssertionError("read an archive")))
        self.apps = apps(ROOT)
        self.assertGreater(len(self.apps), 1, "this checkout's apps were not found")

    def test_every_apps_inventory_is_the_one_its_export_writes(self):
        for app in self.apps:
            with self.subTest(app=app.name):
                output = self.temporary / "exports" / app.name
                with mock.patch.object(sys, "argv", ["third_party_notices.py", "export", "--root", str(ROOT),
                                                     "--app-directory", str(app), "--output", str(output)]):
                    notices.main()
                text, digest = source.app_inventory(ROOT, app)
                self.assertEqual(text.encode("utf-8"), (output / "inventory.json").read_bytes(),
                                 "the inventory differs from the one the export writes and a build compiles in")
                self.assertEqual(digest, source.app_source_digest(ROOT, app))

    def test_every_apps_source_is_read_from_exactly_the_files_its_inventory_is_read_from(self):
        cache = notices.NoticeCache(ROOT)
        for app in self.apps:
            with self.subTest(app=app.name):
                computed = opened(notices.read_app_inventory, ROOT, app, cache)
                digested = opened(source.app_source_digest, ROOT, app)
                self.assertIn(("read", os.fspath(app / "Cargo.lock")), computed, "no read was recorded")
                self.assertEqual({entry for entry in digested if entry[0] != "read" and entry[0] != "list"}, set(),
                                 "reading an app's source wrote something")
                self.assertEqual(sorted(digested - computed), [], "the source reads what the inventory does not")
                self.assertEqual(sorted(computed - digested), [], "the inventory reads what the source does not")


class NoticeSourceTests(NoticeFixture):
    """What an app's inventory is computed from, apart from the archives its lockfile pins:
    the digest a build that compiled the inventory in is compared by in another source, which
    holds no exported inventory and may be read-only."""

    def digest(self, app):
        return source.app_source_digest(self.root, app)

    def test_the_inventory_follows_from_its_source_and_the_pinned_archives_alone(self):
        app = self.fixture()
        text, digest = source.app_inventory(self.root, app)
        self.assertEqual(text, source.inventory_text(notices.read_app_inventory(self.root, app)))
        self.assertEqual(digest, self.digest(app))
        output = self.root / "recipient"
        with mock.patch.object(sys, "argv", ["third_party_notices.py", "export", "--root", str(self.root),
                                             "--app-directory", str(app), "--output", str(output)]):
            notices.main()
        self.assertEqual((output / "inventory.json").read_text(), text, "export writes exactly that inventory")

    def test_the_source_is_read_without_an_archive_a_cache_or_a_write(self):
        app = self.fixture()
        expected = self.digest(app)
        # No archive and no kept evidence anywhere: the archives are pinned by the lockfile.
        shutil.rmtree(self.root / "cache")
        shutil.rmtree(self.temporary / "notices")
        copy = self.temporary / "sealed"
        shutil.copytree(self.root, copy)
        for directory, _directories, files in os.walk(copy):
            for name in files:
                (Path(directory) / name).chmod(0o444)
            Path(directory).chmod(0o555)
        self.addCleanup(lambda: [Path(path).chmod(0o755) for path, _d, _f in os.walk(copy)])
        with mock.patch.object(notices, "crate_archive", side_effect=AssertionError("read an archive")), \
                mock.patch.object(notices.NoticeCache, "get", side_effect=AssertionError("read kept evidence")):
            self.assertEqual(source.app_source_digest(copy, copy / "apps/example"), expected)
        self.assertFalse((self.temporary / "notices").exists())

    def test_every_file_the_inventory_is_read_from_moves_the_source(self):
        app = self.fixture()
        seen = {self.digest(app)}
        changes = {
            "the app's own licence": lambda: atomic_file.write_text(app / "fonts/LICENSE", "Changed font notice"),
            "a new file of its material": lambda: atomic_file.write_text(app / "fonts/OFL.txt", "Another font notice"),
            "SeedDesk's evidence for a crate": lambda: (
                (self.root / "third-party/license-evidence/crates/example-1.0.0").mkdir(parents=True),
                atomic_file.write_text(self.root / "third-party/license-evidence/crates/example-1.0.0/NOTICE",
                                       "Supplemental upstream notice")),
            "the app's evidence for a crate": lambda: (
                (app / "third-party/license-evidence/crates/example-1.0.0").mkdir(parents=True),
                atomic_file.write_text(app / "third-party/license-evidence/crates/example-1.0.0/NOTICE",
                                       "The app's own upstream notice")),
            "the lockfile": lambda: atomic_file.write_text(app / "Cargo.lock", self.crate("other")),
        }
        for label, change in changes.items():
            with self.subTest(change=label):
                before = source.app_inventory(self.root, app)[0]
                change()
                text, digest = source.app_inventory(self.root, app)
                self.assertNotEqual(text, before, "the fixture's change does not reach the inventory")
                self.assertNotIn(digest, seen, "the inventory changed and its source did not")
                seen.add(digest)

    def test_the_same_app_in_another_checkout_has_the_same_source(self):
        app = self.fixture()
        other = self.temporary / "elsewhere/another-checkout"
        shutil.copytree(self.root, other)
        self.assertEqual(source.app_source_digest(other, other / "apps/example"), self.digest(app))
        self.assertEqual(source.app_inventory(other, other / "apps/example")[0],
                         source.app_inventory(self.root, app)[0])

    def test_material_changed_while_the_inventory_is_read_gives_no_answer(self):
        # The producer's check records the source its inventory was read from: one that changed meanwhile is
        # neither, and the build that compiled it in is not kept.
        app = self.fixture()
        read = notices.read_app_inventory

        def read_while_changing(root, directory, cache=None):
            inventory = read(root, directory, cache)
            atomic_file.write_text(app / "fonts/LICENSE", "Changed while the inventory was read")
            return inventory

        with mock.patch.object(notices, "read_app_inventory", side_effect=read_while_changing):
            with self.assertRaisesRegex(ValueError, "notice material of example changed while its inventory was read"):
                source.app_inventory(self.root, app)


class EveryChangeTests(NoticeFixture):
    """Tests bidirectional parity across every relevant and irrelevant file kind: modifying,
    deleting, or adding a file moves or fails `app_notice_source` if and only if it moves or fails
    `third_party_notices`.
    """

    def layout(self) -> Path:
        app = self.fixture()
        upstream = "Upstream evidence of a vendored file\n"
        files = {
            self.root / "Cargo.toml": '[package]\nname = "seeddesk"\nversion = "0.1.0"\n',
            self.root / "third-party/license-evidence/crates/example-1.0.0/NOTICE": "SeedDesk's upstream notice\n",
            self.root / "third-party/README.md": "SeedDesk's own third-party material\n",
            app / "third-party/license-evidence/crates/example-1.0.0/COPYRIGHT": "The app's upstream notice\n",
            app / "third-party/README.md": "Where the app's third-party material comes from\n",
            app / "third-party/vendored.c": "/* Copyright vendored fixture. */\nint code;\n",
            app / "third-party/upstream.txt": upstream,
            app / "third-party/license-evidence/sources.json":
                f'[{{"path": "third-party/upstream.txt", "sha256": "{notices.digest(upstream.encode())}", '
                '"url": "https://example.invalid/upstream"}]\n',
            app / "data/table.json": "{}\n",
            app / "icons/AUTHORS": "The icon's authors\n",
            app / "src/main.rs": "fn main() {}\n",
            app / "README.md": "The app\n",
        }
        for path, text in files.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(path, text)
        return app

    def outcome(self, app: Path) -> tuple[str | None, str | None]:
        try:
            inventory = source.inventory_text(notices.read_app_inventory(self.root, app))
        except Exception:  # noqa: BLE001 - which failure it is matters less than that both fail
            inventory = None
        try:
            digest = source.app_source_digest(self.root, app)
        except Exception:  # noqa: BLE001
            digest = None
        return inventory, digest

    def test_every_change_moves_the_source_exactly_when_it_moves_the_inventory(self):
        app = self.layout()
        before = self.outcome(app)
        self.assertNotIn(None, before)
        # The crate archives are the evidence the lockfile pins by checksum, never source.
        files = sorted(path for path in self.root.rglob("*")
                       if path.is_file() and not path.is_relative_to(self.root / "cache"))
        directories = sorted({self.root, *(path.parent for path in files)})
        moved, still = set(), set()

        def judge(label: str) -> None:
            inventory, digest = self.outcome(app)
            self.assertEqual(inventory is None, digest is None,
                             f"{label}: one of the inventory and its source could not be read")
            if inventory is not None:
                self.assertEqual(inventory != before[0], digest != before[1],
                                 f"{label}: the inventory {'moved' if inventory != before[0] else 'stayed'} "
                                 f"and its source {'moved' if digest != before[1] else 'stayed'}")
                (moved if inventory != before[0] else still).add(label)

        for path in files:
            relative = path.relative_to(self.root).as_posix()
            data, mode = path.read_bytes(), path.stat().st_mode
            with self.subTest(change=f"{relative} changed"):
                atomic_file.write_bytes(path, data + b"\nchanged\n")
                judge(f"{relative} changed")
            with self.subTest(change=f"{relative} removed"):
                path.unlink()
                judge(f"{relative} removed")
            atomic_file.write_bytes(path, data)
            path.chmod(mode)
        for directory in directories:
            added = directory / "NOTICE-added"
            relative = added.relative_to(self.root).as_posix()
            with self.subTest(change=f"{relative} added"):
                atomic_file.write_text(added, "A notice added beside the others\n")
                judge(f"{relative} added")
            added.unlink()
        self.assertEqual(self.outcome(app), before)
        # Both directions happened: neither answer holds by always moving or never moving.
        self.assertIn("apps/example/fonts/LICENSE changed", moved)
        self.assertIn("third-party/license-evidence/crates/example-1.0.0/NOTICE changed", moved)
        self.assertIn("apps/example/src/main.rs changed", still)
        self.assertIn("third-party/README.md changed", still)


class NoticeSourceReaderInputTests(unittest.TestCase):
    """A build that compiled an inventory in records what reads and digests the inventory's source as an input of
    its own, beside what computes the inventory: a source whose reader differs is never compared by its digest."""

    def setUp(self) -> None:
        import notice_inventory_fixture as fixture

        self.fixture = fixture
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.enterContext(fixture.removable(self.directory))
        self.producer = self.directory / "producer"
        self.producer.mkdir()
        atomic_file.write_text(self.producer / "Cargo.toml", "[workspace]\nmembers = []\n")
        (self.producer / "scripts").mkdir()
        atomic_file.write_text(self.producer / reuse.NOTICE_GENERATOR, "# This checkout's notice generator.\n")
        atomic_file.write_text(self.producer / reuse.NOTICE_SOURCE_READER, "# This checkout's source reader.\n")
        fixture.app(self.producer / "apps")

    def test_a_source_whose_reader_differs_is_named_by_it(self) -> None:
        inputs = self.fixture.compiled_inputs(self.producer, "apps/notes")
        reader = ["file", reuse.NOTICE_SOURCE_READER, reuse.file_digest(self.producer / reuse.NOTICE_SOURCE_READER)]
        self.assertIn(reader, inputs, "what reads the inventory's source was not recorded")
        same = self.directory / "same"
        shutil.copytree(self.producer, same, symlinks=True, ignore=shutil.ignore_patterns("target"))
        self.assertIsNone(reuse.matches(self.fixture.sealed_copy(same, self.directory / "sealed-same"), inputs))
        other = self.directory / "other-reader"
        shutil.copytree(self.producer, other, symlinks=True, ignore=shutil.ignore_patterns("target"))
        atomic_file.write_text(other / reuse.NOTICE_SOURCE_READER, "# Another source reader.\n")
        difference = reuse.matches(self.fixture.sealed_copy(other, self.directory / "sealed-other"), inputs)
        self.assertIsInstance(difference, build_inputs.ChangedInput)
        self.assertEqual(difference, f"{reuse.NOTICE_SOURCE_READER} differs")


if __name__ == "__main__":
    unittest.main()
