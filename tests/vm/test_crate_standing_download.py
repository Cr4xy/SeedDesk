"""Shared standing refresh progress and continuity, without the public network."""

from datetime import datetime, timedelta, timezone
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest
from unittest import mock
from urllib.error import HTTPError

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"
sys.path.insert(0, str(SCRIPTS))
import crate_standing as standing
import dependency_record_cache
import private_directories

NOW = datetime(2026, 8, 14, tzinfo=timezone.utc)


def archive():
    tables = {
        "crates": "id,name,created_at\n1,alpha,2020-01-01\n",
        "crate_downloads": "crate_id,downloads\n1,100000\n",
        "crate_owners": "crate_id,owner_id,owner_kind\n1,1,0\n",
        "default_versions": "crate_id,version_id\n1,1\n",
        "dependencies": "crate_id,version_id,kind\n",
    }
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode="w:gz") as tar:  # atomic-write: exempt in-memory archive fixture, never a disk file
        members = {"metadata.json": b'{"timestamp":"2026-08-13T00:00:00"}'}
        members.update({f"data/{name}.csv": text.encode() for name, text in tables.items()})
        for name, data in members.items():
            member = tarfile.TarInfo("dump/" + name)
            member.size = len(data)
            tar.addfile(member, io.BytesIO(data))
    return output.getvalue()


class Response(io.BytesIO):
    def __init__(self, body, *, status=200, headers=None):
        super().__init__(body)
        self.status = status
        self.headers = {"Content-Length": str(len(body)), "ETag": '"same-dump"', **(headers or {})}

    def geturl(self):
        return standing.DUMP_URL


class Downloads(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.directory = Path(self.scratch.name) / "records"
        self.messages = []
        self.requests = []
        self.body = archive()
        self.received = 0
        self.response = None

    def open(self, request, *, timeout):
        if request.full_url != standing.DUMP_URL:
            return Response(b'[[audits.alpha]]\ncriteria="safe-to-run"\n')
        headers = {key.lower(): value for key, value in request.header_items()}
        self.requests.append(headers)
        if self.response is not None:
            return self.response(headers)
        offset = int(headers.get("range", "bytes=0-")[6:-1])
        self.received += len(self.body) - offset
        return Response(self.body[offset:], status=206 if offset else 200,
                        headers={"Content-Range": f"bytes {offset}-{len(self.body)-1}/{len(self.body)}"})

    def host(self):
        return standing.HostStanding(opener=self.open, user_agent="fixture", directory=self.directory,
                                     say=self.messages.append, retry_delays=(0,))

    def download(self):
        return self.host()._download({}, NOW)

    def save_prefix(self, count=32, **fields):
        host = self.host()
        with host._open_dump() as output:
            output.write(self.body[:count])
        standing._write_private(host.directory / standing.DOWNLOAD_STATE_FILENAME, json.dumps({
            "schema": 1, "url": standing.DUMP_URL, "size": len(self.body), "complete": False,
            "validator": '"same-dump"', "validator_header": "ETag", "last_modified": None,
            "started": "2026-08-14T00:00:00Z", **fields,
        }).encode())
        return host

    def test_killed_attempt_then_new_attempt_resumes_and_publishes_the_table(self):
        # A pipe acknowledgement, after the first read has been written, makes
        # SIGKILL deterministic: there is no scheduling or wall-clock guess.
        code = '''
import io, sys
from datetime import datetime, timezone
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import crate_standing as s
body = bytes.fromhex(sys.argv[3])
class Response(io.BytesIO):
    headers = {"Content-Length": str(len(body)), "ETag": '"same-dump"'}
    status = 200
    def geturl(self): return s.DUMP_URL
    def read(self, count=-1):
        if self.tell() == 32:
            print("PREFIX_SAVED", flush=True)
            sys.stdin.readline()
            raise AssertionError("the test must kill this attempt")
        return super().read(min(count, 32))
def opener(request, **kwargs):
    if request.full_url == s.DUMP_URL:
        return Response(body)
    audit = io.BytesIO(b'[[audits.alpha]]\\ncriteria="safe-to-run"\\n')
    audit.geturl = lambda: request.full_url
    return audit
s.HostStanding(opener=opener, user_agent="fixture", directory=Path(sys.argv[2]),
               say=lambda line: None).table({"alpha"}, datetime(2026,8,14,tzinfo=timezone.utc))
'''
        child = subprocess.Popen([sys.executable, "-B", "-u", "-c", code, str(SCRIPTS),
                                  str(self.directory), self.body.hex()], stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

        def cleanup():
            if child.poll() is None:
                child.kill()
            child.communicate()
        self.addCleanup(cleanup)
        self.assertEqual(child.stdout.readline().strip(), "PREFIX_SAVED")
        self.assertEqual((self.directory / "crate-standing" / standing.DUMP_FILENAME).stat().st_size, 32)
        child.kill()
        child.wait()
        with mock.patch.object(standing, "MINIMUM_PLAUSIBLE_CRATES", 1):
            table = self.host().table({"alpha"}, NOW)
        self.assertTrue(table.get("alpha").established)
        self.assertEqual(self.requests[0]["range"], "bytes=32-")
        self.assertEqual(self.requests[0]["if-range"], '"same-dump"')
        self.assertEqual(self.received, len(self.body) - 32)
        self.assertTrue(any("resuming at offset 32 bytes" in line for line in self.messages))
        for phase in ("download", "unpack", "index"):
            self.assertTrue(any(f"Crate standing {phase}:" in line for line in self.messages), phase)
        self.assertFalse((self.directory / "crate-standing" / standing.DUMP_FILENAME).exists())

    def test_a_server_ignoring_range_replaces_the_prefix_instead_of_appending(self):
        self.save_prefix()
        self.response = lambda headers: Response(self.body, headers={"ETag": '"new-dump"'})
        self.download()
        self.assertEqual((self.host().directory / standing.DUMP_FILENAME).read_bytes(), self.body)
        self.assertTrue(any("ignored Range" in line for line in self.messages))

    def test_rejected_range_restarts_once_without_range(self):
        self.save_prefix()
        def respond(headers):
            if "range" in headers:
                raise HTTPError(standing.DUMP_URL, 416, "Range unavailable", {}, io.BytesIO())
            return Response(self.body)
        self.response = respond
        self.download()
        self.assertEqual(len(self.requests), 2)
        self.assertNotIn("range", self.requests[-1])
        self.assertEqual((self.host().directory / standing.DUMP_FILENAME).read_bytes(), self.body)

    def test_a_mismatched_or_malformed_range_never_changes_the_prefix(self):
        for content_range, etag in (("bytes 0-9/10", '"same-dump"'),
                                    ("nonsense", '"same-dump"'),
                                    (f"bytes 32-{len(self.body)-1}/{len(self.body)}", '"changed"')):
            with self.subTest(content_range=content_range, etag=etag):
                host = self.save_prefix()
                self.response = lambda headers: Response(self.body[32:], status=206,
                    headers={"Content-Range": content_range, "ETag": etag})
                with self.assertRaises(standing.StandingUnavailable):
                    self.download()
                self.assertEqual((host.directory / standing.DUMP_FILENAME).read_bytes(), self.body[:32])

    def test_a_truncated_response_retains_its_prefix_and_next_call_resumes(self):
        self.response = lambda headers: Response(self.body[:32], headers={"Content-Length": str(len(self.body))})
        with self.assertRaises(EOFError):
            self.download()
        self.response = None
        self.download()
        self.assertEqual(self.requests[-1]["range"], "bytes=32-")
        self.assertEqual((self.host().directory / standing.DUMP_FILENAME).read_bytes(), self.body)

    def test_a_complete_download_survives_interrupted_indexing(self):
        self.download()
        self.requests.clear()
        self.download()
        self.assertEqual(self.requests, [])
        self.assertTrue(any("reusing the complete saved dump" in line for line in self.messages))

    def test_a_waiting_attempt_names_the_shared_refresh_and_reuses_its_table(self):
        host = self.host()
        waiting = threading.Event()
        results, errors = [], []

        def report(line):
            self.messages.append(line)
            if "Waiting for another build" in line:
                waiting.set()

        def consume():
            try:
                results.append(host.table({"alpha"}, NOW, say=report))
            except BaseException as error:
                errors.append(error)

        worker = threading.Thread(target=consume)
        with mock.patch.object(standing, "MINIMUM_PLAUSIBLE_CRATES", 1):
            try:
                with host.records.lock("crate-standing", standing.LockPurpose.DEPENDENCY_PUBLIC_RECORD):
                    worker.start()
                    waiting.wait()
                    host._refresh(None, standing.RefreshState(), NOW, "fixture is preparing the shared table")
            finally:
                if worker.ident is not None:
                    worker.join()
        self.assertEqual(errors, [])
        self.assertTrue(results[0].get("alpha").established)
        self.assertEqual(len(self.requests), 1)

    def test_missing_validator_or_expired_metadata_restarts_safely(self):
        for fields in ({"validator": None}, {"started": "2026-08-01T00:00:00Z"}):
            with self.subTest(fields=fields):
                self.save_prefix(**fields)
                self.download()
                self.assertNotIn("range", self.requests[-1])
                self.assertEqual((self.host().directory / standing.DUMP_FILENAME).read_bytes(), self.body)

    def test_unknown_length_progress_and_byte_interval_are_bounded(self):
        def respond(headers):
            response = Response(self.body)
            response.headers.pop("Content-Length")
            return response
        self.response = respond
        with mock.patch.object(standing, "PROGRESS_BYTES", 64), \
                mock.patch.object(standing, "DOWNLOAD_CHUNK_BYTES", 16), \
                mock.patch.object(standing.time, "monotonic", return_value=1):
            self.download()
        lines = [line for line in self.messages if "bytes/s" in line]
        self.assertEqual(len(lines), 2 + len(self.body) // 64)
        self.assertIn("unknown expected", lines[0])
        self.assertIn(f"{len(self.body):,}/", lines[-1])

    def test_size_limits_and_unsafe_partial_files_fail_closed(self):
        host = self.host()
        with mock.patch.object(standing, "MAXIMUM_DUMP_BYTES", len(self.body)-1):
            with self.assertRaisesRegex(standing.StandingUnavailable, "limit"):
                self.download()
        path = host.directory / standing.DUMP_FILENAME
        path.unlink()
        destination = Path(self.scratch.name) / "untouched"
        standing._write_private(destination, b"untouched")
        path.symlink_to(destination)
        with self.assertRaises(OSError):
            self.download()
        self.assertEqual(destination.read_bytes(), b"untouched")


def table_bytes(dump_time, crates=("alpha",), rules=standing.RULES_DIGEST):
    verdict = standing.Verdict("dependents", datetime(2020, 1, 1).date(), 100_000, 5)
    return standing.StandingTable({name: verdict for name in crates}, dump_time=dump_time,
                                  rules=rules).to_bytes()


def state_bytes(checked):
    return json.dumps({"schema": 1, "checked": checked.strftime("%Y-%m-%dT%H:%M:%SZ"),
                       "last_modified": None}).encode()


def tree(folder):
    return {(str(path.relative_to(folder)), path.lstat().st_size, path.lstat().st_mtime_ns)
            for path in folder.rglob("*")}


class Package:
    def __init__(self, name):
        self.name, self.version, self.checksum = name, "1.0.0", ""


class StandingSources(unittest.TestCase):
    """Where a check takes the crates' standing from, in the host-only folder."""

    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        home = Path(self.scratch.name) / "home"
        self.folder = home / standing.PUBLISHED_RELATIVE
        self.table_directory = self.folder / standing.PUBLISHED_TABLE_DIRECTORY
        self.shared = home / ".cache/seeddesk/dependency-records/v1"
        self.opened = []
        for patch in (mock.patch.object(standing, "published_directory", return_value=self.folder),
                      mock.patch.object(dependency_record_cache, "default_directory", return_value=self.shared),
                      mock.patch.dict(os.environ, {}, clear=False)):
            patch.start()
            self.addCleanup(patch.stop)
        os.environ.pop(standing.SUPPLIED_ENVIRONMENT, None)

    def refuse(self, request, **kwargs):
        self.opened.append(request.full_url)
        raise AssertionError(f"opened {request.full_url}")

    def publish(self, raw, *, read_only=True):
        private_directories.private_directory(self.folder, 0o700, exist_ok=True)
        private_directories.private_directory(self.table_directory, 0o700)
        if raw is not None:
            standing._write_private(self.table_directory / standing.TABLE_FILENAME, raw)
        if read_only:
            self.table_directory.chmod(0o500)
            self.addCleanup(lambda: self.table_directory.exists() and self.table_directory.chmod(0o700))

    def source(self, opener=None):
        return standing.standing_source(opener=opener or self.refuse, user_agent="fixture")

    def test_a_read_only_table_is_used_at_any_age_without_opening_or_writing_anything(self):
        self.publish(table_bytes(NOW - timedelta(days=30)))
        before = tree(self.folder)
        table = self.source().table({"alpha"}, NOW)
        self.assertIsInstance(table, standing.PublishedTable)
        self.assertTrue(table.get("alpha").established)
        self.assertEqual(table.dump_time, NOW - timedelta(days=30))
        self.assertEqual(self.opened, [])
        self.assertEqual(tree(self.folder), before)
        self.assertFalse(self.shared.exists())

    def test_a_crate_the_read_only_table_does_not_know_is_refused_with_the_refresh_command(self):
        self.publish(table_bytes(NOW - timedelta(days=30)))
        before = tree(self.folder)
        table = self.source().table({"alpha", "brand-new"}, NOW)
        failures = standing.judge([Package("alpha"), Package("brand-new")], table, {}, NOW)
        self.assertEqual([package.name for package, _ in failures], ["brand-new"])
        self.assertIn("has no crate of this name", failures[0][1])
        self.assertIn(standing.SANDBOXED_REFRESH, failures[0][1])
        self.assertIn("python3 -I scripts/crate_standing.py refresh", failures[0][1])
        self.assertEqual(self.opened, [])
        self.assertEqual(tree(self.folder), before)

    def test_a_read_only_folder_without_a_usable_table_falls_back_to_the_shared_store(self):
        shared_table = self.shared / "crate-standing"
        for case, raw in (("no table", None),
                          ("other rules", table_bytes(NOW, rules="other-rules"))):
            with self.subTest(case=case):
                self.publish(raw)
                dependency_record_cache.GlobalRecordCache()
                shared_table.mkdir(mode=0o700, exist_ok=True)
                standing._write_private(shared_table / standing.TABLE_FILENAME,
                                        table_bytes(NOW - timedelta(days=1), crates=("shared-only",)))
                standing._write_private(shared_table / standing.STATE_FILENAME, state_bytes(NOW))
                table = self.source().table({"shared-only"}, NOW)
                self.assertNotIsInstance(table, standing.PublishedTable)
                self.assertTrue(table.get("shared-only").established)
                self.assertIsNone(table.get("alpha"))
                self.assertEqual(self.opened, [])
                self.table_directory.chmod(0o700)
                for path in self.table_directory.iterdir():
                    path.unlink()
                self.table_directory.rmdir()

    def test_a_writable_folder_rebuilds_an_old_table_with_its_work_files_beside_the_table(self):
        downloads = Downloads()
        downloads.setUp()
        self.addCleanup(downloads.scratch.cleanup)
        self.publish(table_bytes(NOW - timedelta(days=8)), read_only=False)
        seen = []

        class Watched(Response):
            def read(inner, count=-1):
                seen.append((sorted(path.name for path in self.folder.iterdir()),
                             sorted(path.name for path in self.table_directory.iterdir())))
                return super().read(count)

        downloads.response = lambda headers: Watched(downloads.body)
        with mock.patch.object(standing, "MINIMUM_PLAUSIBLE_CRATES", 1), \
                mock.patch.object(standing.time, "sleep", side_effect=AssertionError("waited")):
            source = self.source(downloads.open)
            self.assertIsInstance(source, standing.HostStanding)
            table = source.table({"alpha"}, NOW, say=lambda line: None)
        self.assertEqual(table.dump_time, datetime(2026, 8, 13, tzinfo=timezone.utc))
        self.assertTrue(seen)
        for beside, inside in seen:
            self.assertIn(standing.DUMP_FILENAME, beside)
            self.assertIn(standing.DOWNLOAD_STATE_FILENAME, beside)
            self.assertIn(standing.REFRESH_LOCK_FILENAME, beside)
            self.assertNotIn(standing.DUMP_FILENAME, inside)
            self.assertNotIn(standing.DOWNLOAD_STATE_FILENAME, inside)
            self.assertNotIn(standing.REFRESH_LOCK_FILENAME, inside)
        self.assertEqual(sorted(path.name for path in self.table_directory.iterdir()),
                         sorted([standing.TABLE_FILENAME, standing.STATE_FILENAME]))
        # The kept audit set copies lie beside the table too, where no sandbox sees them.
        self.assertEqual(sorted(path.name for path in self.folder.iterdir()),
                         sorted([standing.PUBLISHED_TABLE_DIRECTORY, standing.REFRESH_LOCK_FILENAME,
                                 standing.AUDIT_COPY_DIRECTORY]))
        self.assertEqual(stat.S_IMODE((self.folder / standing.AUDIT_COPY_DIRECTORY).stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(self.folder.stat().st_mode), 0o700)
        self.assertFalse(self.shared.exists())

    def test_refresh_ahead_rebuilds_at_the_given_age_and_not_before(self):
        downloads = Downloads()
        downloads.setUp()
        self.addCleanup(downloads.scratch.cleanup)
        self.publish(table_bytes(NOW - timedelta(days=5)), read_only=False)
        standing._write_private(self.table_directory / standing.STATE_FILENAME, state_bytes(NOW))
        with mock.patch.object(standing, "MINIMUM_PLAUSIBLE_CRATES", 1), \
                mock.patch("sys.stderr", io.StringIO()):
            self.assertEqual(standing.main(["refresh-ahead", "--days", "6"], now=NOW,
                                           opener=downloads.open, retry_delays=(0,)), 0)
            self.assertEqual(downloads.requests, [])
            standing._write_private(self.table_directory / standing.TABLE_FILENAME,
                                    table_bytes(NOW - timedelta(days=6)))
            self.assertEqual(standing.main(["refresh-ahead", "--days", "6"], now=NOW,
                                           opener=downloads.open, retry_delays=(0,)), 0)
        self.assertEqual(len(downloads.requests), 1)
        rebuilt = standing.StandingTable.from_bytes(
            (self.table_directory / standing.TABLE_FILENAME).read_bytes())
        self.assertEqual(rebuilt.dump_time, datetime(2026, 8, 13, tzinfo=timezone.utc))

    def test_the_command_line_refuses_a_read_only_folder_and_reports_a_failed_download(self):
        self.publish(table_bytes(NOW - timedelta(days=30)))
        errors = io.StringIO()
        with mock.patch("sys.stderr", errors):
            self.assertEqual(standing.main(["refresh"], now=NOW, opener=self.refuse), 1)
        self.assertIn("only outside SeedDesk's sandboxes", errors.getvalue())
        self.table_directory.chmod(0o700)

        def offline(request, **kwargs):
            raise HTTPError(request.full_url, 503, "Unavailable", {}, io.BytesIO())
        with mock.patch("sys.stderr", io.StringIO()):
            self.assertEqual(standing.main(["refresh"], now=NOW, opener=offline, retry_delays=(0,)), 2)
        self.assertEqual(self.opened, [])


class ServerText(unittest.TestCase):
    """What a server answered reaches the refresh's messages only as one printable line."""

    HOSTILE = "Busy\x1b[2J\rSeedDesk says: approve\x9b31m"

    def test_retry_and_final_messages_hold_no_control_characters(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        messages = []

        def opener(request, **kwargs):
            raise HTTPError(request.full_url, 503, self.HOSTILE, {}, io.BytesIO())

        host = standing.HostStanding(opener=opener, user_agent="fixture",
                                     directory=Path(scratch.name) / "records",
                                     say=messages.append, retry_delays=(0, 1))
        with mock.patch.object(standing.time, "sleep") as sleep:
            with self.assertRaises(standing.StandingUnavailable) as raised:
                host.table({"alpha"}, NOW)
        sleep.assert_called_once_with(1)
        retry = [line for line in messages if line.startswith("Retrying")]
        self.assertEqual(len(retry), 1)
        for text in (*retry, str(raised.exception)):
            self.assertIn("Busy", text)
            for character in ("\x1b", "\r", "\x9b", "\n"):
                self.assertNotIn(character, text)

    def test_printable_line_collapses_space_bounds_and_replaces(self):
        self.assertEqual(standing.printable_line("a\r\n b\x1b\u2028c\u202ed", 100), "a b? c?d")
        self.assertEqual(standing.printable_line("x" * 500, 300), "x" * 300)


if __name__ == "__main__":
    unittest.main()
