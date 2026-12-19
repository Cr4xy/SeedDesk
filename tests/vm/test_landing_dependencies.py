#!/usr/bin/env python3

from __future__ import annotations

from datetime import date, datetime, timedelta, timezone
import functools
import json
import os
import socket
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import atomic_file  # noqa: E402
import crate_standing  # noqa: E402
import dependency_record_cache  # noqa: E402
import dependency_security  # noqa: E402
import landing_dependencies  # noqa: E402


SHA_A = "a" * 64
SHA_B = "b" * 64
SHA_C = "c" * 64
SHA_NATIVE_OLD = "1" * 64
SHA_NATIVE_YOUNG = "2" * 64
SHA_NATIVE_UNDATED = "3" * 64


class FakeRecords:

    def __init__(
        self,
        *,
        index: dict[str, bytes | Exception] | None = None,
        urls: dict[str, bytes | Exception] | None = None,
    ) -> None:
        self.index = index or {}
        self.urls = urls or {}
        self.index_calls: list[str] = []
        self.url_calls: list[str] = []

    def registry_index_name(self, name: str) -> bytes:
        self.index_calls.append(name)
        value = self.index.get(name.casefold())
        if isinstance(value, Exception):
            raise value
        if value is None:
            raise dependency_security.PublicRecordUnavailable(f"no fake index record for {name}")
        return value

    def fetch(self, url: str, *, maximum: int, validate=None, accept: str = "text/plain", cache: bool = True, before=None) -> bytes:
        self.url_calls.append(url)
        value = self.urls.get(url)
        if isinstance(value, Exception):
            raise value
        if value is None:
            raise dependency_security.PublicRecordUnavailable(f"no fake listing for {url}")
        if validate is not None:
            validate(value)
        return value


def _lockfile(*packages: tuple[str, str, str, str]) -> str:
    blocks = ["version = 4\n"]
    for name, version, source, checksum in packages:
        lines = [
            "[[package]]",
            f'name = "{name}"',
            f'version = "{version}"',
        ]
        if source:
            lines.append(f'source = "{source}"')
        if checksum:
            lines.append(f'checksum = "{checksum}"')
        blocks.append("\n".join(lines) + "\n")
    return "\n".join(blocks)


def _index_line(name: str, version: str, cksum: str, pubtime: str | None) -> bytes:
    record = {"name": name, "vers": version, "cksum": cksum, "yanked": False}
    if pubtime is not None:
        record["pubtime"] = pubtime
    return (json.dumps(record) + "\n").encode("utf-8")


def _freshness_script(*entries: tuple[str, str, str, str]) -> str:
    items = []
    for name, version, reason, ecosystem in entries:
        if ecosystem == "crates.io":
            items.append(f'    FreshnessException("{name}", "{version}", "{reason}"),\n')
        else:
            items.append(
                f'    FreshnessException("{name}", "{version}", "{reason}", ecosystem="{ecosystem}"),\n'
            )
    return "FRESHNESS_EXCEPTIONS: tuple[FreshnessException, ...] = (\n" + "".join(items) + ")\n"


def _standing_table(verdicts: dict[str, crate_standing.Verdict]) -> crate_standing.FixedStanding:
    return crate_standing.FixedStanding(
        crate_standing.StandingTable(
            verdicts,
            dump_time=datetime(2026, 12, 3, 0, 0, 0, tzinfo=timezone.utc),
        )
    )


class LandingDependenciesTests(unittest.TestCase):
    def test_old_established_crate_needs_nothing(self) -> None:
        lock = _lockfile(("serde", "1.0.219", dependency_security.CRATES_IO_SOURCE, SHA_A))
        records = FakeRecords(index={"serde": _index_line("serde", "1.0.219", SHA_A, "2025-01-01T00:00:00Z")})
        result = landing_dependencies.judge_document(
            {
                "schema": 1,
                "now": "2026-12-04T12:00:00Z",
                "freshness_script": _freshness_script(),
                "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
            },
            records=records,
            standing_source=crate_standing.FixedStanding.everything_established(),
        )
        self.assertEqual(result, {"schema": 1, "releases": [], "refusals": []})

    def test_young_crate_listed_and_unlisted_and_warm_cache(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            cache_path = Path(directory) / "dates.json"
            lock = _lockfile(
                ("fresh-listed", "0.2.0", dependency_security.CRATES_IO_SOURCE, SHA_A),
                ("fresh-unlisted", "0.3.0", dependency_security.CRATES_IO_SOURCE, SHA_B),
            )
            records = FakeRecords(
                index={
                    "fresh-listed": _index_line("fresh-listed", "0.2.0", SHA_A, "2026-11-20T06:00:00Z"),
                    "fresh-unlisted": _index_line("fresh-unlisted", "0.3.0", SHA_B, "2026-11-25T00:00:00Z"),
                }
            )
            doc = {
                "schema": 1,
                "now": "2026-12-04T12:00:00Z",
                "date_cache_path": str(cache_path),
                "freshness_script": _freshness_script(
                    ("fresh-listed", "0.2.0", "Fixes security advisory.", "crates.io"),
                ),
                "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
            }
            first = landing_dependencies.judge_document(
                doc,
                records=records,
                standing_source=crate_standing.FixedStanding.everything_established(),
            )
            self.assertEqual(first["refusals"], [])
            self.assertEqual(len(first["releases"]), 2)
            by_name = {item["name"]: item for item in first["releases"]}
            self.assertTrue(by_name["fresh-listed"]["listed"])
            self.assertEqual(by_name["fresh-listed"]["eligible_date"], "2026-12-20")
            self.assertEqual(by_name["fresh-listed"]["reason"], "Fixes security advisory.")
            self.assertFalse(by_name["fresh-unlisted"]["listed"])
            self.assertEqual(by_name["fresh-unlisted"]["eligible_date"], "2026-12-25")
            self.assertIn("FRESHNESS_EXCEPTIONS", by_name["fresh-unlisted"]["reason"])

            offline_records = FakeRecords()
            second = landing_dependencies.judge_document(
                doc,
                records=offline_records,
                standing_source=crate_standing.FixedStanding.everything_established(),
            )
            self.assertEqual(second, first)
            self.assertEqual(offline_records.index_calls, [])

            # Once 30 full days have passed, warm cache clears the release without network.
            aged = landing_dependencies.judge_document(
                {**doc, "now": "2026-12-26T00:00:00Z"},
                records=offline_records,
                standing_source=crate_standing.FixedStanding.everything_established(),
            )
            self.assertEqual(aged["releases"], [])
            self.assertEqual(offline_records.index_calls, [])

    def test_checksum_mismatch_counts_as_undated_and_is_not_cached(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            cache_path = Path(directory) / "dates.json"
            lock = _lockfile(("forged", "1.0.0", dependency_security.CRATES_IO_SOURCE, SHA_A))
            records = FakeRecords(
                index={"forged": _index_line("forged", "1.0.0", SHA_B, "2020-01-01T00:00:00Z")}
            )
            result = landing_dependencies.judge_document(
                {
                    "schema": 1,
                    "now": "2026-12-04T12:00:00Z",
                    "date_cache_path": str(cache_path),
                    "freshness_script": _freshness_script(
                        ("forged", "1.0.0", "Listed even though checksum mismatches.", "crates.io")
                    ),
                    "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
                },
                records=records,
                standing_source=crate_standing.FixedStanding.everything_established(),
            )
            self.assertEqual(len(result["releases"]), 1)
            entry = result["releases"][0]
            self.assertEqual(entry["kind"], "young_release")
            self.assertIsNone(entry["eligible_date"])
            self.assertFalse(entry["listed"])
            self.assertIn("checksum", entry["reason"].lower())
            self.assertFalse(cache_path.exists())

    def test_native_pins_parsed_without_executing_and_undated_asked_like_young(self) -> None:
        recipe = (
            'raise AssertionError("candidate recipe must never execute")\n'
            'XWAYLAND_VERSION = "24.1.15"\n'
            "SOURCES = (\n"
            f'    Source(name="xwayland", version=XWAYLAND_VERSION, sha256="{SHA_NATIVE_YOUNG}"),\n'
            f'    Source(name="libxcvt", version="0.1.3", sha256="{SHA_NATIVE_OLD}"),\n'
            f'    Source(name="libfontenc", version="1.1.99", sha256="{SHA_NATIVE_UNDATED}"),\n'
            ")\n"
        )
        xserver_html = (
            b'<tr><td><a href="xwayland-24.1.15.tar.xz">xwayland-24.1.15.tar.xz</a></td>'
            b"<td>2026-11-20 10:00</td></tr>"
        )
        lib_html = (
            b'<tr><td><a href="libxcvt-0.1.3.tar.xz">libxcvt-0.1.3.tar.xz</a></td>'
            b"<td>2024-01-01 00:00</td></tr>"
        )
        records = FakeRecords(
            urls={
                "https://xorg.freedesktop.org/archive/individual/xserver/": xserver_html,
                "https://xorg.freedesktop.org/archive/individual/lib/": lib_html,
            }
        )
        result = landing_dependencies.judge_document(
            {
                "schema": 1,
                "now": "2026-12-04T12:00:00Z",
                "freshness_script": _freshness_script(
                    ("xwayland", "24.1.15", "Fixes X.Org CVEs.", "native"),
                    ("libfontenc", "1.1.99", "Listed undated native pin.", "native"),
                ),
                "xwayland_recipe": recipe,
                "lockfiles": [],
            },
            records=records,
            standing_source=crate_standing.FixedStanding.everything_established(),
        )
        self.assertEqual(result["refusals"], [])
        by_name = {item["name"]: item for item in result["releases"]}
        self.assertEqual(set(by_name), {"xwayland", "libfontenc"})
        self.assertEqual(by_name["xwayland"]["ecosystem"], "native")
        self.assertEqual(by_name["xwayland"]["eligible_date"], "2026-12-20")
        self.assertTrue(by_name["xwayland"]["listed"])
        self.assertEqual(by_name["libfontenc"]["ecosystem"], "native")
        self.assertIsNone(by_name["libfontenc"]["eligible_date"])
        self.assertTrue(by_name["libfontenc"]["listed"])
        # A listed release's reason is the list's entry alone; the card states
        # the missing date in SeedDesk's own words.
        self.assertEqual(by_name["libfontenc"]["reason"], "Listed undated native pin.")
        self.assertNotIn("did not date", by_name["libfontenc"]["reason"])

    def test_git_source_in_lockfile_is_refused(self) -> None:
        lock = _lockfile(("evil", "0.1.0", "git+https://example.invalid/evil.git#abcdef", ""))
        result = landing_dependencies.judge_document(
            {
                "schema": 1,
                "now": "2026-12-04T12:00:00Z",
                "freshness_script": _freshness_script(),
                "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
            },
            records=FakeRecords(),
            standing_source=crate_standing.FixedStanding.everything_established(),
        )
        self.assertEqual(result["releases"], [])
        self.assertEqual(len(result["refusals"]), 1)
        self.assertIn("crates.io registry dependencies", result["refusals"][0])

    def test_unestablished_crates_declared_undeclared_and_asset_repo(self) -> None:
        seeddesk_lock = _lockfile(
            ("small-declared", "0.1.0", dependency_security.CRATES_IO_SOURCE, SHA_A),
            ("small-undeclared", "0.2.0", dependency_security.CRATES_IO_SOURCE, SHA_B),
        )
        repo_lock = _lockfile(
            ("repo-only", "0.5.0", dependency_security.CRATES_IO_SOURCE, SHA_C),
        )
        records = FakeRecords(
            index={
                "small-declared": _index_line("small-declared", "0.1.0", SHA_A, "2025-01-01T00:00:00Z"),
                "small-undeclared": _index_line("small-undeclared", "0.2.0", SHA_B, "2025-01-01T00:00:00Z"),
                "repo-only": _index_line("repo-only", "0.5.0", SHA_C, "2025-01-01T00:00:00Z"),
            }
        )
        standing = _standing_table(
            {
                "small-declared": crate_standing.Verdict("", date(2026, 10, 1), 1200, 0),
                "small-undeclared": crate_standing.Verdict("", date(2026, 11, 1), 40, 0),
                "repo-only": crate_standing.Verdict("", date(2026, 9, 1), 500, 1),
            }
        )
        seeddesk_audit = (
            '[[audits.small-declared]]\n'
            'who = "Maintainer"\n'
            'criteria = "safe-to-deploy"\n'
            'version = "0.1.0"\n'
            'notes = "Reviewed in full."\n'
        )
        repo_audit = (
            '[[audits.repo-only]]\n'
            'who = "Maintainer"\n'
            'criteria = "safe-to-run"\n'
            'version = "0.5.0"\n'
            'notes = "Repository app helper."\n'
        )
        result = landing_dependencies.judge_document(
            {
                "schema": 1,
                "now": "2026-12-04T12:00:00Z",
                "freshness_script": _freshness_script(),
                "seeddesk_audits": [{"source": "supply-chain/audits.toml", "content": seeddesk_audit}],
                "repository_audits": {
                    "sampleapp": [{"source": "sampleapp/supply-chain/audits.toml", "content": repo_audit}]
                },
                "lockfiles": [
                    {"source": "Cargo.lock", "scope": "seeddesk", "content": seeddesk_lock},
                    {"source": "sampleapp/Cargo.lock", "scope": "repository", "repository": "sampleapp", "content": repo_lock},
                ],
            },
            records=records,
            standing_source=standing,
        )
        self.assertEqual(result["refusals"], [])
        by_name = {item["name"]: item for item in result["releases"]}
        self.assertEqual(set(by_name), {"small-declared", "small-undeclared", "repo-only"})
        self.assertTrue(by_name["small-declared"]["listed"])
        self.assertEqual(by_name["small-declared"]["criteria"], ["safe-to-deploy"])
        # SeedDesk's shortfall alone: the declaration's notes are the change's
        # words, never SeedDesk's.
        self.assertTrue(
            by_name["small-declared"]["reason"].startswith("Not established on crates.io: "),
            by_name["small-declared"]["reason"],
        )
        self.assertNotIn("The chat must add", by_name["small-declared"]["reason"])
        self.assertNotIn("Reviewed in full.", by_name["small-declared"]["reason"])
        self.assertNotIn("Repository app helper.", by_name["repo-only"]["reason"])
        self.assertFalse(by_name["small-undeclared"]["listed"])
        self.assertEqual(by_name["small-undeclared"]["criteria"], [])
        self.assertIn("supply-chain/audits.toml", by_name["small-undeclared"]["reason"])
        self.assertTrue(by_name["repo-only"]["listed"])
        self.assertEqual(by_name["repo-only"]["criteria"], ["safe-to-run"])

    def test_asset_repository_policy_false_skipped_only_when_both_base_and_head_say_false(self) -> None:
        lock = _lockfile(("fresh", "0.1.0", dependency_security.CRATES_IO_SOURCE, SHA_A))
        records = FakeRecords(
            index={"fresh": _index_line("fresh", "0.1.0", SHA_A, "2026-11-28T00:00:00Z")}
        )
        base_doc = {
            "schema": 1,
            "now": "2026-12-04T12:00:00Z",
            "freshness_script": _freshness_script(),
            "lockfiles": [
                {"source": "ext/Cargo.lock", "scope": "repository", "repository": "ext", "content": lock}
            ],
        }
        skipped = landing_dependencies.judge_document(
            {
                **base_doc,
                "repository_settings": {
                    "ext": {"base": "dependency_policy = false\n", "head": "dependency_policy = false\n"}
                },
            },
            records=FakeRecords(),
            standing_source=crate_standing.FixedStanding.everything_established(),
        )
        self.assertEqual(skipped, {"schema": 1, "releases": [], "refusals": []})

        # Base is true (or absent) and head turns it false -> NOT skipped!
        not_skipped = landing_dependencies.judge_document(
            {
                **base_doc,
                "repository_settings": {
                    "ext": {"base": None, "head": "dependency_policy = false\n"}
                },
            },
            records=records,
            standing_source=crate_standing.FixedStanding.everything_established(),
        )
        self.assertEqual(len(not_skipped["releases"]), 1)
        self.assertEqual(not_skipped["releases"][0]["name"], "fresh")

    def test_network_error_names_failing_release(self) -> None:
        lock = _lockfile(("offline-crate", "1.2.3", dependency_security.CRATES_IO_SOURCE, SHA_A))
        records = FakeRecords(
            index={"offline-crate": dependency_security.PublicRecordUnavailable("connection refused")}
        )
        with self.assertRaises(landing_dependencies.JudgeUnavailable) as context:
            landing_dependencies.judge_document(
                {
                    "schema": 1,
                    "now": "2026-12-04T12:00:00Z",
                    "freshness_script": _freshness_script(),
                    "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
                },
                records=records,
                standing_source=crate_standing.FixedStanding.everything_established(),
            )
        self.assertIn("offline-crate 1.2.3", str(context.exception))

    def test_cli_isolated_mode_round_trip(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            temp = Path(directory)
            cache_path = temp / "dates.json"
            atomic_file.write_text(
                cache_path,
                json.dumps(
                    {
                        "schema": landing_dependencies.DATE_CACHE_SCHEMA,
                        "dates": {
                            json.dumps(["crates.io", "demo-young", "0.1.0", SHA_A], separators=(",", ":")):
                            "2026-11-28T00:00:00Z"
                        },
                    }
                ),
                encoding="utf-8",
            )
            supplied_path = temp / "standing.json.gz"
            table = crate_standing.StandingTable(
                {"demo-young": crate_standing.Verdict("dependents", date(2020, 1, 1), 200_000, 10)},
                dump_time=datetime(2026, 12, 3, 0, 0, 0, tzinfo=timezone.utc),
            )
            atomic_file.write_bytes(supplied_path, crate_standing.supplied(table, ["demo-young"]))
            lock = _lockfile(("demo-young", "0.1.0", dependency_security.CRATES_IO_SOURCE, SHA_A))
            payload = json.dumps(
                {
                    "schema": 1,
                    "now": "2026-12-04T12:00:00Z",
                    "date_cache_path": str(cache_path),
                    "records_directory": str(temp / "dependency-records"),
                    "standing_supplied": str(supplied_path),
                    "freshness_script": _freshness_script(
                        ("demo-young", "0.1.0", "Security release.", "crates.io")
                    ),
                    "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
                }
            )
            completed = subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPTS_DIR / "landing_dependencies.py")],
                input=payload,
                text=True,
                capture_output=True,
                env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"},
                check=False,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            answer = json.loads(completed.stdout)
            self.assertEqual(len(answer["releases"]), 1)
            self.assertEqual(answer["releases"][0]["name"], "demo-young")
            self.assertTrue(answer["releases"][0]["listed"])
            self.assertEqual(answer["releases"][0]["eligible_date"], "2026-12-28")


def _private_directory(path: Path) -> Path:
    missing = [ancestor for ancestor in (path, *path.parents) if not ancestor.exists()]
    for ancestor in reversed(missing):
        ancestor.mkdir(mode=0o700)
    return path


def _plant_table(directory: Path, verdicts: dict[str, crate_standing.Verdict], now: datetime) -> None:
    table = crate_standing.StandingTable(verdicts, dump_time=now - timedelta(days=1))
    atomic_file.write_bytes(directory / crate_standing.TABLE_FILENAME, table.to_bytes(), permissions=0o600)
    atomic_file.write_bytes(directory / crate_standing.STATE_FILENAME, json.dumps({
        "schema": 1, "checked": now.strftime("%Y-%m-%dT%H:%M:%SZ"), "last_modified": None,
    }).encode(), permissions=0o600)


class PrivateRecordsTests(unittest.TestCase):
    """The landing judgement reads only its own records and the host-only table."""

    NOW = datetime(2026, 12, 4, 12, 0, 0, tzinfo=timezone.utc)

    def test_without_records_directory_or_records_the_judge_refuses(self) -> None:
        with self.assertRaisesRegex(ValueError, "records_directory is required"):
            landing_dependencies.judge_document({
                "schema": 1, "now": "2026-12-04T12:00:00Z", "freshness_script": _freshness_script(),
                "lockfiles": [],
            })

    def test_the_judge_never_reads_the_shared_store_or_its_table(self) -> None:
        now = self.NOW
        epoch = now.timestamp()
        established = crate_standing.Verdict("dependents", date(2020, 1, 1), 200_000, 10)
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            shared = _private_directory(home / "shared/.cache/seeddesk/dependency-records") / "v1"
            private = _private_directory(home / "manager-state") / "dependency-records"
            published = _private_directory(home / "host" / crate_standing.PUBLISHED_RELATIVE)
            store = functools.partial(dependency_record_cache.GlobalRecordCache, clock=lambda: epoch)
            url = f"{dependency_security.CRATES_IO_INDEX}/{dependency_security.sparse_index_path('planted')}"
            key = dependency_record_cache.GlobalRecordCache.key(
                dependency_security.PublicRecordCache.key("GET", url, None))
            with mock.patch.object(dependency_record_cache, "default_directory", return_value=shared):
                store().store(key, _index_line("planted", "1.0.0", SHA_A,
                                               (now - timedelta(days=60)).strftime("%Y-%m-%dT%H:%M:%SZ")))
                shared_table = shared / "crate-standing"
                shared_table.mkdir(mode=0o700)
                _plant_table(shared_table, {"planted": established, "other": established}, now)
            store(private).store(key, _index_line("planted", "1.0.0", SHA_A,
                                                  (now - timedelta(days=5)).strftime("%Y-%m-%dT%H:%M:%SZ")))
            _plant_table(_private_directory(published / crate_standing.PUBLISHED_TABLE_DIRECTORY),
                         {"other": established}, now)

            opened: list[str] = []
            looked_up: list[str] = []
            read: list[Path] = []
            original_read = crate_standing._read_private

            def refuse_open(request, **kwargs):
                opened.append(getattr(request, "full_url", str(request)))
                raise AssertionError("the judge reached the network")

            def refuse_lookup(host, *args, **kwargs):
                looked_up.append(str(host))
                raise AssertionError("the judge resolved a host name")

            def reading(path, maximum):
                read.append(Path(path))
                return original_read(path, maximum)

            lock = _lockfile(("planted", "1.0.0", dependency_security.CRATES_IO_SOURCE, SHA_A))
            with mock.patch.object(dependency_record_cache, "default_directory", return_value=shared), \
                    mock.patch.object(crate_standing, "published_directory", return_value=published), \
                    mock.patch.object(landing_dependencies, "GlobalRecordCache", store), \
                    mock.patch.object(dependency_security, "urlopen", side_effect=refuse_open), \
                    mock.patch.object(socket, "getaddrinfo", side_effect=refuse_lookup), \
                    mock.patch.object(crate_standing, "_read_private", side_effect=reading), \
                    mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop(crate_standing.SUPPLIED_ENVIRONMENT, None)
                result = landing_dependencies.judge_document({
                    "schema": 1,
                    "now": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
                    "records_directory": str(private),
                    "freshness_script": _freshness_script(),
                    "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
                })
            self.assertEqual(opened, [])
            self.assertEqual(looked_up, [])
            self.assertEqual(result["refusals"], [])
            self.assertEqual(sorted((item["kind"], item["name"]) for item in result["releases"]),
                             [("unestablished_crate", "planted"), ("young_release", "planted")])
            self.assertTrue(read)
            for path in read:
                self.assertFalse(path.is_relative_to(shared), path)
            self.assertIn(published / crate_standing.PUBLISHED_TABLE_DIRECTORY / crate_standing.TABLE_FILENAME,
                          read)

    def test_a_date_cache_of_the_earlier_schema_is_read_again_once(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            cache_path = Path(directory) / "dates.json"
            key = json.dumps(["crates.io", "kept", "0.1.0", SHA_A], separators=(",", ":"))
            atomic_file.write_text(cache_path, json.dumps({"schema": 1, "dates": {key: "2025-01-01T00:00:00Z"}}),
                                   encoding="utf-8")
            records = FakeRecords(index={"kept": _index_line("kept", "0.1.0", SHA_A, "2026-11-30T00:00:00Z")})
            lock = _lockfile(("kept", "0.1.0", dependency_security.CRATES_IO_SOURCE, SHA_A))
            result = landing_dependencies.judge_document(
                {
                    "schema": 1,
                    "now": "2026-12-04T12:00:00Z",
                    "date_cache_path": str(cache_path),
                    "freshness_script": _freshness_script(),
                    "lockfiles": [{"source": "Cargo.lock", "scope": "seeddesk", "content": lock}],
                },
                records=records,
                standing_source=crate_standing.FixedStanding.everything_established(),
            )
            self.assertEqual(records.index_calls, ["kept"])
            self.assertEqual([item["name"] for item in result["releases"]], ["kept"])
            saved = json.loads(cache_path.read_text(encoding="utf-8"))
            self.assertEqual(saved["schema"], 2)
            self.assertEqual(saved["dates"], {key: "2026-11-30T00:00:00Z"})


if __name__ == "__main__":
    unittest.main()
