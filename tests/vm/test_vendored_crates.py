#!/usr/bin/env python3

from __future__ import annotations

import hashlib
from contextlib import redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
import vendored_crates  # noqa: E402
from vendored_crates import UpstreamFile  # noqa: E402


def crate_archive(name: str, version: str, files: dict[str, bytes], *, executable=(), extra=()) -> bytes:

    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w:gz") as archive:  # atomic-write: exempt in-memory fixture archive
        for path, data in sorted(files.items()):
            member = tarfile.TarInfo(f"{name}-{version}/{path}")
            member.size = len(data)
            member.mode = 0o755 if path in executable else 0o644
            archive.addfile(member, io.BytesIO(data))
        for member in extra:
            archive.addfile(member, io.BytesIO(b""))
    return raw.getvalue()


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def record(version: str, sha256: str, /, **changes) -> str:

    document = {"schema": 1, "name": "example", "version": version,
                "url": f"https://static.crates.io/crates/example/example-{version}.crate", "sha256": sha256}
    document.update(changes)
    return json.dumps({key: value for key, value in document.items() if value is not None}, indent=2) + "\n"


def base_files(version: str = "1.0.0") -> dict[str, bytes]:
    return {
        "Cargo.toml": f'[package]\nname = "example"\nversion = "{version}"\n'.encode(),
        "src/lib.rs": b"fn a() {}\nfn b() {}\n\nfn between() {}\n\nfn c() {}\n",
        "src/old.rs": b"// removed upstream later\n",
        "src/dropped.rs": b"// SeedDesk does without this\n",
        "CHANGELOG.md": b"history\n",
        "build.sh": b"#!/bin/sh\n",
    }


def mapping(entries: dict[str, list[str]]) -> UpstreamFile:
    return UpstreamFile((json.dumps({name: {"jobs": jobs} for name, jobs in entries.items()},
                                    indent=2, sort_keys=True) + "\n").encode())


def seeddesk_tree(base_sha: str) -> dict[str, UpstreamFile]:

    tree = {path: UpstreamFile(data, path == "build.sh") for path, data in base_files().items()}
    tree["src/lib.rs"] = UpstreamFile(b"fn a() {}\nfn b() { loud() }\n\nfn between() {}\n\nfn c() {}\n")
    tree["src/seeddesk.rs"] = UpstreamFile(b"// SeedDesk's own\n")
    del tree["src/dropped.rs"]
    del tree["CHANGELOG.md"]
    tree["upstream-base.json"] = UpstreamFile(record("1.0.0", base_sha).encode())
    tree["tjm.json"] = mapping({"Cargo.toml": ["build-root", "py-apps-catalog"], "upstream-base.json": ["py-apps-catalog"],
                                "build.sh": ["py-apps-catalog"]})
    # A layout written by hand, which carrying over must keep.
    tree["src/tjm.json"] = UpstreamFile(
        b'{\n  "lib.rs": {"jobs": ["build-root", "py-apps-catalog"]},\n'
        b'  "old.rs": {"jobs": ["build-root", "py-apps-catalog"]},\n'
        b'  "seeddesk.rs": {"jobs": ["build-root", "py-apps-catalog"]}\n}\n')
    return tree


class RecordTests(unittest.TestCase):
    def test_a_record_is_read_and_moved_to_a_new_release(self) -> None:
        sha = "a" * 64
        text = vendored_crates.render_base("example", "1.0.0", sha)
        self.assertEqual(text, record("1.0.0", sha))
        self.assertEqual(vendored_crates.read_base(text, "example"),
                         ("1.0.0", "https://static.crates.io/crates/example/example-1.0.0.crate", sha))
        moved = vendored_crates.rewrite_base(text, "example", "1.2.3", "b" * 64)
        self.assertEqual(moved, record("1.2.3", "b" * 64))
        compact = json.dumps(json.loads(text), separators=(",", ":"))
        self.assertEqual(vendored_crates.rewrite_base(compact, "example", "1.0.0", sha), compact)

    def test_a_record_that_does_not_name_its_exact_archive_is_refused(self) -> None:
        sha = "a" * 64
        for text, expected in (
            ("This directory contains crates.io `example` 1.0.0.", "not valid JSON"),
            ("[]", "exactly the fields"),
            (record("1.0.0", sha, sha256=None), "exactly the fields"),
            (record("1.0.0", sha)[:-2] + ',\n  "notes": "prose"\n}\n', "exactly the fields"),
            ('{"schema": 1, "schema": 1, "name": "example", "version": "1.0.0", "url": '
             '"https://static.crates.io/crates/example/example-1.0.0.crate", "sha256": "' + sha + '"}',
             "more than once"),
            (record("1.0.0", sha, schema=2), "schema 2"),
            (record("1.0.0", sha, schema=True), "schema True"),
            (record("1.0.0", sha, schema="1"), "schema '1'"),
            (record("1.0.0", sha, name="other"), "names the crate 'other'"),
            (record("1.0.0", sha, version=1), "as strings"),
            (record("v1", sha, url="https://static.crates.io/crates/example/example-v1.crate"), "not a crate version"),
            (record("1.0.0", sha, url="https://static.crates.io/crates/example/example-1.0.1.crate"),
             "not crates.io's archive of example 1.0.0"),
            (record("1.0.0", sha, url="https://mirror.invalid/crates/example/example-1.0.0.crate"),
             "not crates.io's archive"),
            (record("1.0.0", "A" * 64), "64 lowercase hexadecimal"),
            (record("1.0.0", "a" * 63), "64 lowercase hexadecimal"),
        ):
            with self.subTest(text=text), self.assertRaisesRegex(vendored_crates.VendoringError, expected):
                vendored_crates.read_base(text, "example")

    def test_the_repositorys_own_vendored_crates_name_their_bases(self) -> None:
        crates = {crate.name: crate for crate in vendored_crates.vendored_crates(ROOT)}
        self.assertEqual(set(crates), {"smithay", "smithay-client-toolkit", "wayland-backend"})
        for crate in crates.values():
            manifest = (ROOT / crate.path / "Cargo.toml").read_text()
            self.assertIn(f'version = "{crate.version}"', manifest)

    def test_a_patched_directory_without_its_record_is_an_error(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            atomic_file.write_text(root / "Cargo.toml", '[package]\nname = "x"\nversion = "0.1.0"\n\n'
                                   '[patch.crates-io]\nexample = { path = "third-party/example" }\n'
                                   'remote = { git = "https://example.invalid/remote" }\n')
            (root / "third-party/example").mkdir(parents=True)
            with self.assertRaisesRegex(vendored_crates.VendoringError, "no readable upstream-base.json"):
                vendored_crates.vendored_crates(root)
            atomic_file.write_text(root / "third-party/example/upstream-base.json", "{}")
            with self.assertRaisesRegex(vendored_crates.VendoringError, "exactly the fields"):
                vendored_crates.vendored_crates(root)
            atomic_file.write_text(root / "third-party/example/upstream-base.json", record("1.0.0", "c" * 64))
            self.assertEqual([crate.name for crate in vendored_crates.vendored_crates(root)], ["example"])


class ArchiveTests(unittest.TestCase):
    def test_an_archive_is_read_only_after_its_checksum_matches(self) -> None:
        raw = crate_archive("example", "1.0.0", base_files(), executable={"build.sh"})
        files = vendored_crates.read_crate(raw, "example", "1.0.0", digest(raw))
        self.assertEqual(files["src/lib.rs"].data, base_files()["src/lib.rs"])
        self.assertTrue(files["build.sh"].executable)
        with self.assertRaisesRegex(vendored_crates.VendoringError, "hashes to"):
            vendored_crates.read_crate(raw, "example", "1.0.0", "0" * 64)

    def test_links_and_paths_outside_the_crate_are_refused(self) -> None:
        link = tarfile.TarInfo("example-1.0.0/src/escape")
        link.type = tarfile.SYMTYPE
        link.linkname = "/etc/passwd"
        outside = tarfile.TarInfo("elsewhere/file")
        for extra, expected in (((link,), "other than a file"), ((outside,), "outside example-1.0.0/")):
            raw = crate_archive("example", "1.0.0", base_files(), extra=extra)
            with self.subTest(expected=expected), self.assertRaisesRegex(vendored_crates.VendoringError, expected):
                vendored_crates.read_crate(raw, "example", "1.0.0", digest(raw))
        raw = crate_archive("example", "1.0.0", {"src/lib.rs": b""})
        with self.assertRaisesRegex(vendored_crates.VendoringError, "no Cargo.toml"):
            vendored_crates.read_crate(raw, "example", "1.0.0", digest(raw))

    def test_a_tree_is_written_exactly_and_empty_directories_go(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary) / "crate"
            vendored_crates.write_tree(directory, {"a/one": UpstreamFile(b"1"), "b/two": UpstreamFile(b"2", True)})
            vendored_crates.write_tree(directory, {"b/two": UpstreamFile(b"2", True), "c": UpstreamFile(b"3")})
            self.assertEqual(sorted(vendored_crates.read_tree(directory)), ["b/two", "c"])
            self.assertFalse((directory / "a").exists())
            self.assertTrue(os.stat(directory / "b/two").st_mode & 0o111)


class CarryOverTests(unittest.TestCase):
    def carry(self, release: dict[str, bytes], *, version="1.1.0", executable=(), own=None):
        base_raw = crate_archive("example", "1.0.0", base_files(), executable={"build.sh"})
        release_raw = crate_archive("example", version, release, executable=executable)
        crate = vendored_crates.VendoredCrate("example", "third-party/example", "1.0.0",
                                              vendored_crates.CRATE_URL.format(name="example", version="1.0.0"),
                                              digest(base_raw))
        base = vendored_crates.read_crate(base_raw, "example", "1.0.0", crate.sha256)
        new = vendored_crates.read_crate(release_raw, "example", version, digest(release_raw))
        tree = seeddesk_tree(crate.sha256) | (own or {})
        return tree, vendored_crates.carry_over(crate, base, tree, new, version, digest(release_raw)), \
            digest(release_raw)

    def release(self) -> dict[str, bytes]:
        files = base_files("1.1.0")
        files["src/lib.rs"] = b"fn a() {}\nfn b() {}\n\nfn between() {}\n\nfn c() { changed() }\n"
        del files["src/old.rs"]
        files["src/dropped.rs"] = b"// SeedDesk does without this, changed\n"
        files["src/new.rs"] = b"// new upstream\n"
        files["docs/guide.md"] = b"guide\n"
        files["CHANGELOG.md"] = b"history\nmore\n"
        return files

    def test_every_kind_of_seeddesk_change_carries_over_cleanly(self) -> None:
        tree, carry, sha = self.carry(self.release(), executable={"build.sh"})
        self.assertTrue(carry.clean, carry.conflicts)
        files = carry.files
        self.assertEqual(files["src/lib.rs"].data,
                         b"fn a() {}\nfn b() { loud() }\n\nfn between() {}\n\nfn c() { changed() }\n")
        self.assertEqual(files["src/seeddesk.rs"].data, b"// SeedDesk's own\n")
        self.assertNotIn("src/dropped.rs", files)
        self.assertNotIn("CHANGELOG.md", files)
        self.assertNotIn("src/old.rs", files)
        self.assertEqual(files["src/new.rs"].data, b"// new upstream\n")
        self.assertEqual(files["upstream-base.json"].data.decode(), record("1.1.0", sha))
        self.assertEqual(set(carry.changed), {"src/lib.rs", "src/seeddesk.rs", "src/dropped.rs"})
        sources = json.loads(files["src/tjm.json"].data)
        self.assertEqual(set(sources), {"lib.rs", "new.rs", "seeddesk.rs"})
        self.assertEqual(sources["new.rs"], {"jobs": ["build-root", "py-apps-catalog"]})
        self.assertEqual(json.loads(files["docs/tjm.json"].data), {"guide.md": {"jobs": ["py-apps-catalog"]}})
        self.assertEqual(files["tjm.json"].data, tree["tjm.json"].data)

    def test_overlapping_changes_are_named_and_keep_their_markers(self) -> None:
        release = self.release()
        release["src/lib.rs"] = b"fn a() {}\nfn b() { quiet() }\n\nfn between() {}\n\nfn c() {}\n"
        release["src/seeddesk.rs"] = b"// upstream took the name\n"
        _, carry, _ = self.carry(release)
        self.assertFalse(carry.clean)
        self.assertEqual({conflict.path for conflict in carry.conflicts}, {"src/lib.rs", "src/seeddesk.rs"})
        merged = carry.files["src/lib.rs"].data.decode()
        self.assertLess(merged.index("<<<<<<< SeedDesk's example 1.0.0"), merged.index("loud()"))
        self.assertLess(merged.index("loud()"), merged.index("quiet()"))
        self.assertIn(">>>>>>> upstream example 1.1.0", merged)
        account = vendored_crates.describe_conflicts(carry, Path("/merged"))
        for expected in ("third-party/example/src/lib.rs", "scripts/vendored_crates.py diff example",
                         "1.0.0 base its upstream-base.json records", "git log -- third-party/example", "/merged"):
            self.assertIn(expected, account)

    def test_a_file_seeddesk_changes_that_upstream_removed_is_a_conflict(self) -> None:
        release = self.release()
        del release["src/lib.rs"]
        _, carry, _ = self.carry(release)
        self.assertEqual([conflict.path for conflict in carry.conflicts], ["src/lib.rs"])
        self.assertIn("no longer ships it", carry.conflicts[0].reason)

    def test_the_executable_bit_follows_seeddesk_unless_only_upstream_moved_it(self) -> None:
        _, carry, _ = self.carry(self.release())
        self.assertFalse(carry.files["build.sh"].executable)
        _, carry, _ = self.carry(self.release(), executable={"build.sh"})
        self.assertTrue(carry.files["build.sh"].executable)

    def test_upstream_packaging_material_is_never_taken_from_a_new_release(self) -> None:
        release = self.release()
        ballast = {
            ".cargo_vcs_info.json": b"{}\n", ".gitignore": b"target\n", ".github/workflows/ci.yml": b"on: push\n",
            "Cargo.toml.orig": b"[package]\n", "Cargo.lock": b"version = 4\n", "CONTRIBUTING.md": b"how\n",
            "rustfmt.toml": b"max_width = 100\n", "examples/demo.rs": b"fn main() {}\n",
            "benches/speed.rs": b"fn main() {}\n",
        }
        release.update(ballast)
        # Only the top level is upstream's packaging; a source directory of
        # the same name is the library's own.
        release["src/examples/inner.rs"] = b"// part of the library\n"
        release["clippy.toml"] = b"kept = true\n"
        # SeedDesk's tree may keep a file of a packaging kind as its own.
        _, carry, _ = self.carry(release, own={"clippy.toml": UpstreamFile(b"kept = true\n")})
        self.assertTrue(carry.clean, carry.conflicts)
        for path in ballast:
            self.assertNotIn(path, carry.files)
            self.assertTrue(vendored_crates.unvendored(path), path)
        for directory in (".github/workflows", "examples", "benches"):
            self.assertNotIn(f"{directory}/tjm.json", carry.files)
        self.assertEqual(carry.files["src/examples/inner.rs"].data, b"// part of the library\n")
        self.assertEqual(carry.files["clippy.toml"].data, b"kept = true\n")
        self.assertFalse(vendored_crates.unvendored("src/examples/inner.rs"))
        self.assertFalse(vendored_crates.unvendored("README.md"))
        self.assertFalse(vendored_crates.unvendored("LICENSE-APACHE"))
        self.assertNotIn("CONTRIBUTING.md", json.loads(carry.files["tjm.json"].data))

    def test_a_manifest_declaring_a_target_seeddesk_does_not_vendor_is_a_conflict(self) -> None:
        release = self.release()
        release["Cargo.toml"] = (
            b'[package]\nname = "example"\nversion = "1.1.0"\n\n[lib]\npath = "src/lib.rs"\n\n'
            b'[[test]]\nname = "kept"\npath = "tests/kept.rs"\n\n'
            b'[[example]]\nname = "demo"\npath = "examples/demo.rs"\n')
        release["tests/kept.rs"] = b"#[test]\nfn kept() {}\n"
        release["examples/demo.rs"] = b"fn main() {}\n"
        _, carry, _ = self.carry(release)
        self.assertNotIn("examples/demo.rs", carry.files)
        self.assertIn("tests/kept.rs", carry.files)
        self.assertEqual([conflict.path for conflict in carry.conflicts], ["Cargo.toml"])
        self.assertIn("declares the example 'demo' at examples/demo.rs, which SeedDesk does not vendor",
                      carry.conflicts[0].reason)
        self.assertIn("third-party/example/Cargo.toml: it declares the example 'demo'",
                      vendored_crates.describe_conflicts(carry))

    def test_the_repositorys_vendored_crates_hold_only_what_they_build_from(self) -> None:
        for crate in vendored_crates.vendored_crates(ROOT):
            files = vendored_crates.read_tree(ROOT / crate.path)
            with self.subTest(crate=crate.name):
                self.assertEqual([path for path in files if vendored_crates.unvendored(path)], [])
                self.assertEqual(vendored_crates.missing_targets(files), [])

    def test_carrying_over_to_the_same_release_reproduces_the_tree(self) -> None:
        base_raw = crate_archive("example", "1.0.0", base_files(), executable={"build.sh"})
        crate = vendored_crates.VendoredCrate("example", "third-party/example", "1.0.0",
                                              vendored_crates.CRATE_URL.format(name="example", version="1.0.0"),
                                              digest(base_raw))
        base = vendored_crates.read_crate(base_raw, "example", "1.0.0", crate.sha256)
        tree = seeddesk_tree(crate.sha256)
        carry = vendored_crates.carry_over(crate, base, tree, base, "1.0.0", crate.sha256)
        self.assertTrue(carry.clean)
        self.assertEqual(carry.files, tree)

    def test_a_new_file_is_mapped_like_its_kind_and_otherwise_by_the_inventory(self) -> None:
        mappings = {"src/a.rs": {"jobs": ["build"]}, "src/b.rs": {"jobs": ["build"]},
                    "src/c.txt": {"jobs": ["docs"]}, "deep/d.rs": {"jobs": ["other"]}}
        self.assertEqual(vendored_crates.entry_for_new_file("src/new.rs", mappings), {"jobs": ["build"]})
        self.assertEqual(vendored_crates.entry_for_new_file("fresh/new.rs", mappings), {"jobs": ["build"]})
        self.assertEqual(vendored_crates.entry_for_new_file("fresh/new.toml", mappings),
                         vendored_crates.INVENTORY_ENTRY)


class DiffTests(unittest.TestCase):
    """`python3 scripts/vendored_crates.py diff` shows exactly what SeedDesk
    changed, from local caches only unless asked to fetch."""

    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.temporary = Path(temporary.name)
        self.home = self.temporary / "home"
        self.home.mkdir()
        # No shared store unless a test makes one: its absence is no error.
        self.store = self.temporary / "no-store"
        home = patch.dict(os.environ, {"HOME": os.fspath(self.home)})
        home.start()
        self.addCleanup(home.stop)
        self.base_raw = crate_archive("example", "1.0.0", base_files(), executable={"build.sh"})
        self.sha = digest(self.base_raw)

    def checkout(self, *, binary: bool = False) -> Path:
        root = self.temporary / "repository"
        root.mkdir()
        atomic_file.write_text(root / "Cargo.toml", '[package]\nname = "x"\nversion = "0.1.0"\n\n'
                               '[patch.crates-io]\nexample = { path = "third-party/example" }\n')
        tree = seeddesk_tree(self.sha)
        tree["build.sh"] = UpstreamFile(b"#!/bin/sh\n", False)
        tree["src/old.rs"] = UpstreamFile(b"// kept, without its newline")
        if binary:
            tree["blob.bin"] = UpstreamFile(b"\0binary\n")
        vendored_crates.write_tree(root / "third-party/example", tree)
        return root

    def cache_in_cargo(self) -> None:
        registry = self.home / ".cargo/registry/cache/index.crates.io-0123456789abcdef"
        registry.mkdir(parents=True)
        atomic_file.write_bytes(registry / "example-1.0.0.crate", self.base_raw)

    def diff(self, root: Path, names=(), **options) -> str:
        return vendored_crates.diff(root, list(names), store_root=self.store, **options)

    def test_the_diff_is_exactly_seeddesks_change_and_reverses_to_the_pristine_release(self) -> None:
        self.cache_in_cargo()
        root = self.checkout()
        text = self.diff(root)
        for expected in (
            "diff --git a/third-party/example/src/lib.rs b/third-party/example/src/lib.rs\n"
            "--- a/third-party/example/src/lib.rs\n+++ b/third-party/example/src/lib.rs\n",
            "-fn b() {}\n+fn b() { loud() }\n",
            "diff --git a/third-party/example/CHANGELOG.md b/third-party/example/CHANGELOG.md\n"
            "deleted file mode 100644\n--- a/third-party/example/CHANGELOG.md\n+++ /dev/null\n",
            "new file mode 100644\n--- /dev/null\n+++ b/third-party/example/src/seeddesk.rs\n",
            "old mode 100755\nnew mode 100644\n",
            "+// kept, without its newline\n\\ No newline at end of file\n",
        ):
            self.assertIn(expected, text)
        self.assertNotIn("tjm.json", text)
        self.assertNotIn("upstream-base.json", text)

        git_environment = {"PATH": "/usr/bin:/bin", "HOME": os.fspath(self.home), "GIT_CONFIG_NOSYSTEM": "1",
                           "LC_ALL": "C"}
        subprocess.run(["/usr/bin/git", "init", "-q"], cwd=root, check=True, env=git_environment)
        subprocess.run(["/usr/bin/git", "apply", "-R", "-"], cwd=root, check=True, env=git_environment,
                       input=text.encode())
        restored = vendored_crates.upstream_files(vendored_crates.read_tree(root / "third-party/example"))
        self.assertEqual(restored, vendored_crates.read_crate(self.base_raw, "example", "1.0.0", self.sha))
        self.assertEqual(self.diff(root), "")

    def test_the_stat_names_each_changed_file_and_a_binary_file_is_named_without_content(self) -> None:
        self.cache_in_cargo()
        root = self.checkout(binary=True)
        self.assertEqual(self.diff(root, ["example"], stat_only=True), (
            f"example 1.0.0 (https://static.crates.io/crates/example/example-1.0.0.crate, SHA-256 {self.sha}):\n"
            "  CHANGELOG.md    | +0 -1 (removed)\n"
            "  blob.bin        | binary (new)\n"
            "  build.sh        | +0 -0 (mode 100755 -> 100644)\n"
            "  src/dropped.rs  | +0 -1 (removed)\n"
            "  src/lib.rs      | +1 -1\n"
            "  src/old.rs      | +1 -1\n"
            "  src/seeddesk.rs | +1 -0 (new)\n"
            "  7 files changed, 3 insertions(+), 4 deletions(-)\n"))
        self.assertIn("Binary files /dev/null and b/third-party/example/blob.bin differ\n", self.diff(root))

    def test_the_base_comes_from_the_shared_store_and_the_network_only_when_asked(self) -> None:
        root = self.checkout()
        with self.assertRaisesRegex(vendored_crates.VendoringError, "rerun with --fetch"):
            self.diff(root)
        with patch.object(vendored_crates, "fetch_crate", return_value=self.base_raw) as fetched:
            self.assertIn("+fn b() { loud() }\n", self.diff(root, fetch=True))
        self.assertEqual(fetched.call_args.args[:3], ("example", "1.0.0", self.sha))

        import crate_archive_store

        self.store = self.temporary / "store"
        self.store.mkdir(mode=0o700)
        published = self.temporary / "published.crate"
        atomic_file.write_bytes(published, self.base_raw)
        crate_archive_store.open_cache(self.store).publish(self.sha, published)
        with patch.object(vendored_crates, "fetch_crate", side_effect=AssertionError("fetched")):
            self.assertIn("+fn b() { loud() }\n", self.diff(root))

    def test_a_cached_archive_with_other_bytes_is_never_used(self) -> None:
        registry = self.home / ".cargo/registry/cache/index"
        registry.mkdir(parents=True)
        atomic_file.write_bytes(registry / "example-1.0.0.crate", b"not the release")
        self.assertIsNone(vendored_crates.cached_crate("example", "1.0.0", self.sha, store_root=self.store))
        atomic_file.write_bytes(registry / "example-1.0.0.crate", self.base_raw)
        self.assertEqual(vendored_crates.cached_crate("example", "1.0.0", self.sha, store_root=self.store),
                         self.base_raw)

    def test_the_command_line_prints_the_diff_and_refuses_an_unknown_crate(self) -> None:
        self.cache_in_cargo()
        root = self.checkout()
        output, errors = io.StringIO(), io.StringIO()
        with redirect_stdout(output), redirect_stderr(errors):
            self.assertEqual(vendored_crates.main(["diff", "--stat", "--root", os.fspath(root), "example"]), 0)
        self.assertIn("files changed", output.getvalue())
        output, errors = io.StringIO(), io.StringIO()
        with redirect_stdout(output), redirect_stderr(errors):
            self.assertEqual(vendored_crates.main(["diff", "--root", os.fspath(root), "missing"]), 1)
        self.assertEqual(output.getvalue(), "")
        self.assertIn("not a vendored crate: missing; the vendored crates are example", errors.getvalue())
