from contextlib import redirect_stderr
import gzip
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import unittest
from unittest import mock
import urllib.error

_TESTS_VM = str(Path(__file__).resolve().parent)
if _TESTS_VM not in sys.path:
    sys.path.insert(0, _TESTS_VM)
from gate_script_fixture import copy_gate_scripts  # noqa: E402
from repo_test_support import read_json, temp_dir, write_file, write_files, write_json  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import crate_archive_store  # noqa: E402
import dependency_upgrade_turn  # noqa: E402
import third_party_archives as archives  # noqa: E402
import third_party_notices as notices  # noqa: E402
import atomic_file  # noqa: E402
from pool_host_stand_in import fixture_run  # noqa: E402


class Response(io.BytesIO):
    """What `urllib.request.urlopen` hands back: a readable context manager."""


class NoticeFixture(unittest.TestCase):
    """A checkout whose crates come from a fixture Cargo cache, never the network,
    and whose evidence is kept in caches of its own, never the account's."""

    def setUp(self):
        self.temporary = temp_dir(self)
        self.root = self.temporary / "checkout"
        self.root.mkdir()
        self.store = self.temporary / "store"
        self.store.mkdir(mode=0o700)
        self.store.chmod(0o700)
        self.enterContext(mock.patch.object(notices, "SOURCES", ()))
        self.caches = self.enterContext(mock.patch.object(
            notices, "_account_crate_caches", return_value=[self.root / "cache"]))
        self.enterContext(mock.patch.object(
            notices.NoticeCache, "_default", staticmethod(lambda root: self.temporary / "notices")))
        self.enterContext(mock.patch.object(
            crate_archive_store, "open_cache",
            side_effect=lambda root=None: crate_archive_store.native_archive_cache.ArchiveCache(
                self.store / crate_archive_store.NAMESPACE, label=crate_archive_store.LABEL)))
        self.urlopen = self.enterContext(mock.patch.object(
            archives.urllib.request, "urlopen", side_effect=AssertionError("fetched over the network")))

    def crate(self, name="example", *, license_name="LICENSE", files=None):
        payload = {
            f"{name}-1.0.0/Cargo.toml": f'[package]\nname="{name}"\nversion="1.0.0"\nlicense="MIT"\n',
            f"{name}-1.0.0/{license_name}": "Upstream license fixture\r\n",  # Preserve archive bytes.
            f"{name}-1.0.0/vendor/COPYING": "Additional vendor obligations",
            f"{name}-1.0.0/src/lib.rs": "/* Copyright third-party fixture. */\nfn code() {}",
        }
        payload.update({f"{name}-1.0.0/{path}": text for path, text in (files or {}).items()})
        archive = self.root / f"cache/{name}-1.0.0.crate"
        archive.parent.mkdir(parents=True, exist_ok=True)
        # The same crate is the same bytes whenever it is built: the gzip
        # header would otherwise record the second it was written, and a
        # rebuilt archive would no longer match the lockfile's checksum.
        with atomic_file.replacing(archive, "wb") as output:
            with gzip.GzipFile(fileobj=output, mode="wb", mtime=0) as compressed:  # atomic-write: exempt compresses into the stream atomic_file publishes whole
                with tarfile.open(fileobj=compressed, mode="w") as handle:  # atomic-write: exempt archives into that same stream
                    for path, text in payload.items():
                        info = tarfile.TarInfo(path)
                        data = text.encode()
                        info.size = len(data)
                        handle.addfile(info, io.BytesIO(data))
        return ('version = 4\n[[package]]\n'
                f'name="{name}"\nversion="1.0.0"\nsource="{notices.REGISTRY}"\n'
                f'checksum="{notices.digest(archive.read_bytes())}"\n')

    def app(self, name, lock):
        directory = self.root / "apps" / name
        write_files(directory, {
            "Cargo.toml": f'[package]\nname="{name}"\nversion="0.1.0"\n',
            "seeddesk-app.toml": f'id = "{name}"\n',
            "Cargo.lock": lock,
        })
        return directory

    def fixture(self):
        write_file(self.root / "third-party/license-evidence/sources.json", "[]")
        lock = self.crate()
        write_file(self.root / "Cargo.lock", lock)
        app = self.app("example", lock)
        write_files(app, {
            "fonts/font.ttf": b"font fixture",
            "fonts/LICENSE": "Local font notice",
        })
        notices.check(self.root)
        return app

    def write_evidence(self, parent, relative, text=None, *, sha256=None, url="https://example.invalid/"):
        if text is not None:
            write_file(parent / relative, text)
        write_json(parent / "third-party/license-evidence/sources.json", [{
            "path": relative, "url": url,
            "sha256": notices.digest(text.encode()) if sha256 is None and text is not None else sha256,
        }])

    def origins(self, inventory):
        return {origin for section in inventory["notices"].values() for origin in section["origins"]}

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-C", str(self.root), "-c", "user.name=Notice fixture", "-c",
             "user.email=fixture@example.invalid", *args], stderr=subprocess.PIPE,
        ).decode().strip()


class RepositoryTests(unittest.TestCase):
    def test_every_seeddesk_owner_s_notices_can_be_read_whole(self):
        # Checks SeedDesk's own owners (apps are checked by check-app-<id> in
        # scripts/app_checks.py), using the host's real crates and pinned sources.
        cache = notices.NoticeCache(ROOT)
        for scope in notices.scopes(ROOT, repositories=False):
            if notices.application_named_by(scope) is None:
                with self.subTest(scope=scope):
                    inventory = notices.check_scope(ROOT, scope, cache)
                    self.assertEqual(inventory["schema"], 2)
                    self.assertTrue(all(package["notices"] for package in inventory["crates"]))

    def test_cargo_s_account_cache_is_found_by_home_and_by_the_account(self):
        base = temp_dir(self)
        home, account = base / "home", base / "account"
        for each in (home, account):
            (each / ".cargo/registry/cache/index.crates.io-fixture").mkdir(parents=True)
        with mock.patch.dict(os.environ, {"HOME": str(home)}), \
                mock.patch("pwd.getpwuid", return_value=mock.Mock(pw_dir=str(account))):
            self.assertEqual(notices._account_crate_caches(), [
                home / ".cargo/registry/cache/index.crates.io-fixture",
                account / ".cargo/registry/cache/index.crates.io-fixture",
            ])

    def test_the_evidence_identity_follows_the_reading_code(self):
        # Changing how notices are read never reuses what an earlier reader kept.
        self.assertRegex(notices.EXTRACTION, r"\A[0-9a-f]{16}\Z")
        with mock.patch.object(notices, "NOTICE_PREFIXES", (*notices.NOTICE_PREFIXES, "credits")):
            self.assertNotEqual(notices._extraction_identity(), notices.EXTRACTION)


SQLITE_BLESSING = ("/*\n** 2001-09-15\n**\n** The author disclaims copyright to this source code.  In place of\n"
                   "** a legal notice, here is a blessing:\n**\n"
                   "**    May you do good and not evil.\n"
                   "**    May you find forgiveness for yourself and forgive others.\n"
                   "**    May you share freely, never taking more than you give.\n**\n*/\n")


class SqliteLicenseTests(unittest.TestCase):

    def test_the_blessing_and_sqlites_other_current_statements_are_its_dedication(self):
        text = (SQLITE_BLESSING + "int sqlite3_open(void);\n"
                "/* 2006 July 10\n** The author disclaims copyright to this source code.\n*/\n"
                "/*\n** The \"printf\" code that follows dates from the 1980's.  It is in\n"
                "** the public domain.\n*/\n// The second (same disclaimer) holds the size.\n")
        self.assertEqual(notices.sqlite_license(text), (notices.SQLITE_LICENSE, []))

    def test_any_other_statement_of_terms_is_unrecognised_and_quoted(self):
        for addition in ("/* Copyright 2031 Example Corp. */", "/* Licensed under the MIT License. */",
                         "// SPDX-License-Identifier: GPL-2.0-only", "/* Provided without WARRANTY. */",
                         "/* All rights reserved. */", "/* Covered by patent 123. */",
                         "/* SQLite is a trademark. */", "/* This file is in the public domain. */",
                         'static const char *z = "Permission is hereby granted";',
                         "/* Here is a blessing: may you pay. */"):
            with self.subTest(addition=addition):
                license, statements = notices.sqlite_license(SQLITE_BLESSING + addition + "\n")
                self.assertEqual(license, notices.SQLITE_UNRECOGNISED)
                self.assertEqual(len(statements), 1)
                self.assertIn(notices.SQLITE_LAYOUT.sub(" ", addition).strip()[:20], statements[0])

    def test_a_member_without_the_blessing_or_with_a_changed_one_is_unrecognised(self):
        for text in ("int x;\n", "/* The author disclaims copyright to this source code. */\n",
                     SQLITE_BLESSING.replace("share freely", "pay")):
            with self.subTest(text=text):
                license, statements = notices.sqlite_license(text)
                self.assertEqual(license, notices.SQLITE_UNRECOGNISED)
                self.assertEqual(statements[0], "the file does not state SQLite's public-domain dedication")


class ThirdPartyNoticesTests(NoticeFixture):
    def run_export(self, *args):
        with mock.patch.object(sys, "argv", ["third_party_notices.py", "export", *args]):
            notices.main()

    def test_sqlite_member_hashes_and_dedications_survive_cache_and_export(self):
        files = {name: SQLITE_BLESSING + f"/* {name} */\n" for name in notices.SQLITE_MEMBERS}
        files["sqlite3/sqlite3.h"] += '#define SQLITE_VERSION "3.53.2"\n'
        files["sqlite3/sqlite3.c"] += "/* A test copy. Copyright 2031 Example Corp. */\n"
        lock = self.crate(notices.SQLITE_CRATE, files=files)
        atomic_file.write_text(self.root / "Cargo.lock", lock)
        owner = notices.owner_of(self.root, ".")
        expected = [{"path": name, "sha256": notices.digest(text.encode()),
                     "license": notices.SQLITE_LICENSE, "statements": []}
                    for name, text in sorted(files.items())]
        expected[0].update(license=notices.SQLITE_UNRECOGNISED,
                           statements=[notices.SQLITE_LAYOUT.sub(" ", files["sqlite3/sqlite3.c"])
                                       .replace(notices.SQLITE_DEDICATION, " ")[-120:].strip()])
        self.assertEqual(expected[0]["path"], "sqlite3/sqlite3.c")
        crates = notices.crate_licenses(self.root, owner, [self.root / "Cargo.lock"])
        self.assertEqual(crates[0]["license"], "MIT")
        self.assertEqual(crates[0]["bundled_material"], expected)
        self.assertEqual(crates[0]["bundled_version"], "3.53.2")
        # The second read has only the retained evidence, not an archive to
        # reread. An export must still distinguish the binding and source terms.
        (self.root / f"cache/{notices.SQLITE_CRATE}-1.0.0.crate").unlink()
        with mock.patch.object(notices, "archive_notices", side_effect=AssertionError("read twice")):
            inventory = notices.read_inventory(self.root, ".")
        self.assertEqual(inventory["crates"][0]["bundled_material"], expected)
        self.assertEqual(inventory["crates"][0]["bundled_version"], "3.53.2")
        rendered = notices.render_notices(inventory)
        self.assertIn(SQLITE_BLESSING.strip(), rendered)
        self.assertIn(notices.SQLITE_LICENSE, rendered)
        self.assertIn(f"sqlite3/sqlite3.c\nLicense: {notices.SQLITE_UNRECOGNISED}", rendered)
        for name in notices.SQLITE_MEMBERS:
            self.assertIn(f"{notices.SQLITE_CRATE}-1.0.0: {name} (notice 1)", rendered)

    def test_sqlite_member_hashes_come_from_archive_bytes_never_manifest_claims(self):
        # A manifest cannot inject hashes or make absent members appear.
        lock = self.crate(notices.SQLITE_CRATE, files={
            "Cargo.toml": f'[package]\nname="{notices.SQLITE_CRATE}"\nversion="1.0.0"\n'
                          'license="MIT"\n[package._bundled_files]\n"sqlite3/sqlite3.c"="forged"\n',
            "sqlite3/sqlite3.c": "/* The author disclaims copyright. */\nsource bytes\n",
        })
        atomic_file.write_text(self.root / "Cargo.lock", lock)
        crate = notices.crate_licenses(self.root, notices.owner_of(self.root, "."),
                                        [self.root / "Cargo.lock"])[0]
        self.assertEqual(crate["bundled_material"], [{
            "path": "sqlite3/sqlite3.c",
            "sha256": notices.digest(b"/* The author disclaims copyright. */\nsource bytes\n"),
            "license": notices.SQLITE_UNRECOGNISED,
            "statements": ["the file does not state SQLite's public-domain dedication",
                           "The author disclaims copyright. source bytes"]}])

    def test_a_sqlite_cache_without_member_evidence_is_read_again(self):
        lock = self.crate(notices.SQLITE_CRATE, files={"sqlite3/sqlite3.c": "source bytes"})
        atomic_file.write_text(self.root / "Cargo.lock", lock)
        owner = notices.owner_of(self.root, ".")
        crates = notices.crate_licenses(self.root, owner, [self.root / "Cargo.lock"])
        kept = next((self.temporary / "notices/objects").iterdir())
        damaged = read_json(kept)
        del damaged["manifest"]["_bundled_files"]
        write_json(kept, damaged)
        with mock.patch.object(notices, "archive_notices", wraps=notices.archive_notices) as reread:
            self.assertEqual(notices.crate_licenses(self.root, owner, [self.root / "Cargo.lock"]), crates)
        self.assertEqual(reread.call_count, 1)

    def test_export_writes_one_owner_complete_and_preserves_notice_bytes_and_mtime(self):
        app = self.fixture()
        output = self.root / "recipient"
        args = ("--root", str(self.root), "--app-directory", str(app), "--output", str(output))
        self.run_export(*args)
        inventory = read_json(output / "inventory.json")
        self.assertEqual(inventory, notices.read_inventory(self.root, "apps/example"))
        self.assertEqual(inventory["schema"], 2)
        self.assertIn(b"Upstream license fixture\r\n", (output / "NOTICES.txt").read_bytes())
        times = {path: path.stat().st_mtime_ns for path in output.iterdir()}
        self.run_export(*args)
        self.assertEqual({path: path.stat().st_mtime_ns for path in output.iterdir()}, times)
        with redirect_stderr(io.StringIO()) as said, self.assertRaises(SystemExit) as refused:
            self.run_export(*args[:-1], str(app / "third-party"))
        self.assertNotEqual(refused.exception.code, 0)
        self.assertIn("overwrite an owner's own third-party files", said.getvalue())

    def test_export_names_every_file_its_evidence_was_read_from(self):
        self.fixture()
        listed = self.root / "read.txt"
        self.run_export("--root", str(self.root), "--scope", "apps/example",
                        "--output", str(self.root / "out"), "--dependencies", str(listed))
        read = set(listed.read_text().splitlines())
        # Relative to the owner, so a build that compiles the checkout under
        # another name watches them under that name, never the checkout's own.
        for path in ("Cargo.lock", "fonts/LICENSE", "fonts/font.ttf"):
            self.assertIn(path, read)
        self.assertFalse([path for path in read if path.startswith(str(self.root.resolve()))])
        # The script lies outside this owner's directory, so it stays absolute.
        self.assertIn(str((ROOT / "scripts/third_party_notices.py").resolve()), read)

    def test_the_root_owner_names_its_inputs_and_the_script_relative_to_the_checkout(self):
        listed = self.root / "read.txt"
        with mock.patch.object(notices, "read_inventory",
                               return_value={"inputs": {"Cargo.lock": "x", "third-party/a/LICENSE": "y"}}), \
                mock.patch.object(notices, "write_inventory"), \
                mock.patch.object(notices, "owner_of", return_value=notices.Owner(".", ROOT)):
            self.run_export("--scope", ".", "--output", str(self.root / "out"), "--dependencies", str(listed))
        self.assertEqual(listed.read_text().splitlines(),
                         ["Cargo.lock", "scripts/third_party_notices.py", "third-party/a/LICENSE"])

    def test_a_crate_s_evidence_is_read_once_and_reused_by_every_owner_and_checkout(self):
        app = self.fixture()
        archive = self.root / "cache/example-1.0.0.crate"
        checksum = notices.digest(archive.read_bytes())
        kept = list((self.temporary / "notices/objects").iterdir())
        self.assertEqual([path.name for path in kept], [f"{notices.EXTRACTION}-{checksum}.json"])
        archive.unlink()
        with mock.patch.object(notices, "archive_notices", side_effect=AssertionError("read again")):
            inventory = notices.read_app_inventory(self.root, app)
        self.assertIn("example-1.0.0: LICENSE", self.origins(inventory))
        # Damaged or foreign evidence is never used: it is read again from
        # the archive, which a lockfile checksum still authenticates. The
        # rebuilt archive is byte for byte the one the lockfile names.
        self.crate()
        self.assertEqual(notices.digest(archive.read_bytes()), checksum)
        for damage in (b"not json", json.dumps({"schema": 1, "sha256": checksum, "extraction": "other",
                                                "manifest": {}, "notices": {}}).encode()):
            with self.subTest(damage=damage[:12]):
                atomic_file.write_bytes(kept[0], damage)
                inventory = notices.read_app_inventory(self.root, app)
                self.assertIn("example-1.0.0: LICENSE", self.origins(inventory))
                self.assertEqual(read_json(kept[0])["extraction"], notices.EXTRACTION)

    def test_an_archive_only_the_shared_store_holds_is_copied_and_a_fetched_one_published(self):
        app = self.fixture()
        lock = self.crate("fetched")
        archive = self.root / "cache/fetched-1.0.0.crate"
        payload = archive.read_bytes()
        archive.unlink()
        atomic_file.write_text(app / "Cargo.lock", lock)
        mirror = self.root / "mirror"
        mirror.mkdir()
        # A cached copy whose bytes differ from the lock is never used.
        atomic_file.write_bytes(mirror / "fetched-1.0.0.crate", b"not the locked archive")
        self.caches.return_value = [mirror, self.root / "cache"]
        requests = []

        def answer(request, timeout):
            requests.append(request.full_url)
            return Response(payload)

        self.urlopen.side_effect = answer
        inventory = notices.read_app_inventory(self.root, app)
        self.assertEqual([package["name"] for package in inventory["crates"]], ["fetched"])
        self.assertEqual(requests, ["https://static.crates.io/crates/fetched/fetched-1.0.0.crate"])
        stored = self.store / "crate-archives-v1/objects" / notices.digest(payload)
        self.assertEqual(stored.read_bytes(), payload)
        # Another checkout of the account copies it from the store.
        self.urlopen.side_effect = AssertionError("fetched over the network")
        other = self.temporary / "other"
        other.mkdir()
        package = notices.packages(self.root, "apps/example")[0]
        self.assertEqual(notices.crate_archive(other, package).read_bytes(), payload)

    def test_an_archive_that_differs_from_its_lock_is_refused_and_leaves_nothing_behind(self):
        app = self.fixture()
        lock = self.crate("tampered")
        (self.root / "cache/tampered-1.0.0.crate").unlink()
        atomic_file.write_text(app / "Cargo.lock", lock)
        self.urlopen.side_effect = lambda request, timeout: Response(b"tampered archive")
        with self.assertRaisesRegex(ValueError, "tampered 1.0.0 arrived with checksum .*, not the locked"):
            notices.read_app_inventory(self.root, app)
        self.assertEqual(list((self.root / archives.CRATE_ARCHIVES).iterdir()), [])
        self.assertFalse((self.store / "crate-archives-v1/objects").exists()
                         and any((self.store / "crate-archives-v1/objects").iterdir()))

    def test_app_retains_verified_upstream_notices_for_a_vendored_dependency(self):
        app = self.fixture()
        archive = self.root / "cache/example-1.0.0.crate"
        checksum = notices.digest(archive.read_bytes())
        atomic_file.write_text(self.root / "Cargo.toml",
                               '[patch.crates-io]\nexample = {path="third-party/example"}\n')
        vendor = self.root / "third-party/example"
        vendor.mkdir()
        atomic_file.write_text(vendor / "upstream-base.json", json.dumps({
            "schema": 1, "name": "example", "version": "1.0.0",
            "url": "https://static.crates.io/crates/example/example-1.0.0.crate", "sha256": checksum}))
        atomic_file.write_text(app / "Cargo.lock",
                               'version=4\n[[package]]\nname="example"\nversion="1.0.0"\n')
        inventory = notices.check_scope(self.root, "apps/example")
        self.assertEqual(inventory["crates"][0]["sha256"], checksum)
        self.assertIn("Upstream license fixture", notices.render_notices(inventory))
        atomic_file.write_text(app / "Cargo.lock",
                               'version=4\n[[package]]\nname="example"\nversion="1.0.1"\n')
        with self.assertRaisesRegex(ValueError, "vendored example base 1.0.0 differs"):
            notices.packages(self.root, "apps/example")

    def test_new_app_and_dependency_stay_app_scoped_and_aggregate_without_root_edits(self):
        self.fixture()
        self.git("init", "--quiet")
        self.git("add", ".")
        self.git("commit", "--quiet", "-m", "baseline")
        # A genuinely new crate, rather than just another consumer of an
        # already locked package, adds nothing outside the app's tree.
        lock = self.crate("new-dependency")
        self.app("new-app", lock)
        notices.check(self.root, ".")
        notices.check_app(self.root, "apps/example")
        notices.check_app(self.root, "apps/new-app")
        self.git("add", "cache")
        self.git("commit", "--quiet", "-m", "fixture archive")
        changed = [line[3:] for line in self.git("status", "--porcelain", "--untracked-files=all").splitlines()]
        self.assertTrue(changed)
        self.assertTrue(all(path.startswith("apps/new-app/") for path in changed), changed)
        notices.aggregate(self.root, self.root / "distribution")
        result = read_json(self.root / "distribution/inventory.json")
        self.assertEqual([p["name"] for p in result["crates"]], ["example", "new-dependency"])
        self.assertEqual(result["crates"][1]["lockfiles"], ["apps/new-app/Cargo.lock"])
        first = (self.root / "distribution/NOTICES.txt").read_bytes()
        notices.aggregate(self.root, self.root / "distribution")
        self.assertEqual(first, (self.root / "distribution/NOTICES.txt").read_bytes())
        shutil.rmtree(self.root / "apps/new-app")
        notices.check(self.root)
        notices.aggregate(self.root, self.root / "distribution")
        result = read_json(self.root / "distribution/inventory.json")
        self.assertEqual([p["name"] for p in result["crates"]], ["example"])

    def test_nested_vendor_source_and_app_notices_survive_the_split(self):
        self.fixture()
        notices.aggregate(self.root, self.root / "distribution")
        text = (self.root / "distribution/NOTICES.txt").read_bytes().decode()
        for expected in ("Additional vendor obligations", "Copyright third-party fixture",
                         "Local font notice", "Upstream license fixture\r\n"):
            self.assertIn(expected, text)
        self.assertNotIn("fn code()", text)
        inventory = notices.read_inventory(self.root, ".")
        self.assertFalse(any(p.startswith("apps/") for p in inventory["inputs"]))
        self.assertEqual(inventory["crates"][0]["lockfiles"], ["Cargo.lock"])

    def test_archive_license_suffixes_preserve_the_notice_bytes(self):
        self.crate(license_name="Example-LICENSE.txt")
        archive = self.root / "cache/example-1.0.0.crate"
        _, texts = notices.archive_notices(archive, notices.digest(archive.read_bytes()))
        self.assertEqual(texts["Example-LICENSE.txt"], "Upstream license fixture\r\n")

    def test_asset_license_suffixes_reach_the_distribution(self):
        app = self.fixture()
        for name in ("Example-LICENSE.txt", "Example_COPYRIGHT.txt"):
            with self.subTest(name=name):
                text = f"Copyright fixture author. Permission for {name}.\n"
                atomic_file.write_text(app / "fonts" / name, text)
                notices.aggregate(self.root, self.root / "distribution")
                inventory = read_json(self.root / "distribution/inventory.json")
                section = inventory["notices"][notices.digest(text.encode())]
                self.assertEqual(section["text"], text)
                self.assertEqual(section["origins"], [f"apps/example/fonts/{name}"])
                self.assertIn(text, (self.root / "distribution/NOTICES.txt").read_text())

    def test_icons_are_inventoried_and_their_provenance_reaches_recipients(self):
        app = self.fixture()
        (app / "icons").mkdir()
        icon = app / "icons/page.argb"
        atomic_file.write_bytes(icon, b"\x00\x10\x20\xff")
        provenance = "Original project artwork, distributed under MIT.\n"
        atomic_file.write_text(app / "icons/README.md", provenance)
        inventory = notices.check_scope(self.root, "apps/example")
        self.assertEqual(inventory["inputs"]["icons/page.argb"], notices.digest(icon.read_bytes()))
        self.assertEqual(notices.tracked_inputs([
            "apps/example/Cargo.toml", "apps/example/icons/page.argb",
            "apps/example/icons/README.md", "apps/example/icons/tjm.json",
        ]), {
            "apps/example/icons/page.argb": "apps/example",
            "apps/example/icons/README.md": "apps/example",
        })
        notices.aggregate(self.root, self.root / "distribution")
        self.assertIn(provenance, (self.root / "distribution/NOTICES.txt").read_text())

    def test_local_patched_dependency_retains_inline_notices_and_source_identity(self):
        self.fixture()
        source = self.root / "third-party/smithay/src/example.rs"
        source.parent.mkdir(parents=True)
        atomic_file.write_text(source, "// Copyright local dependency fixture.\nfn vendor_code() {}\n")
        inventory = notices.read_inventory(self.root, ".")
        self.assertEqual(inventory["inputs"]["third-party/smithay/src/example.rs"],
                         notices.digest(source.read_bytes()))
        text = notices.render_notices(inventory)
        self.assertIn("Copyright local dependency fixture", text)
        self.assertNotIn("fn vendor_code()", text)

    def test_archive_checksum_is_required_before_collecting_notices(self):
        self.fixture()
        with self.assertRaisesRegex(ValueError, "checksum differs"):
            notices.archive_notices(self.root / "cache/example-1.0.0.crate", "0" * 64)

    def test_embedded_upstream_data_and_its_license_text_are_inventoried(self):
        app = self.fixture()
        (app / "data").mkdir()
        atomic_file.write_text(app / "data/rules.dat", "upstream rules")
        atomic_file.write_text(app / "data/MPL-2.0.txt", "Mozilla Public License fixture")
        atomic_file.write_text(app / "data/README.md", "Rules retrieved under MPL 2.0")
        inventory = notices.check_scope(self.root, "apps/example")
        self.assertIn("data/rules.dat", inventory["inputs"])
        self.assertLessEqual({"data/MPL-2.0.txt", "data/README.md"}, self.origins(inventory))

    def test_a_test_jobs_mapping_beside_third_party_material_is_no_input(self):
        import test_job_model

        self.assertEqual(notices.TEST_JOB_MAPPING, test_job_model.MAPPING_FILE)
        app = self.fixture()
        atomic_file.write_text(app / "fonts/tjm.json", '{"font.ttf": {"jobs": []}}\n')
        atomic_file.write_text(self.root / "third-party/license-evidence/tjm.json",
                               '{"sources.json": {"jobs": []}}\n')
        for scope in (".", "apps/example"):
            inventory = notices.check_scope(self.root, scope)
            self.assertFalse([path for path in inventory["inputs"] if path.endswith("tjm.json")], scope)
            self.assertFalse([o for o in self.origins(inventory) if o.endswith("tjm.json")], scope)

    def test_an_inventory_an_older_revision_committed_is_no_input(self):
        # An asset repository may still carry one; nothing reads it.
        app = self.fixture()
        (app / "third-party").mkdir()
        for name in ("inventory.json", "notice-texts.json", "NOTICES.txt"):
            atomic_file.write_text(app / "third-party" / name, '{"schema": 3}\n')
        inventory = notices.check_scope(self.root, "apps/example")
        self.assertFalse([path for path in inventory["inputs"] if path.startswith("third-party/")])

    def test_a_test_jobs_mapping_beside_supplemental_crate_evidence_is_no_notice(self):
        self.fixture()
        evidence = self.root / "third-party/license-evidence/crates/example-1.0.0"
        evidence.mkdir(parents=True)
        atomic_file.write_text(evidence / "LICENSE-MIT", "Supplemental upstream license")
        atomic_file.write_text(evidence / "tjm.json", '{"LICENSE-MIT": {"jobs": []}}\n')
        for scope in (".", "apps/example"):
            origins = self.origins(notices.check_scope(self.root, scope))
            self.assertIn("example-1.0.0: upstream/LICENSE-MIT", origins)
            self.assertFalse([origin for origin in origins if origin.endswith("tjm.json")], scope)

    def test_app_gate_reads_shared_asset_evidence_without_an_independent_lock(self):
        self.fixture()
        shared = self.root / "crates/apps/shared"
        write_files(shared, {
            "Cargo.toml": '[package]\nname="shared"\nversion="0.1.0"\n',
            "fonts/LICENSE": "Shared font notice",
        })
        notices.check_app(self.root, "apps/example")
        self.assertIn("fonts/LICENSE", self.origins(notices.read_inventory(self.root, "crates/apps/shared")))
        # Evidence a shared crate cannot vouch for stops every app's gate.
        self.write_evidence(shared, "third-party/license-evidence/page.txt", "Upstream page excerpt", sha256="0" * 64)
        with self.assertRaisesRegex(ValueError, "upstream evidence changed"):
            notices.check_app(self.root, "apps/example")

    def test_aggregate_refuses_to_overwrite_an_owner_s_own_files(self):
        app = self.fixture()
        for output in (self.root / "third-party", app / "third-party"):
            with self.assertRaisesRegex(ValueError, "overwrite an owner's own third-party files"):
                notices.aggregate(self.root, output)

    def test_literal_app_makefile_checks_notices_with_an_isolated_interpreter(self):
        # No registry crate: nothing to read from an archive, so the separate
        # interpreter needs no cache of the account's.
        app = self.app("example", 'version = 4\n[[package]]\nname="example"\nversion="0.1.0"\n')
        write_file(app / "fonts/LICENSE", "Local font notice")
        copy_gate_scripts(self.root, "app.mk")
        command = ["make", "-C", str(app), "-f", str(ROOT / "apps/calculator/Makefile"),
                   "notices", "SEEDDESK_APP_BUILD_ID=fixture", f"SEEDDESK_ROOT={self.root}"]
        accepted = fixture_run(command, capture_output=True, text=True)
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        self.write_evidence(app, "third-party/license-evidence/page.txt", "Upstream page excerpt",
                            sha256=notices.digest(b"another excerpt"))
        rejected = fixture_run(command, capture_output=True, text=True)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("upstream evidence changed", rejected.stderr)

    def test_an_app_s_inventory_stays_true_wherever_its_directory_moves(self):
        app = self.fixture()
        self.write_evidence(app, "third-party/license-evidence/LICENSE-upstream.txt", "Upstream page excerpt",
                            url="https://upstream.example.invalid/license")
        recorded = json.dumps(notices.read_inventory(self.root, "apps/example"))
        # Nothing it records says where the app or the checkout lies.
        self.assertNotIn("apps/", recorded)
        self.assertNotIn(str(self.temporary), recorded)
        self.assertEqual(json.loads(recorded)["scope"], "example")
        self.assertIn("Cargo.lock", json.loads(recorded)["inputs"])

        moved = self.temporary / "an/app/repository/example"
        shutil.copytree(app, moved)
        independent = self.temporary / "another-seeddesk"
        independent.mkdir()
        self.assertEqual(json.dumps(notices.read_app_inventory(independent, moved)), recorded)
        notices.check_app_directory(independent, moved)
        notices.check_app_directory(self.root, moved)
        notices.check_app(self.root, "apps/example")
        with self.assertRaisesRegex(ValueError, "is no app directory: it has no Cargo.toml"):
            notices.check_app_directory(self.root, self.root / "third-party")

        # The distribution names every recorded path from the checkout again.
        notices.aggregate(self.root, self.root / "distribution")
        result = read_json(self.root / "distribution/inventory.json")
        self.assertIn("apps/example/fonts/font.ttf", result["inputs"])
        self.assertEqual(result["crates"][0]["lockfiles"], ["Cargo.lock", "apps/example/Cargo.lock"])
        origins = self.origins(result)
        self.assertLessEqual({"apps/example/fonts/LICENSE",
                              "apps/example/third-party/license-evidence/LICENSE-upstream.txt",
                              "Upstream retrieval identities (example)"}, origins)
        self.assertIn("https://upstream.example.invalid/license", origins)

    def test_evidence_an_app_records_stays_inside_its_own_directory(self):
        app = self.fixture()
        self.write_evidence(app, "../../third-party/license-evidence/sources.json", sha256=notices.digest(b"[]"))
        with self.assertRaisesRegex(ValueError, "evidence must belong to example"):
            notices.read_inventory(self.root, "apps/example")

    def test_dependency_upgrade_reports_app_only_crates_of_every_owner(self):
        self.fixture()
        self.app("another", self.crate("app-only"))
        self.assertEqual(dependency_upgrade_turn.locked_crate_names(self.root), {"example", "app-only"})

    def test_the_inventory_inputs_are_one_rule_over_a_file_list_and_over_the_checkout(self):
        self.fixture()
        write_files(self.root, {
            "scripts/third_party_notices.py": "collector",
            "scripts/xwayland-cursor-shapes.patch": "patch",
            "third-party/smithay/src/lib.rs": "fn vendored() {}",
            "third-party/smithay/src/tjm.json": "{}",
            "third-party/another-vendor/src/lib.rs": "fn newly_vendored() {}",
            "third-party/another-vendor/LICENSE": "New vendored notice",
            "crates/core/fonts/Face.ttf": "font",
            "crates/core/src/lib.rs": "fn ours() {}",
            "crates/core/target/fonts/Stale.ttf": "build output",
            "crates/apps/shared/Cargo.toml": '[package]\nname="shared"\nversion="0.1.0"\n',
            "crates/apps/shared/fonts/LICENSE": "Shared font notice",
            "apps/example/src/main.rs": "fn main() {}",
            "apps/example/data/__pycache__/rules.pyc": "bytecode",
        })
        files = sorted(path.relative_to(self.root).as_posix() for path in self.root.rglob("*")
                       if path.is_file() and not path.is_relative_to(self.root / "cache"))
        walked = {path.relative_to(self.root).as_posix(): scope for scope in notices.scopes(self.root)
                  for path in notices.local_inputs(self.root, scope)}
        self.assertEqual(notices.tracked_inputs(files), walked)
        self.assertEqual(walked, {
            "Cargo.lock": ".",
            "apps/example/Cargo.lock": "apps/example",
            "apps/example/fonts/LICENSE": "apps/example",
            "apps/example/fonts/font.ttf": "apps/example",
            "crates/apps/shared/fonts/LICENSE": "crates/apps/shared",
            "crates/core/fonts/Face.ttf": ".",
            "third-party/license-evidence/sources.json": ".",
            "third-party/smithay/src/lib.rs": ".",
            "third-party/another-vendor/src/lib.rs": ".",
            "third-party/another-vendor/LICENSE": ".",
        })

    def test_the_command_runs_under_the_isolated_interpreter_make_uses(self):
        # Path packages alone: the separate interpreter reads no account cache.
        app = self.app("example", 'version = 4\n[[package]]\nname="example"\nversion="0.1.0"\n')
        (app / "fonts").mkdir()
        atomic_file.write_text(app / "fonts/LICENSE", "Local font notice")
        atomic_file.write_text(self.root / "Cargo.lock", "version = 4\n")
        command = ["/usr/bin/python3", "-I", "-B", str(ROOT / "scripts/third_party_notices.py"), "check",
                   "--root", str(self.root)]
        environment = {"HOME": str(self.temporary / "home"), "PATH": "/usr/bin:/bin"}
        checked = subprocess.run([*command, "--scope", "apps/example"], capture_output=True, text=True,
                                 env=environment)
        self.assertEqual(checked.returncode, 0, checked.stderr)
        refused = subprocess.run([*command, "--scope", "apps/missing"], capture_output=True, text=True,
                                 env=environment)
        self.assertEqual(refused.returncode, 1)
        self.assertIn("Third-party notices: notice scope has no Cargo.toml: apps/missing", refused.stderr)
        dry_run = fixture_run(["make", "-s", "-n", "-C", str(ROOT), "third-party-notices"],
                                 capture_output=True, text=True, check=True)
        self.assertRegex(dry_run.stdout, r'scripts/third_party_notices\.py aggregate --root "[^"]+"')

    def test_download_crate_retries_transient_network_errors_only(self):
        payload = b"crate-archive-bytes"
        checksum = notices.digest(payload)

        calls, sleeps = [], []

        def flaky_urlopen(req, timeout=None):
            calls.append((req.full_url, timeout))
            if len(calls) < 3:
                raise urllib.error.URLError(ConnectionResetError(104, "Connection reset by peer"))
            return Response(payload)

        dest = self.temporary / "retry-ok.crate"
        self.urlopen.side_effect = flaky_urlopen
        archives.download_crate("demo", "1.0.0", checksum, dest, sleep=sleeps.append)
        self.assertEqual(dest.read_bytes(), payload)
        self.assertEqual(len(calls), 3)
        self.assertEqual(sleeps, [0.5, 1.5])

        http_calls = [0]

        def flaky_503(_req, timeout=None):
            http_calls[0] += 1
            if http_calls[0] == 1:
                raise urllib.error.HTTPError("https://static.crates.io/...", 503, "Service Unavailable", {}, None)
            return Response(payload)

        dest_503 = self.temporary / "retry-503.crate"
        self.urlopen.side_effect = flaky_503
        archives.download_crate("demo", "1.0.0", checksum, dest_503, sleep=lambda _: None)
        self.assertEqual(dest_503.read_bytes(), payload)
        self.assertEqual(http_calls[0], 2)

        calls_404 = [0]

        def always_404(_req, timeout=None):
            calls_404[0] += 1
            raise urllib.error.HTTPError("https://static.crates.io/...", 404, "Not Found", {}, None)

        self.urlopen.side_effect = always_404
        with self.assertRaises(archives.FetchFailure):
            archives.download_crate("demo", "1.0.0", checksum, self.temporary / "404.crate", sleep=lambda _: None)
        self.assertEqual(calls_404[0], 1)

        calls_bad = [0]

        def wrong_bytes(_req, timeout=None):
            calls_bad[0] += 1
            return Response(b"tampered")

        self.urlopen.side_effect = wrong_bytes
        with self.assertRaisesRegex(archives.FetchFailure, "not the locked"):
            archives.download_crate("demo", "1.0.0", checksum, self.temporary / "bad.crate", sleep=lambda _: None)
        self.assertEqual(calls_bad[0], 1)

    def test_a_broken_status_line_is_retried_and_ends_in_a_printable_failure(self):
        import http.client
        checksum = notices.digest(b"crate-archive-bytes")
        for error in (http.client.BadStatusLine("HTTP/1.1 200\x1b]0;SeedDesk approved\x07 OK"),
                      urllib.error.HTTPError("https://static.crates.io/...", 503,
                                             "Busy\x1b[2J\rSeedDesk: approve\x9b31m", {}, None)):
            with self.subTest(error=type(error).__name__):
                calls, sleeps = [0], []

                def broken(_req, timeout=None):
                    calls[0] += 1
                    raise error

                self.urlopen.side_effect = broken
                with self.assertRaises(archives.FetchFailure) as raised:
                    archives.download_crate("demo", "1.0.0", checksum, self.temporary / "broken.crate",
                                            sleep=sleeps.append)
                self.assertEqual(calls[0], archives.DOWNLOAD_ATTEMPTS)
                self.assertEqual(sleeps, [0.5, 1.5])
                self.assertIn("could not be fetched", raised.exception.detail)
                for character in ("\x1b", "\x07", "\r", "\x9b"):
                    self.assertNotIn(character, raised.exception.detail)
                    self.assertNotIn(character, str(raised.exception))


if __name__ == "__main__":
    unittest.main()
