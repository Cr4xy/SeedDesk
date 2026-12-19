"""Public-record sharing across independent scans, processes and gate attempts."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
import subprocess
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import dependency_record_cache as cache
import crate_standing
import dependency_security as security
import dependency_updates as updates
from process_scope import _children
from test_dependency_security import FakeTransport, index_record, public_transport, write_project, CHECKSUM
import atomic_file
import private_directories
from directory_watch import wait_until


# No check here is about crate standing: every locked crate counts as
# established, so none may download crates.io's database dump or read the
# host's table (test_dependency_security.py tests the standing itself).
_EVERY_CRATE_ESTABLISHED = mock.patch.object(
    security, "default_crate_standing", crate_standing.FixedStanding.everything_established,
)


def setUpModule():
    _EVERY_CRATE_ESTABLISHED.start()


def tearDownModule():
    _EVERY_CRATE_ESTABLISHED.stop()


def concurrent_reader(directory, ready):
    store = cache.GlobalRecordCache(Path(directory))
    Path(ready).touch()
    if sys.stdin.buffer.read(1) != b"g":
        raise RuntimeError("cache fixture did not start")

    def fetch():
        with (Path(directory) / "fetches").open("a") as stream:
            stream.write("fetch\n")
        return b"public answer"

    if store.get("same request", fetch, lambda body: None) != b"public answer":
        raise RuntimeError("cache fixture received another answer")


class DependencyRecordCacheTests(unittest.TestCase):
    def test_each_lock_is_checked_and_local_success_cannot_extend_public_expiry(self):
        from contextlib import redirect_stderr, redirect_stdout
        from datetime import datetime, timezone
        import io
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            records = root / "public"
            project = root / "project"
            project.mkdir()
            manifest = write_project(project, [("alpha", "1.0.0", CHECKSUM)])
            now = [datetime(2026, 9, 20, tzinfo=timezone.utc).timestamp()]
            store = cache.GlobalRecordCache(records, clock=lambda: now[0], lifetime=lambda: 3600)
            client = security.PublicRecords(shared=store)
            transport = FakeTransport({"alpha": index_record("alpha", "1.0.0")})
            shortcut = root / "success"
            with public_transport(transport), redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                self.assertEqual(security.run_precheck(
                    manifest, shortcut, records=client,
                    now=datetime.fromtimestamp(now[0], timezone.utc)), 0)
                now[0] += 3599
                self.assertEqual(security.run_precheck(
                    manifest, shortcut, records=client,
                    now=datetime.fromtimestamp(now[0], timezone.utc)), 0)
                self.assertEqual(len(transport.calls), 2)
                now[0] += 2
                self.assertFalse(security.cache_is_fresh(
                    shortcut, security.load_lockfile(manifest).digest, security._policy_digest(),
                    datetime.fromtimestamp(now[0], timezone.utc)))
                write_project(project, [("alpha", "1.0.0", "b" * 64)])
                self.assertEqual(security.run_precheck(
                    manifest, shortcut, records=client,
                    now=datetime.fromtimestamp(now[0], timezone.utc)), 1)
                self.assertEqual(len(transport.calls), 4)
                # Another checksum still fails with a completely warm cache.
                self.assertEqual(security.run_precheck(
                    manifest, shortcut, records=client,
                    now=datetime.fromtimestamp(now[0], timezone.utc)), 1)
                self.assertEqual(len(transport.calls), 4)

    def test_expiry_is_assigned_per_fetch_and_never_extended_by_reads(self):
        with tempfile.TemporaryDirectory() as temporary:
            now = [10000.0]
            lifetimes = iter([3600, 7200, 5400])
            store = cache.GlobalRecordCache(Path(temporary), clock=lambda: now[0],
                                           lifetime=lambda: next(lifetimes))
            fetch = mock.Mock(return_value=b"record")
            for name in ("first", "second"):
                store.get(name, fetch, lambda body: None)
            now[0] += 3599
            store.get("first", fetch, lambda body: None)
            self.assertEqual(fetch.call_count, 2)
            now[0] += 1
            store.get("first", fetch, lambda body: None)
            store.get("second", fetch, lambda body: None)
            self.assertEqual(fetch.call_count, 3)
            now[0] = 9999  # A backwards wall clock cannot prolong an answer.
            self.assertIsNone(store.read(store.key("first")))

    def test_independent_processes_fetch_one_shared_answer(self):
        original_children = _children(os.getpid())
        with tempfile.TemporaryDirectory() as temporary:
            program = (
                "import sys; "
                f"sys.path.insert(0, {str(Path(__file__).resolve().parent)!r}); "
                "from test_dependency_record_cache import concurrent_reader; "
                "concurrent_reader(sys.argv[1], sys.argv[2])"
            )
            children = []
            ready = [Path(temporary) / f"ready-{index}" for index in range(6)]
            try:
                for marker in ready:
                    children.append(subprocess.Popen(
                        [sys.executable, "-I", "-B", "-c", program, temporary, str(marker)],
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT, text=False,
                    ))
                def started():
                    self.assertTrue(all(child.poll() is None for child in children),
                                    "a cache reader exited before the shared start")
                    return all(marker.exists() for marker in ready)

                try:
                    wait_until(started, seconds=30, what="cache readers starting",
                               watching=(Path(temporary),), exits=[child.pid for child in children])
                except TimeoutError:
                    self.fail("cache readers did not start")
                for child in children:
                    child.stdin.write(b"g")
                    child.stdin.flush()
                for child in children:
                    output, _ = child.communicate(timeout=30)
                    self.assertEqual(child.returncode, 0, output.decode(errors="replace"))
                self.assertEqual((Path(temporary) / "fetches").read_text(), "fetch\n")
            finally:
                for child in children:
                    if child.poll() is None:
                        child.kill()
                    child.communicate(timeout=30)
        # A helper such as multiprocessing's resource tracker is also a
        # child owned by this fixture, even after all workers have joined.
        self.assertEqual(_children(os.getpid()) - original_children, set())

    def test_failed_and_corrupt_answers_are_refetched(self):
        with tempfile.TemporaryDirectory() as temporary:
            store = cache.GlobalRecordCache(Path(temporary))
            fetch = mock.Mock(side_effect=[OSError("offline"), b"broken", b"{}", b"{}"])
            for exception in (OSError, ValueError):
                with self.assertRaises(exception):
                    store.get("record", fetch, json.loads)
                self.assertIsNone(store.read(store.key("record")))
            self.assertEqual(store.get("record", fetch, json.loads), b"{}")
            path = store.records / store.key("record")
            atomic_file.write_bytes(path, path.read_bytes()[:-1] + b"x")
            self.assertEqual(store.get("record", fetch, json.loads), b"{}")
            self.assertEqual(fetch.call_count, 4)

    def test_cache_bounds_keep_live_records_and_reclaim_expired_ones(self):
        with tempfile.TemporaryDirectory() as temporary:
            now = [10000.0]
            store = cache.GlobalRecordCache(Path(temporary), clock=lambda: now[0], lifetime=lambda: 3600)
            with mock.patch.object(cache, "MAX_ENTRIES", 1):
                store.get("one", lambda: b"1", lambda body: None)
                self.assertEqual(store.get("two", lambda: b"2", lambda body: None), b"2")
                self.assertIsNone(store.read(store.key("two")))
                self.assertEqual(store.read(store.key("one")), b"1")
                now[0] += 3600
                store.get("two", lambda: b"2", lambda body: None)
                self.assertEqual(store.read(store.key("two")), b"2")
                self.assertFalse((store.records / store.key("one")).exists())

    def test_download_limit_is_shared_by_independent_cache_instances(self):
        with tempfile.TemporaryDirectory() as temporary:
            first = cache.GlobalRecordCache(Path(temporary))
            second = cache.GlobalRecordCache(Path(temporary))
            from contextlib import ExitStack, contextmanager
            import threading
            entered = threading.Event()
            refused = set()
            refused_everywhere = threading.Event()
            lock = second.lock

            @contextmanager
            def counted(name, purpose, *, blocking=True):
                with lock(name, purpose, blocking=blocking) as acquired:
                    if not acquired:
                        refused.add(name)
                        if len(refused) == cache.NETWORK_SLOTS:
                            refused_everywhere.set()
                    yield acquired

            second.lock = counted

            def download():
                with second.network_slot():
                    entered.set()

            with ThreadPoolExecutor(max_workers=1) as pool:
                with ExitStack() as stack:
                    for _ in range(cache.NETWORK_SLOTS):
                        stack.enter_context(first.network_slot())
                    future = pool.submit(download)
                    # Every slot refused the second instance while the first
                    # holds them all, and it did not download meanwhile.
                    self.assertTrue(refused_everywhere.wait(10))
                    self.assertFalse(entered.is_set())
                future.result(timeout=10)
                self.assertTrue(entered.is_set())

    def test_scan_and_overlapping_security_checks_share_public_records(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            registry = {name: index_record(name, "1.0.0") for name in ("alpha", "beta", "gamma")}
            transport = FakeTransport(registry)
            from datetime import datetime, timezone
            cutoff = datetime(2026, 8, 1, tzinfo=timezone.utc)

            def client():
                return security.PublicRecords(shared=cache.GlobalRecordCache(directory))

            packages = [security.Package(name, "1.0.0", CHECKSUM) for name in registry]
            with public_transport(transport):
                scan = updates.RegistryCache(cutoff, records=client())
                scan.prefetch(registry)
                for package in packages:
                    self.assertEqual(client().registry_index(package), registry[package.name])
                self.assertEqual(client().osv_query(tuple(packages[:2])), {"results": [{}, {}]})
                self.assertEqual(client().osv_query(tuple(packages[1:])), {"results": [{}, {}]})
                self.assertEqual(client().osv_query(tuple(reversed(packages))), {"results": [{}, {}, {}]})
            self.assertEqual(sum(method == "GET" for method, _, _ in transport.calls), 3)
            batches = [json.loads(payload)["queries"] for method, _, payload in transport.calls
                       if method == "POST"]
            self.assertEqual([[query["package"]["name"] for query in batch] for batch in batches],
                             [["alpha", "beta"], ["gamma"]])

    def test_incomplete_osv_batch_cannot_publish_partial_success(self):
        with tempfile.TemporaryDirectory() as temporary:
            store = cache.GlobalRecordCache(Path(temporary))
            client = security.PublicRecords(shared=store)
            packages = tuple(security.Package(name, "1.0.0", CHECKSUM) for name in ("alpha", "beta"))
            for invalid in (
                b'{"results":[{}, {"next_page_token":"more"}]}',
                b'{"results":[{}, {"error":"unavailable"}]}',
                b'{"results":[{}]}',
                b'{"results":[{}, {"vulns":[{"id":42}]}]}',
            ):
                transport = FakeTransport({}, faults={security.OSV_QUERY_BATCH: [invalid]})
                with public_transport(transport):
                    with self.assertRaises(security.PrecheckError):
                        client.osv_query(packages)
                self.assertEqual(list(store.records.iterdir()), [])
            transport = FakeTransport({})
            with public_transport(transport):
                self.assertEqual(client.osv_query(packages), {"results": [{}, {}]})
            self.assertEqual(transport.count("POST", security.OSV_QUERY_BATCH), 1)

    def test_linked_cache_directory_and_lock_are_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            target = root / "target"
            target.mkdir(mode=0o700)
            link = root / "link"
            link.symlink_to(target)
            with self.assertRaises(RuntimeError):
                cache.GlobalRecordCache(link)
            store = cache.GlobalRecordCache(target)
            stripe = int(store.key("record")[:8], 16) % cache.LOCK_STRIPES
            (store.locks / f"record-{stripe}").symlink_to(root / "victim")
            with self.assertRaises(OSError):
                store.get("record", lambda: b"{}", json.loads)
            self.assertFalse((root / "victim").exists())

    def test_advisory_details_are_shared_only_after_complete_validation(self):
        with tempfile.TemporaryDirectory() as temporary:
            store = cache.GlobalRecordCache(Path(temporary))
            client = security.PublicRecords(shared=store)
            advisory = "RUSTSEC-2026-0001"
            url = f"{security.OSV_VULNERABILITY}/{advisory}"
            detail = {"id": advisory, "affected": [{"package": {"ecosystem": "crates.io", "name": "alpha"}}]}
            transport = FakeTransport({}, faults={url: [
                json.dumps({"id": advisory}).encode(),
                json.dumps(detail).encode(),
            ]})
            with public_transport(transport):
                with self.assertRaises(security.PrecheckError):
                    client.osv_advisory(advisory)
                self.assertEqual(list(store.records.iterdir()), [])
                self.assertEqual(client.osv_advisory(advisory), detail)
                other = security.PublicRecords(shared=cache.GlobalRecordCache(Path(temporary)))
                self.assertEqual(other.osv_advisory(advisory), detail)
            self.assertEqual(transport.count("GET", url), 2)


class StoreLocationTests(unittest.TestCase):
    """Where the store lies: below the account's NSS home, for every login,
    sandbox and remote runner alike, and not in a login's own /tmp."""

    def account(self, temporary):
        home = Path(temporary) / "home"
        home.mkdir(mode=0o700)
        patches = (
            mock.patch.object(cache.pwd, "getpwuid", return_value=mock.Mock(pw_dir=str(home))),
            # None of these selects a store: each sandbox redirects them.
            mock.patch.dict(os.environ, {"HOME": str(Path(temporary) / "redirected"),
                                         "XDG_CACHE_HOME": str(Path(temporary) / "redirected/cache"),
                                         "TMPDIR": str(Path(temporary) / "redirected/tmp")}),
        )
        for patch in patches:
            self.enterContext(patch)
        return home

    def test_the_store_lies_below_the_accounts_home_whatever_the_environment_says(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = self.account(temporary)
            expected = home / ".cache/seeddesk/dependency-records/v1"
            self.assertEqual(cache.default_directory(), expected)
            self.assertEqual(cache.default_directory(), cache.directory_below(home))
            store = cache.GlobalRecordCache()
            self.assertEqual(store.directory, expected)
            for directory in (expected, expected.parent):
                self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
            self.assertFalse((Path(temporary) / "redirected").exists())

    def test_the_store_refuses_a_linked_or_shared_ancestor(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = self.account(temporary)
            elsewhere = Path(temporary) / "elsewhere"
            elsewhere.mkdir()
            (home / ".cache").symlink_to(elsewhere)
            with self.assertRaisesRegex(RuntimeError, "real directories"):
                cache.GlobalRecordCache()
            (home / ".cache").unlink()
            private_directories.private_directory(home / ".cache/seeddesk/dependency-records", 0o755)
            (home / ".cache/seeddesk/dependency-records").chmod(0o755)
            with self.assertRaisesRegex(RuntimeError, "private owned directory"):
                cache.GlobalRecordCache()
