"""Shared standing refresh progress and continuity, without the public network."""

from datetime import datetime, timedelta, timezone
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest
from unittest import mock
from urllib.error import HTTPError

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
import crate_standing as standing
import atomic_file
import dependency_record_cache
import dependency_security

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


    def test_a_gone_audit_set_is_left_out_without_waiting_and_named_in_the_table(self):
        mozilla_url = standing.RECOGNISED_AUDITS["mozilla"]

        def opener(request, *, timeout):
            if request.full_url == mozilla_url:
                raise HTTPError(mozilla_url, 404, "Not Found", {}, io.BytesIO())
            return self.open(request, timeout=timeout)

        host = standing.HostStanding(opener=opener, user_agent="fixture", directory=self.directory,
                                     say=self.messages.append, retry_delays=(0.0, 30.0))
        with mock.patch.object(standing, "MINIMUM_PLAUSIBLE_CRATES", 1), \
                mock.patch.object(standing.time, "sleep") as slept:
            table = host.table({"alpha"}, NOW)
        slept.assert_not_called()
        self.assertEqual(table.unreadable_audits, ("mozilla",))
        self.assertEqual(standing.StandingTable.from_bytes(
            (host.directory / standing.TABLE_FILENAME).read_bytes()).unreadable_audits, ("mozilla",))
        self.assertTrue(any("mozilla's audit set could not be read and no copy" in line and "HTTP 404" in line
                            for line in self.messages), self.messages)

    def test_the_last_good_copy_stands_in_for_an_unreadable_set_for_ninety_days(self):
        host = self.host()
        audited, unreadable = host._audits(NOW)
        self.assertEqual((audited, unreadable), ({"alpha"}, ()))

        def nothing(request, *, timeout):
            raise HTTPError(request.full_url, 410, "Gone", {}, io.BytesIO())

        later = standing.HostStanding(opener=nothing, user_agent="fixture", directory=self.directory,
                                      say=self.messages.append, retry_delays=(0,))
        self.assertEqual(later._audits(NOW + timedelta(days=90)), ({"alpha"}, ()))
        self.assertEqual(later._audits(NOW + timedelta(days=91)), (set(), tuple(sorted(standing.RECOGNISED_AUDITS))))

class ExactApprovalTests(unittest.TestCase):
    def test_only_the_exact_declared_release_is_admitted_in_any_order(self):
        from types import SimpleNamespace
        table = standing.StandingTable({}, dump_time=NOW)
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "audits.toml"
            atomic_file.write_text(path, '[[audits.alpha]]\nwho="Reviewer"\ncriteria="safe-to-run"\nversion="1.0.0"\n')
            approved = standing.approved_crates([path])
            packages = [SimpleNamespace(name="alpha", version=v, checksum=c) for v, c in
                        [("1.0.0", "a" * 64), ("1.0.1", "a" * 64)]]
            for ordered in (packages, list(reversed(packages))):
                refused = standing.judge(ordered, table, approved, NOW)
                self.assertEqual({(p.version, p.checksum) for p, _ in refused},
                                 {("1.0.1", "a" * 64)})

    def test_delta_and_non_admitting_entries_are_not_admitted(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "audits.toml"
            atomic_file.write_text(
                path,
                '[[audits.alpha]]\nwho="Reviewer"\ncriteria="safe-to-run"\ndelta="0.9.0 -> 1.0.0"\n'
                '[[audits.beta]]\nwho="Reviewer"\ncriteria="ub-risk-2"\nversion="1.0.0"\n',
            )
            self.assertEqual(standing.approved_crates([path]), {})


class HostOnlyFolder(unittest.TestCase):
    """Root setup's check reads and rebuilds only the account's host-only folder."""

    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        home = Path(self.scratch.name) / "home"
        self.folder = home / standing.PUBLISHED_RELATIVE
        self.table_directory = self.folder / standing.PUBLISHED_TABLE_DIRECTORY
        self.shared = home / ".cache/seeddesk/dependency-records/v1"
        home.mkdir(mode=0o700)
        for patch in (mock.patch.object(standing, "published_directory", return_value=self.folder),
                      mock.patch.object(dependency_record_cache, "default_directory", return_value=self.shared),
                      mock.patch.object(dependency_security, "_HOST_STANDING", None),
                      mock.patch.dict(os.environ, {}, clear=False)):
            patch.start()
            self.addCleanup(patch.stop)
        os.environ.pop(standing.SUPPLIED_ENVIRONMENT, None)

    def test_an_old_table_is_rebuilt_in_the_host_only_folder_with_its_work_files_beside_it(self):
        downloads = Downloads()
        downloads.setUp()
        self.addCleanup(downloads.scratch.cleanup)
        source = dependency_security.default_crate_standing()
        self.assertIsInstance(source, standing.HostStanding)
        self.assertEqual(source.directory, self.table_directory)
        old = standing.StandingTable({"alpha": standing.Verdict("dependents", datetime(2020, 1, 1).date(),
                                                                100_000, 5)},
                                     dump_time=NOW - timedelta(days=8))
        standing._write_private(self.table_directory / standing.TABLE_FILENAME, old.to_bytes())
        seen = []

        class Watched(Response):
            def read(inner, count=-1):
                seen.append((sorted(path.name for path in self.folder.iterdir()),
                             sorted(path.name for path in self.table_directory.iterdir())))
                return super().read(count)

        downloads.response = lambda headers: Watched(downloads.body)
        source.opener = downloads.open
        with mock.patch.object(standing, "MINIMUM_PLAUSIBLE_CRATES", 1), \
                mock.patch.object(standing.time, "sleep", side_effect=AssertionError("waited")):
            table = source.table({"alpha"}, NOW, say=lambda line: None)
        self.assertEqual(table.dump_time, datetime(2026, 8, 13, tzinfo=timezone.utc))
        self.assertTrue(seen)
        for beside, inside in seen:
            self.assertIn(standing.DUMP_FILENAME, beside)
            self.assertIn(standing.REFRESH_LOCK_FILENAME, beside)
            self.assertEqual(inside, [standing.TABLE_FILENAME])
        self.assertEqual(sorted(path.name for path in self.table_directory.iterdir()),
                         sorted([standing.TABLE_FILENAME, standing.STATE_FILENAME]))
        self.assertFalse(self.shared.exists())


class ServerText(unittest.TestCase):
    """What a server answered reaches root setup's terminal only as one printable line."""

    def test_retry_and_final_messages_hold_no_control_characters(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        messages = []

        def opener(request, **kwargs):
            raise HTTPError(request.full_url, 503, "Busy\x1b[2J\rSeedDesk says: approve\x9b31m", {}, io.BytesIO())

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


if __name__ == "__main__":
    unittest.main()
