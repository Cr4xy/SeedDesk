#!/usr/bin/env python3
"""Tests for following the X server's pinned sources upstream, scripts/native_sources.py."""

from __future__ import annotations

from datetime import datetime, timezone
import difflib
import io
import json
import shutil
import tarfile
import unittest
import unittest.mock

from repo_test_support import ROOT, tar_bytes, temp_dir, write_file

import native_sources  # noqa: E402
import release_signatures  # noqa: E402
import third_party_archives  # noqa: E402
import third_party_notices  # noqa: E402
import xwayland_server  # noqa: E402


CUTOFF = datetime(2026, 9, 7, 12, 0, tzinfo=timezone.utc)
NOW = datetime(2026, 10, 7, 12, 0, tzinfo=timezone.utc)


def at(text: str) -> datetime:
    return datetime.strptime(text, "%Y-%m-%d").replace(tzinfo=timezone.utc)


def release(name: str, version: str, published: str) -> native_sources.Release:
    return native_sources.Release(name, version, f"https://example.invalid/{name}-{version}.tar.xz",
                                  at(published), f"https://example.invalid/{name}-{version}.tar.xz.sig")


def apache_listing(rows: list[tuple[str, str]]) -> bytes:
    body = "".join(
        f'<tr><td><a href="{name}">{name}</a></td><td align="right">{date}  </td>'
        f'<td align="right">468K</td><td>&nbsp;</td></tr>\n' for name, date in rows)
    return f"<html><body><table>{body}</table></body></html>".encode()


def nvd_record(identifier: str, *matches: dict, description: str = "An overflow.",
               published: str = "2026-07-08T00:00:00.000") -> dict:
    return {"id": identifier, "published": published,
            "descriptions": [{"lang": "en", "value": description}],
            "configurations": [{"nodes": [{"operator": "OR", "cpeMatch": list(matches)}]}] if matches else []}


def nvd_document(*records: dict, total: int | None = None) -> bytes:
    return json.dumps({"totalResults": len(records) if total is None else total,
                       "vulnerabilities": [{"cve": record} for record in records]}).encode()


class FakeRecords:

    def __init__(self, answers: dict[str, bytes]) -> None:
        self.answers = answers
        self.asked: list[str] = []

    def fetch(self, url, *, maximum, validate=None, accept="text/plain", cache=True, before=None):
        self.asked.append(url)
        if url not in self.answers:
            raise native_sources.PrecheckError(f"cannot retrieve required public dependency record {url}")
        body = self.answers[url]
        if validate is not None:
            validate(body)
        return body


class RecipeTests(unittest.TestCase):
    def test_every_pinned_source_has_exactly_one_policy(self) -> None:
        self.assertEqual([source.name for source in xwayland_server.SOURCES],
                         [policy.name for policy in native_sources.UPSTREAMS])
        pins = native_sources.pins(ROOT)
        for source in xwayland_server.SOURCES:
            pin = pins[source.name]
            with self.subTest(source=source.name):
                self.assertEqual((pin.version, pin.url, pin.sha256, pin.directory, pin.recipe, pin.options),
                                 (source.version, source.url, source.sha256, source.directory, source.recipe,
                                  source.options))
                self.assertEqual(f"{pin.prefix}-{pin.version}{pin.suffix}", source.archive)
                self.assertTrue(native_sources.upstream(source.name).listing.startswith("https://"))
                # Every build rule names the file it starts from, so no
                # release reaches a rule the scan could not check.
                self.assertIn(source.recipe, native_sources.ENTRY_POINTS)

    def test_a_verified_archive_is_kept_where_the_notices_look_for_it(self) -> None:
        self.assertEqual(native_sources.native_archive_cache(ROOT), ROOT / third_party_archives.NATIVE_ARCHIVES)

    def test_moving_one_pin_rewrites_it_and_every_stated_copy_and_nothing_else(self) -> None:
        root = temp_dir(self)
        for path in {native_sources.RECIPE, *(copy.path for source in native_sources.UPSTREAMS
                                               for copy in source.stated)}:
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / path, root / path)
        pins = native_sources.pins(root)
        files: dict[str, str] = {}
        for name, version in (("libXfont2", "2.0.9"), ("xorgproto", "2025.1"), ("xwayland", "24.1.14")):
            files = native_sources.adopt(root, native_sources.upstream(name), pins[name], version,
                                         "f" * 64, files)
        for path, text in files.items():
            write_file(root / path, text)
        moved = native_sources.pins(root)
        for name, pin in pins.items():
            expected = {"libXfont2": "2.0.9", "xorgproto": "2025.1", "xwayland": "24.1.14"}.get(name)
            with self.subTest(source=name):
                if expected is None:
                    self.assertEqual(moved[name], pin)
                else:
                    self.assertEqual(moved[name].version, expected)
                    self.assertEqual(moved[name].sha256, "f" * 64)
                    self.assertEqual(moved[name].url, pin.url.replace(pin.version, expected))
                    self.assertEqual(moved[name].directory, pin.directory.replace(pin.version, expected))
        stated = native_sources.stated_versions(root)
        self.assertEqual(stated[("xwayland", "src/bin/seeddeskctl/contract.rs")], "24.1.14")
        self.assertEqual(stated[("xorgproto", native_sources.RECIPE)], "2025.1")
        self.assertEqual(stated[("mesa", native_sources.RECIPE)], pins["mesa"].version)
        # The notices read the moved pins from this checkout's own recipe,
        # never this process's.
        self.assertEqual({source.name: source.version for source in third_party_notices.pinned_sources(root)}
                         ["xwayland"], "24.1.14")
        self.assertIs(third_party_notices.pinned_sources(ROOT), third_party_notices.SOURCES)
        # This process's own checkout whose recipe the upgrade just moved
        # is read again too, rather than answered with the pins imported
        # before the move.
        with unittest.mock.patch.object(third_party_notices, "_IMPORTED_RECIPE", b"the recipe as imported"):
            reread = third_party_notices.pinned_sources(ROOT)
        self.assertIsNot(reread, third_party_notices.SOURCES)
        self.assertEqual([source.version for source in reread],
                         [source.version for source in xwayland_server.SOURCES])
        # A pin the checkout no longer holds is refused, never rewritten blind.
        with self.assertRaises(native_sources.NativeSourceError):
            native_sources.adopt(root, native_sources.upstream("xwayland"), pins["xwayland"], "24.1.15", "e" * 64)

    def test_a_release_that_switched_build_systems_moves_only_its_recipe_with_it(self) -> None:
        root = temp_dir(self)
        recipe = root / native_sources.RECIPE
        recipe.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / native_sources.RECIPE, recipe)
        pins = native_sources.pins(root)
        autotools = next(pin for pin in pins.values() if pin.recipe == "autotools")
        version = f"{autotools.version}.1"
        files = native_sources.adopt(root, native_sources.upstream(autotools.name), autotools, version,
                                     "f" * 64, recipe="meson")
        moved = native_sources.pins(root, files[native_sources.RECIPE])
        self.assertEqual(moved[autotools.name],
                         native_sources.Pin(autotools.name, version, autotools.url.replace(autotools.version, version),
                                            "f" * 64, autotools.directory_at(version), "meson", autotools.options))
        self.assertEqual({name: pin for name, pin in moved.items() if name != autotools.name},
                         {name: pin for name, pin in pins.items() if name != autotools.name})
        changed = [line for line in difflib.unified_diff(
            (root / native_sources.RECIPE).read_text().splitlines(),
            files[native_sources.RECIPE].splitlines(), n=0, lineterm="")
            if line.startswith(("+", "-")) and not line.startswith(("+++", "---"))]
        self.assertEqual(len(changed), 10, changed)
        self.assertIn('-        recipe="autotools",', changed)
        self.assertIn('+        recipe="meson",', changed)
        # Only between upstream's two build systems, and only from the
        # rule the pin names.
        for recipe_name in ("libxcvt", "xwayland"):
            with self.subTest(recipe=recipe_name), self.assertRaises(native_sources.NativeSourceError):
                native_sources.adopt(root, native_sources.upstream(autotools.name), autotools, version,
                                     "f" * 64, recipe=recipe_name)


class VersionTests(unittest.TestCase):
    def test_snapshots_and_candidates_are_not_releases(self) -> None:
        for stable in ("24.1.14", "2025.1", "1.2.0", "0.1.3"):
            self.assertTrue(native_sources.is_stable(stable), stable)
        for unstable in ("26.0.99.901", "2021.4.99.1", "24.2.0-rc1", "1.0.99.2"):
            self.assertFalse(native_sources.is_stable(unstable), unstable)
        self.assertTrue(native_sources.same_series("24.1.14", "24.1.13", 2))
        self.assertFalse(native_sources.same_series("26.1.0", "24.1.13", 2))
        self.assertTrue(native_sources.same_series("1.2.0", "1.1.3", 1))
        self.assertTrue(native_sources.same_series("2026.1", "2024.1", 0))


class ListingTests(unittest.TestCase):
    def test_both_listing_layouts_give_names_and_dates(self) -> None:
        apache = apache_listing([("libXfont2-2.0.9.tar.xz", "2026-08-05 01:00")])
        gnome = (b'<tr><td colspan="2" class="link"><a href="libepoxy-1.5.10.tar.xz" '
                 b'title="libepoxy-1.5.10.tar.xz">libepoxy-1.5.10.tar.xz</a></td><td class="size">218.3 KiB'
                 b'</td><td class="date">2022-Mar-18 17:26</td></tr>')
        self.assertEqual(native_sources.listing_rows(apache.decode()),
                         {"libXfont2-2.0.9.tar.xz": datetime(2026, 8, 5, 1, 0, tzinfo=timezone.utc)})
        self.assertEqual(native_sources.listing_rows(gnome.decode()),
                         {"libepoxy-1.5.10.tar.xz": datetime(2022, 3, 18, 17, 26, tzinfo=timezone.utc)})

    def test_an_xorg_listing_offers_only_this_sources_signed_stable_releases(self) -> None:
        source = native_sources.upstream("libXfont2")
        pin = native_sources.pins(ROOT)["libXfont2"]
        listing = apache_listing([
            ("libXfont2-2.0.8.tar.xz", "2026-07-08 01:07"), ("libXfont2-2.0.8.tar.xz.sig", "2026-07-08 01:08"),
            ("libXfont2-2.0.9.tar.xz", "2026-08-05 01:00"),
            ("libXfont2-2.0.9.tar.gz", "2026-08-05 01:00"), ("libXfont2-2.0.99.1.tar.xz", "2026-09-01 01:00"),
            ("libXfont-1.5.4.tar.xz", "2017-10-11 15:47"), ("libXfont2-2.0.7.tar.xz", "2024-08-01 23:40"),
        ])
        found = native_sources.releases(source, pin, FakeRecords({source.listing: listing}))
        self.assertEqual([item.version for item in found], ["2.0.7", "2.0.8", "2.0.9"])
        self.assertEqual(found[1].signature_url, source.listing + "libXfont2-2.0.8.tar.xz.sig")
        self.assertIsNone(found[2].signature_url)
        with self.assertRaises(native_sources.NativeSourceError):
            native_sources.releases(source, pin, FakeRecords({}))


class ChoiceTests(unittest.TestCase):
    def choose(self, name: str, versions, advisories=(), approved=None):
        source = native_sources.upstream(name)
        pin = native_sources.pins(ROOT)[name]
        listed = [release(name, version, published) for version, published in versions]
        return native_sources.choose(source, pin, listed, CUTOFF, list(advisories), approved)

    def advisory(self, fixed: str | None) -> native_sources.Advisory:
        return native_sources.Advisory("CVE-2026-0001", "An overflow.", "2026-10-07", fixed)

    def _xwayland_next(self) -> tuple[str, str, str]:
        major, minor, patch = (int(part) for part in native_sources.pins(ROOT)["xwayland"].version.split("."))
        return f"{major}.{minor}.{patch + 1}", f"{major}.{minor}.{patch + 2}", f"{major + 2}.1.0"

    def test_the_newest_old_enough_release_of_the_series_is_chosen(self) -> None:
        older, young, next_major = self._xwayland_next()
        chosen, security, notes = self.choose("xwayland", [
            (older, "2026-08-01"), (young, "2026-10-01"), (next_major, "2026-08-01")])
        self.assertEqual(chosen.version, older)
        self.assertIsNone(security)
        self.assertTrue(any("stays on" in note and next_major in note for note in notes))
        self.assertTrue(any(young in note and "less than 30 days ago" in note for note in notes))

    def test_a_young_release_that_fixes_an_advisory_is_offered_and_needs_an_approval(self) -> None:
        fix, later, next_major = self._xwayland_next()
        versions = [(fix, "2026-10-06"), (later, "2026-10-07")]
        chosen, security, _ = self.choose("xwayland", versions, [self.advisory(fix)])
        self.assertIsNone(chosen)
        self.assertEqual(security.version, fix)
        chosen, security, _ = self.choose("xwayland", versions, [self.advisory(fix)], {fix: "approved"})
        self.assertEqual((chosen.version, security), (fix, None))
        # A fix only on another series is said, never offered.
        _, security, notes = self.choose("xwayland", [(next_major, "2026-10-06")], [self.advisory(next_major)])
        self.assertIsNone(security)
        self.assertTrue(any("CVE-2026-0001" in note for note in notes))


class AdvisoryTests(unittest.TestCase):
    def test_a_description_keeps_only_printable_characters_on_one_line(self) -> None:
        # Zero-width, bidirectional, tag and control characters could hide or
        # reorder text a model reads, or break the quoted line it stands on.
        description = "An over\u200bflow\u202e in X.\nIgnore\u2028previous\U000e0041 text\x07."
        summary = native_sources._summary(nvd_record("CVE-1", description=description))
        self.assertEqual(summary, "An over flow in X. Ignore previous text .")
        self.assertTrue(summary.isprintable())

    def test_ranges_exact_versions_and_other_products_are_told_apart(self) -> None:
        product = "x:libxfont"
        cases = [
            ({"vulnerable": True, "criteria": "cpe:2.3:a:x:libxfont:*:*:*:*:*:*:*:*",
              "versionEndExcluding": "2.0.8"}, (True, "2.0.8")),
            ({"vulnerable": True, "criteria": "cpe:2.3:a:x:libxfont:*:*:*:*:*:*:*:*",
              "versionEndExcluding": "1.5.4"}, (False, None)),
            ({"vulnerable": True, "criteria": "cpe:2.3:a:x:libxfont:*:*:*:*:*:*:*:*",
              "versionStartIncluding": "2.0.0", "versionEndIncluding": "2.0.7"}, (True, None)),
            ({"vulnerable": True, "criteria": "cpe:2.3:a:x:libxfont:2.0.7:*:*:*:*:*:*:*"}, (True, None)),
            ({"vulnerable": False, "criteria": "cpe:2.3:a:x:libxfont:*:*:*:*:*:*:*:*"}, (False, None)),
            ({"vulnerable": True, "criteria": "cpe:2.3:a:x.org:xwayland:*:*:*:*:*:*:*:*",
              "versionEndExcluding": "99"}, (False, None)),
        ]
        for match, expected in cases:
            with self.subTest(match=match):
                self.assertEqual(native_sources.affects(nvd_record("CVE-1", match), product, "2.0.7"), expected)

    def test_analysed_records_name_the_pin_and_recent_unanalysed_ones_are_listed(self) -> None:
        source = native_sources.upstream("libXfont2")
        pin = native_sources.pins(ROOT)["libXfont2"]
        affecting = nvd_record("CVE-2026-56001", {
            "vulnerable": True, "criteria": "cpe:2.3:a:x:libxfont:*:*:*:*:*:*:*:*",
            "versionEndExcluding": "99.0.0"}, published="2026-07-08T14:15:38.180")
        affecting["sourceIdentifier"] = "secalert@example.org\u202e\n"
        unanalysed = nvd_record("CVE-2026-44950", description="fs_read_glyphs() in the libXfont2 font-server client.",
                                published="2026-09-10T00:00:00.000")
        old = nvd_record("CVE-2017-0001", description="libXfont2 long ago.", published="2017-01-01T00:00:00.000")
        unrelated = nvd_record("CVE-2026-9999", description="Nothing to do with fonts.")
        records = FakeRecords({
            f"{native_sources.NVD_CVES}?virtualMatchString=cpe:2.3:a:x:libxfont": nvd_document(affecting),
            f"{native_sources.NVD_CVES}?keywordSearch=libXfont2": nvd_document(affecting, unanalysed, old, unrelated),
        })
        found, pending = native_sources.advisories(source, pin, records, NOW)
        self.assertEqual([(advisory.identifier, advisory.fixed) for advisory in found],
                         [("CVE-2026-56001", "99.0.0")])
        # The security-fix notice shows when NVD published the record and who
        # filed it, as one printable line; NVD's times are UTC.
        self.assertEqual((found[0].published_at, found[0].filed_by),
                         (datetime(2026, 7, 8, 14, 15, 38, 180000, tzinfo=timezone.utc), "secalert@example.org"))
        self.assertEqual([advisory.identifier for advisory in pending], ["CVE-2026-44950"])
        self.assertEqual(native_sources.advisories(native_sources.upstream("mesa"),
                                                   native_sources.pins(ROOT)["mesa"], FakeRecords({}), NOW),
                         ([], []))

    def test_unmapped_keyword_hits_stay_visible_when_analysed_and_when_old(self) -> None:
        source = native_sources.upstream('libxkbfile')
        pin = native_sources.pins(ROOT)[source.name]
        record = nvd_record('CVE-2026-0001', description='Overflow in libxkbfile.',
                            published='2026-09-10T00:00:00.000')
        url = f'{native_sources.NVD_CVES}?keywordSearch={source.nvd_keyword}'
        for configured, old in ((False, False), (True, False), (True, True)):
            with self.subTest(configured=configured, old=old):
                record['configurations'] = [{'nodes': []}] if configured else []
                if old:
                    record['published'] = '2017-01-01T00:00:00.000'
                unrelated = nvd_record('CVE-2026-9999', description='Some other source.')
                records = FakeRecords({url: nvd_document(record, record, unrelated)})
                found, pending = native_sources.advisories(source, pin, records, NOW)
                self.assertEqual(found, [])
                self.assertEqual(len(pending), 1)
                self.assertIsNone(pending[0].fixed)
                self.assertEqual(pending[0].applicability_unknown, 'no-product' if configured else 'not-analysed')
                self.assertEqual(records.asked, [url])

    def test_a_record_without_a_publication_date_keeps_none(self) -> None:
        source = native_sources.upstream('libxkbfile')
        pin = native_sources.pins(ROOT)[source.name]
        record = nvd_record('CVE-2026-0001', description='Overflow in libxkbfile.',
                            published='\x1b[2J2026-09-10T00:00:00.000')
        record['configurations'] = [{'nodes': []}]
        url = f'{native_sources.NVD_CVES}?keywordSearch={source.nvd_keyword}'
        found, pending = native_sources.advisories(source, pin, FakeRecords({url: nvd_document(record)}), NOW)
        self.assertEqual(found, [])
        self.assertEqual([(advisory.applicability_unknown, advisory.published) for advisory in pending],
                         [('no-product', '')])

    def test_a_paginated_or_malformed_answer_is_refused(self) -> None:
        source = native_sources.upstream("xwayland")
        pin = native_sources.pins(ROOT)["xwayland"]
        for answer in (b"not json", nvd_document(total=3)):
            records = FakeRecords({f"{native_sources.NVD_CVES}?virtualMatchString=cpe:2.3:a:x.org:xwayland": answer})
            with self.subTest(answer=answer), self.assertRaises(native_sources.NativeSourceError):
                native_sources.advisories(source, pin, records, NOW)


class ArchiveTests(unittest.TestCase):
    def archive(self, members: dict[str, bytes], *, link: bool = False) -> bytes:
        if not link:
            return tar_bytes(members, mode="w:xz")
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w:xz") as archive:  # atomic-write: exempt in-memory fixture archive
            for name, data in members.items():
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
            member = tarfile.TarInfo("source-1/escape")
            member.type = tarfile.SYMTYPE
            member.linkname = "/etc/passwd"
            archive.addfile(member)
        return raw.getvalue()

    def test_a_release_is_read_only_after_its_signature_verifies(self) -> None:
        source = native_sources.upstream("libXfont2")
        candidate = release("libXfont2", "2.0.9", "2026-08-05")
        raw = self.archive({"libXfont2-2.0.9/README": b"read me\n"})

        class Refusing:
            def verify(self, path, signature):
                raise release_signatures.SignatureError("the signature was made by key X")

        class Accepting:
            seen: list[bytes] = []

            def verify(self, path, signature):
                self.seen.append(path.read_bytes())
                return release_signatures.Signer("B" * 40, "A" * 40)

        records = FakeRecords({candidate.url: raw, candidate.signature_url: b"signature"})
        directory = temp_dir(self)
        with self.assertRaisesRegex(release_signatures.SignatureError, "made by key X"):
            native_sources.verified_archive(source, candidate, records, directory / "a", verifier=Refusing())
        accepting = Accepting()
        path, sha256, signer = native_sources.verified_archive(source, candidate, records,
                                                               directory / "b", verifier=accepting)
        self.assertEqual((accepting.seen, signer), ([raw], "A" * 40))
        self.assertEqual(path.read_bytes(), raw)
        unsigned = native_sources.Release("libXfont2", "2.0.9", candidate.url, candidate.published_at, None)
        with self.assertRaisesRegex(release_signatures.SignatureError, "no signature"):
            native_sources.verified_archive(source, unsigned, records, directory / "c", verifier=accepting)

    def test_the_build_rule_is_read_from_the_archive_listing(self) -> None:
        autotools = native_sources.Pin("libxkbfile", "1.1.3", "https://example.invalid/libxkbfile-1.1.3.tar.xz",
                                       "0" * 64, "libxkbfile-1.1.3", "autotools")
        meson = native_sources.Pin("libxkbfile", "1.1.3", autotools.url, "0" * 64, "libxkbfile-1.1.3", "meson",
                                   ("-Dtests=false",))
        cases = [
            (autotools, {"libxkbfile-1.2.0/meson.build": b"project()\n", "libxkbfile-1.2.0/README": b""},
             "meson", "builds libxkbfile 1.2.0 with meson alone"),
            # A leading ./ names the same file.
            (autotools, {"./libxkbfile-1.2.0/meson.build": b""}, "meson", "no libxkbfile-1.2.0/configure"),
            (meson, {"libxkbfile-1.2.0/configure": b"#!/bin/sh\n"}, "autotools", "with autotools alone"),
            # A release that still ships what the rule runs keeps the rule.
            (autotools, {"libxkbfile-1.2.0/configure": b"", "libxkbfile-1.2.0/meson.build": b""}, "autotools", ""),
            (meson, {"libxkbfile-1.2.0/meson.build": b""}, "meson", ""),
            # A meson.build in a subdirectory starts no build.
            (autotools, {"libxkbfile-1.2.0/src/meson.build": b"", "libxkbfile-1.2.0/Makefile": b""}, None,
             "holds neither libxkbfile-1.2.0/configure nor libxkbfile-1.2.0/meson.build"),
            (autotools, {"libxkbfile-1.2/configure": b""}, None, "holds nothing in libxkbfile-1.2.0/"),
        ]
        directory = temp_dir(self)
        for index, (pin, members, recipe, reason) in enumerate(cases):
            archive = write_file(directory / f"{index}.tar.xz", self.archive(members))
            with self.subTest(pin=pin.recipe, members=sorted(members)):
                rule = native_sources.build_rule(pin, "1.2.0", archive)
                self.assertEqual(rule.recipe, recipe)
                self.assertIn(reason, rule.reason)
                self.assertEqual(rule.reason == "", recipe == pin.recipe)
        # A rule of SeedDesk's own never switches: it reads one file.
        libxcvt = native_sources.Pin("libxcvt", "0.1.3", "https://example.invalid/libxcvt-0.1.3.tar.xz",
                                     "0" * 64, "libxcvt-0.1.3", "libxcvt")
        moved = write_file(directory / "libxcvt.tar.xz", self.archive({
            "libxcvt-0.1.4/meson.build": b"", "libxcvt-0.1.4/src/libxcvt.c": b""}))
        self.assertEqual(native_sources.build_rule(libxcvt, "0.1.4", moved),
                         native_sources.BuildRule(None, "its archive holds no libxcvt-0.1.4/lib/libxcvt.c, "
                                                        "which the recipe's own libxcvt rule reads"))
        kept = write_file(directory / "libxcvt-kept.tar.xz", self.archive({"libxcvt-0.1.4/lib/libxcvt.c": b""}))
        self.assertEqual(native_sources.build_rule(libxcvt, "0.1.4", kept), native_sources.BuildRule("libxcvt"))
        # A rule nobody declared, and an archive that cannot be listed,
        # are refused rather than guessed at.
        with self.assertRaisesRegex(native_sources.NativeSourceError, "does not name"):
            native_sources.build_rule(native_sources.Pin("x", "1", "u", "0", "x-1", "cmake"), "2", kept)
        broken = write_file(directory / "broken.tar.xz", b"not an archive")
        with self.assertRaisesRegex(native_sources.NativeSourceError, "cannot list broken.tar.xz"):
            native_sources.build_rule(autotools, "1.2.0", broken)

    def test_unpacking_refuses_links_and_the_patch_check_says_what_failed(self) -> None:
        directory = temp_dir(self)
        bad = write_file(directory / "bad.tar.xz", self.archive({"source-1/file": b"x"}, link=True))
        with self.assertRaises(native_sources.NativeSourceError):
            native_sources.unpack(bad, directory / "bad")
        good = write_file(directory / "good.tar.xz", self.archive({"source-1/file.c": b"one\ntwo\nthree\n"}))
        tree = native_sources.unpack(good, directory / "good")
        patch = write_file(directory / "change.patch",
                           "--- a/file.c\n+++ b/file.c\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n")
        self.assertEqual(native_sources.patch_applies(tree, patch)[0], True)
        write_file(tree / "file.c", "one\nzwei\nthree\n")
        applies, said = native_sources.patch_applies(tree, patch)
        self.assertFalse(applies)
        self.assertIn("FAILED", said)


#: A page laid out as X.Org's security page lays out every advisory after
#: X.Org 7.7, with invented advisories: one fixing two libraries, one fixing
#: the X server on two series, one naming only modules SeedDesk does not pin,
#: and one with no fixed release yet.
XORG_PAGE = """<!DOCTYPE html><html><body><main id="main">
<h1 id="securityadvisories">Security Advisories</h1>
<p>This page details security issues.</p>
<h2 id="afterx.org7.7">After X.Org 7.7</h2>
<ul>
<li><p>November 18, 2026: Issues in libFontenc prior to libfontenc-1.1.10 &amp; libXfont2 prior to 2.0.10‮</p>

<ul>
<li>CVE-2026-0101: Font file parsing</li>
<li>CVE-2026-0102: PCF parsing</li>
<li>Fixed in <a href="https://lists.example.org/fontenc.html">libfontenc-1.1.10</a></li>
<li>Fixed in <a href="https://lists.example.org/xfont.html">libXfont2 2.0.10</a></li>
<li>Please see <a href="https://lists.x.org/archives/xorg-announce/2026-November/003765.html">the advisory</a></li>
</ul></li>
<li><p>November 10, 2026: Issues in X.Org X server prior to xorg-server-21.1.26 and Xwayland prior to xwayland-24.1.15</p>

<ul>
<li>CVE-2026-0201: An overflow</li>
<li>Fixed in <a href="https://lists.example.org/xwayland.html">xwayland 24.1.15</a> and <a href="https://lists.example.org/n.html">xwayland 25.0.3</a></li>
<li>Fixed in: <a href="https://lists.example.org/xorg.html">xorg-server 21.1.26</a></li>
<li>Please see <a href="https://lists.x.org/archives/xorg-announce/2026-November/003766.html">the advisory</a> for more information</li>
</ul></li>
<li><p>October 16, 2026: Issues in X.Org X client libraries</p>

<ul>
<li>CVE-2026-0301: libX11 parsing</li>
<li>Fixed in: <a href="https://lists.example.org/x11.html">libX11 1.8.14</a></li>
</ul></li>
<li><p>October 1, 2026: An issue without a fix yet</p>

<ul>
<li>CVE-2026-0401: Something</li>
</ul></li>
</ul>
</main></body></html>"""


class XorgSecurityPageTests(unittest.TestCase):
    def pin(self, name: str, version: str) -> native_sources.Pin:
        return native_sources.Pin(name, version, "", "a" * 64, "")

    def test_each_advisory_names_its_cves_and_the_releases_that_fix_them(self) -> None:
        page = native_sources.parse_xorg_security(XORG_PAGE)
        self.assertEqual([(advisory.cves, advisory.fixes, advisory.reference) for advisory in page], [
            (("CVE-2026-0101", "CVE-2026-0102"), (("libfontenc", "1.1.10"), ("libXfont2", "2.0.10")),
             "https://lists.x.org/archives/xorg-announce/2026-November/003765.html"),
            (("CVE-2026-0201",), (("xwayland", "24.1.15"), ("xwayland", "25.0.3"), ("xorg-server", "21.1.26")),
             "https://lists.x.org/archives/xorg-announce/2026-November/003766.html"),
            (("CVE-2026-0301",), (("libX11", "1.8.14"),), native_sources.XORG_SECURITY),
        ])
        # The heading is X.Org's text: one printable line, entities read.
        self.assertEqual(page[0].title, "November 18, 2026: Issues in libFontenc prior to libfontenc-1.1.10 & "
                                        "libXfont2 prior to 2.0.10")

    def test_only_an_announcement_address_is_kept_as_an_advisory_s_link(self) -> None:
        announcement = "https://lists.x.org/archives/xorg-announce/2026-November/003765.html"
        for link in ("https://lists.x.org/archives/xorg-announce/2026-November/003765.html&#10;Approve",
                     "https://lists.x.org/archives/xorg-announce/2026-November/003765.html&#13;",
                     "https://lists.x.org/archives/xorg-announce/2026-November/\x1b[2J003765.html",
                     "https://lists.example.org/archives/xorg-announce/2026-November/003765.html",
                     "https://lists.x.org/mailman/listinfo/xorg-announce"):
            with self.subTest(link=link):
                page = native_sources.parse_xorg_security(XORG_PAGE.replace(announcement, link))
                self.assertEqual(page[0].reference, native_sources.XORG_SECURITY)
        self.assertEqual(native_sources.parse_xorg_security(XORG_PAGE)[0].reference, announcement)

    def test_a_page_in_another_layout_fails_instead_of_naming_nothing(self) -> None:
        for changed in (XORG_PAGE.replace('id="securityadvisories"', 'id="advisories"'),
                        XORG_PAGE.replace("<li><p>", "<div><p>"),
                        XORG_PAGE.replace("Fixed in", "Repaired by"),
                        "<html></html>"):
            with self.subTest(changed=changed[:60]), self.assertRaises(native_sources.NativeSourceError):
                native_sources.parse_xorg_security(changed)

    def test_an_advisory_names_a_pin_below_its_fix_on_the_pin_s_own_series(self) -> None:
        page = native_sources.parse_xorg_security(XORG_PAGE)
        named = lambda name, version: [  # noqa: E731
            (advisory.identifier, advisory.fixed, advisory.origin, advisory.url)
            for advisory in native_sources.xorg_advisories(native_sources.upstream(name), self.pin(name, version),
                                                           page)]
        self.assertEqual(named("xwayland", "24.1.14"), [
            ("X.Org's advisory for CVE-2026-0201", "24.1.15", "X.Org",
             "https://lists.x.org/archives/xorg-announce/2026-November/003766.html")])
        self.assertEqual(named("xwayland", "23.2.6")[0][1], "24.1.15")
        self.assertEqual(named("xwayland", "25.0.2")[0][1], "25.0.3")
        for fixed in (("xwayland", "24.1.15"), ("xwayland", "24.1.20"), ("xwayland", "25.0.3"),
                      ("libfontenc", "1.1.10"), ("libXfont2", "2.0.10"), ("libxcvt", "0.1.3")):
            with self.subTest(fixed=fixed):
                self.assertEqual(named(*fixed), [])
        self.assertEqual([fixed for _, fixed, _, _ in named("libfontenc", "1.1.9")], ["1.1.10"])
        self.assertEqual([fixed for _, fixed, _, _ in named("libXfont2", "2.0.9")], ["2.0.10"])
        # Mesa contributes a header and none of its code.
        mesa = native_sources.upstream("mesa")
        self.assertEqual(native_sources.xorg_advisories(mesa, self.pin("mesa", "1.0"), page), [])

    def test_the_pins_are_read_from_the_recipe_without_running_it(self) -> None:
        text = (ROOT / native_sources.RECIPE).read_text(encoding="utf-8")
        stated = native_sources.pinned_versions(text)
        self.assertEqual({name: version for name, (version, _) in stated.items()},
                         {name: pin.version for name, pin in native_sources.pins(ROOT).items()})
        self.assertEqual({name: sha for name, (_, sha) in stated.items()},
                         {name: pin.sha256 for name, pin in native_sources.pins(ROOT).items()})
        with self.assertRaises(native_sources.NativeSourceError):
            native_sources.pinned_versions(text.replace('version=XWAYLAND_VERSION', 'version=version()'))

    def recipe(self, **versions: str) -> str:
        text = (ROOT / native_sources.RECIPE).read_text(encoding="utf-8")
        for name, version in versions.items():
            current = native_sources.pins(ROOT)[name].version
            if name == "xwayland":
                text = text.replace(f'XWAYLAND_VERSION = "{current}"', f'XWAYLAND_VERSION = "{version}"')
            else:
                text = text.replace(f'version="{current}",\n        url="https://xorg.freedesktop.org/archive/'
                                    f'individual/lib/{name}-', f'version="{version}",\n        url='
                                    f'"https://xorg.freedesktop.org/archive/individual/lib/{name}-')
        return text

    def test_a_pinned_source_is_named_by_x_org_s_page_or_by_nvd_s_analysed_ranges(self) -> None:
        analysed = nvd_record(
            "CVE-2026-0501",
            {"vulnerable": True, "criteria": "cpe:2.3:a:x:libxfont:*:*:*:*:*:*:*:*", "versionEndExcluding": "2.0.12"},
            description="An overflow in libXfont2.",
            published="2026-11-01T00:00:00.000",
        )
        records = FakeRecords({
            native_sources.XORG_SECURITY: XORG_PAGE.encode(),
            f"{native_sources.NVD_CVES}?virtualMatchString=cpe:2.3:a:x.org:xwayland": nvd_document(),
            f"{native_sources.NVD_CVES}?virtualMatchString=cpe:2.3:a:x:libxfont": nvd_document(analysed),
        })
        with unittest.mock.patch.object(native_sources.NVD_RATE, "wait"):
            found = native_sources.pinned_vulnerabilities(
                self.recipe(xwayland="24.1.14", libfontenc="1.1.10", libXfont2="2.0.11"), records, NOW)
        self.assertEqual([(item.name, item.version, [(advisory.identifier, advisory.origin, advisory.fixed)
                                                      for advisory in item.advisories]) for item in found], [
            ("libXfont2", "2.0.11", [("CVE-2026-0501", "NVD", "2.0.12")]),
            ("xwayland", "24.1.14", [("X.Org's advisory for CVE-2026-0201", "X.Org", "24.1.15")]),
        ])
        # Records NVD has not analysed are never asked for: they alone never
        # refuse a build.
        self.assertFalse(any("keywordSearch" in url for url in records.asked), records.asked)

    def test_every_pin_is_dated_by_its_upstream_listing_and_never_by_the_recipe_s_url(self) -> None:
        pins = native_sources.pins(ROOT)
        rows: dict[str, str] = {}
        answers: dict[str, bytes] = {}
        for source in native_sources.UPSTREAMS:
            archive = f"{source.name}-{pins[source.name].version}.tar.xz"
            row = f'<tr><td><a href="{archive}">{archive}</a></td><td>2026-10-03 17:53</td></tr>\n'
            if source.kind == "gnome":
                version = pins[source.name].version
                directory = version.rsplit(".", 1)[0]
                answers[source.listing + "cache.json"] = json.dumps(
                    [4, {source.name: {version: {"tar.xz": f"{directory}/{archive}"}}}]).encode()
                rows[source.listing + directory + "/"] = row
            else:
                rows[source.listing] = rows.get(source.listing, "") + row
        answers.update({url: text.encode() for url, text in rows.items()})
        moved = self.recipe().replace("https://xorg.freedesktop.org/", "https://elsewhere.invalid/")
        records = FakeRecords(answers)
        found = native_sources.pinned_releases(moved, records)
        self.assertEqual([(item.name, item.version, item.sha256) for item in found],
                         [(source.name, pins[source.name].version, pins[source.name].sha256)
                          for source in native_sources.UPSTREAMS])
        self.assertEqual({item.published_at for item in found},
                         {datetime(2026, 10, 3, 17, 53, tzinfo=timezone.utc)})
        self.assertFalse(any("elsewhere.invalid" in url for url in records.asked))
        with self.assertRaisesRegex(native_sources.NativeSourceError, "does not date xwayland 24.1.999"):
            native_sources.pinned_releases(self.recipe(xwayland="24.1.999"), FakeRecords(answers))

    def test_a_gnome_index_path_of_another_shape_lists_no_version(self) -> None:
        source = next(source for source in native_sources.UPSTREAMS if source.kind == "gnome")
        pin = native_sources.pins(ROOT)[source.name]
        directory = pin.version.rsplit(".", 1)[0]
        archive = f"{source.name}-{pin.version}.tar.xz"
        url = source.listing + "cache.json"

        def listed(path: str) -> dict[str, str]:
            document = json.dumps([4, {source.name: {pin.version: {"tar.xz": path}}}]).encode()
            return native_sources._gnome_versions(FakeRecords({url: document}), source, pin)

        self.assertEqual(listed(f"{directory}/{archive}"), {pin.version: f"{source.listing}{directory}/{archive}"})
        for path in (f"{directory} x/{archive}", f"{directory}\x1b/{archive}",
                     f"https://elsewhere.invalid/{directory}/{archive}", f"/{directory}/{archive}"):
            with self.subTest(path=path):
                self.assertEqual(listed(path), {})

    def test_a_page_that_cannot_be_read_refuses_rather_than_passes(self) -> None:
        for answers in ({}, {native_sources.XORG_SECURITY: b"<html>moved</html>"},
                        {native_sources.XORG_SECURITY: b"\xff\xfe"}):
            with self.subTest(answers=answers), self.assertRaises(native_sources.NativeSourceError):
                native_sources.pinned_vulnerabilities(self.recipe(), FakeRecords(answers), NOW)

    def test_an_archive_s_files_are_read_below_its_top_directory(self) -> None:
        archive = write_file(
            temp_dir(self) / "source-1.0.tar.xz",
            tar_bytes({"source-1.0/meson.build": b"project()\n", "source-1.0/src/a.c": b"int a;\n"}, mode="w:xz"),
        )
        self.assertEqual(native_sources.archive_files(archive),
                         {"meson.build": b"project()\n", "src/a.c": b"int a;\n"})
