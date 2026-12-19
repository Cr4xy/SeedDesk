"""The host package store a provisioning guest downloads through."""

from __future__ import annotations

import email.message
import hashlib
import io
import json
import lzma
import gzip
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock
import urllib.error

import vm_test
from vm_acceptance.ubuntu_guest import UBUNTU_24_04
from vm_acceptance import package_store
from vm_acceptance import provisioning
import atomic_file

SNAPSHOT = "20260518T235959Z"
SNAPSHOT_ORIGIN = "https://snapshot.test/ubuntu"
ARCHIVE_ORIGIN = "https://archive.test/ubuntu/{path}"
LIBRARIAN_ORIGIN = "https://librarian.test/+files/{name}"
EXTERNAL_URL = "https://downloads.test/chrome/chrome-linux64.zip"
DEB = "pool/main/i/icu/libicu74_74.2-1ubuntu3_amd64.deb"
INDEX = "dists/noble/main/binary-amd64/Packages.xz"
INRELEASE = "dists/noble/InRelease"


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def http_error(url: str, code: int) -> urllib.error.HTTPError:
    return urllib.error.HTTPError(url, code, "refused", email.message.Message(), io.BytesIO())


class FakeResponse:

    def __init__(
        self,
        body: bytes,
        *,
        declare_length: bool = True,
        fail_after: int | None = None,
        extra_length: int = 0,
    ) -> None:
        self.status = 200
        self.headers = email.message.Message()
        if declare_length:
            self.headers["Content-Length"] = str(len(body) + extra_length)
        self._body = io.BytesIO(body)
        self._fail_after = fail_after
        self._served = 0
        self.closed = False

    def read(self, size: int) -> bytes:
        if self._fail_after is not None and self._served >= self._fail_after:
            raise OSError("origin connection reset")
        chunk = self._body.read(size if self._fail_after is None else min(size, self._fail_after - self._served))
        self._served += len(chunk)
        return chunk

    def close(self) -> None:
        self.closed = True


class FakeOrigins:

    def __init__(self) -> None:
        self.routes: dict[str, object] = {}
        self.calls: list[str] = []

    def __call__(self, url: str, timeout: float) -> object:
        self.calls.append(url)
        behaviour = self.routes.get(url, 404)
        if callable(behaviour):
            behaviour = behaviour()
        if isinstance(behaviour, int):
            raise http_error(url, behaviour)
        if isinstance(behaviour, BaseException):
            raise behaviour
        if isinstance(behaviour, bytes):
            return FakeResponse(behaviour)
        return behaviour


class FakeClock:
    def __init__(self) -> None:
        self.now = 1000.0
        self.slept: list[float] = []

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.slept.append(seconds)
        self.now += seconds


def packages_index(entries: dict[str, bytes], *, compress: str = "xz") -> bytes:
    stanzas = []
    for filename, body in entries.items():
        stanzas.append(
            f"Package: {Path(filename).name.split('_')[0]}\n"
            f"Filename: {filename}\n"
            f"Size: {len(body)}\n"
            f"SHA256: {sha256(body)}\n"
        )
    text = "\n".join(stanzas).encode() + b"\n"
    if compress == "xz":
        return lzma.compress(text)
    if compress == "gz":
        return gzip.compress(text)
    return text


def parse_responses(data: bytes) -> list[tuple[int, dict[str, str], bytes]]:
    """Split one connection's answers, trusting the Content-Length each declares."""

    responses = []
    view = data
    while view:
        head, separator, rest = view.partition(b"\r\n\r\n")
        if not separator:
            raise AssertionError(f"unterminated response head: {view[:200]!r}")
        lines = head.decode("latin-1").split("\r\n")
        status = int(lines[0].split(" ")[1])
        headers = {}
        for line in lines[1:]:
            name, _, value = line.partition(":")
            headers[name.strip().lower()] = value.strip()
        if status == 304:
            body, view = b"", rest
        elif "content-length" in headers:
            length = int(headers["content-length"])
            body, view = rest[:length], rest[length:]
        else:
            body, view = rest, b""
        responses.append((status, headers, body))
    return responses


def request(target: str, *, method: str = "GET", headers: dict[str, str] | None = None) -> bytes:
    lines = [f"{method} {target} HTTP/1.1", "Host: 10.0.2.100"]
    lines.extend(f"{name}: {value}" for name, value in (headers or {}).items())
    return ("\r\n".join(lines) + "\r\n\r\n").encode()


class StoreCase(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.store = self.root / "store"
        self.log = self.root / "package-store.log"
        self.external = b"chrome bytes " * 100
        self.config = package_store.StoreConfig(
            store=self.store,
            snapshot=SNAPSHOT,
            snapshot_origin=SNAPSHOT_ORIGIN,
            pool_fallback_origins=(ARCHIVE_ORIGIN, LIBRARIAN_ORIGIN),
            external={sha256(self.external): EXTERNAL_URL},
            log=self.log,
            retry_pause_seconds=0.0,
        )
        self.origins = FakeOrigins()
        self.clock = FakeClock()

    def snapshot_url(self, path: str) -> str:
        return f"{SNAPSHOT_ORIGIN}/{SNAPSHOT}/{path}"

    def archive_url(self, path: str) -> str:
        return ARCHIVE_ORIGIN.format(path=path, name="")

    def librarian_url(self, path: str) -> str:
        return LIBRARIAN_ORIGIN.format(path="", name=Path(path).name)

    def target(self, path: str) -> str:
        return f"/ubuntu/{SNAPSHOT}/{path}"

    def stored(self, path: str) -> Path:
        return self.store / "ubuntu" / SNAPSHOT / path

    def seal(self, path: str, body: bytes) -> Path:
        target = self.stored(path)
        target.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(target, body)
        return target

    def connection(self, *, opener=None) -> package_store.Connection:
        connection = package_store.Connection(self.config, opener=self.origins if opener is None else opener, clock=self.clock)
        self.addCleanup(connection.log.close)
        return connection

    def exchange(self, raw: bytes, *, write=None) -> bytes:
        output = bytearray()
        connection = package_store.Connection(self.config, opener=self.origins, clock=self.clock)
        try:
            connection.serve(io.BufferedReader(io.BytesIO(raw)), write or output.extend)
        finally:
            connection.log.close()
        return bytes(output)

    def answers(self, *raw_requests: bytes) -> list[tuple[int, dict[str, str], bytes]]:
        return parse_responses(self.exchange(b"".join(raw_requests)))

    def get_ubuntu(self, *paths: str, headers: dict[str, str] | None = None) -> list[tuple[int, dict[str, str], bytes]]:
        return self.answers(*(request(self.target(path), headers=headers) for path in paths))

    def assert_ok_body(self, path: str, expected: bytes, message: str | None = None) -> list[tuple[int, dict[str, str], bytes]]:
        answers = self.get_ubuntu(path)
        self.assertEqual((answers[0][0], answers[0][2]), (200, expected), message)
        return answers

    def make_unwritable(self) -> None:
        self.store.mkdir()
        self.store.chmod(0o500)
        self.addCleanup(self.store.chmod, 0o700)

    def events(self) -> list[dict[str, object]]:
        if not self.log.exists():
            return []
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def partials(self) -> list[Path]:
        directory = self.store / package_store.PARTIAL_DIRECTORY_NAME
        return sorted(directory.iterdir()) if directory.is_dir() else []


class PrefetchTests(StoreCase):
    def test_prefetch_warms_only_a_verified_closure_and_reuses_it_without_an_origin(self):
        content = b"the exact archive the index names"
        self.seal(INDEX, packages_index({DEB: content}))
        self.origins.routes[self.snapshot_url(DEB)] = content
        connection = self.connection()
        target = self.target(DEB)
        connection.prefetch((target, target))
        self.assertEqual(self.stored(DEB).read_bytes(), content)
        self.assertEqual(len(self.origins.calls), 1)
        self.origins.routes.clear()
        connection.prefetch((target,))
        self.assertEqual(len(self.origins.calls), 1)
        for unsafe in (self.target(INDEX), "/external/unknown/file", self.target("pool/missing.deb")):
            with self.subTest(unsafe=unsafe), self.assertRaises(ValueError):
                connection.prefetch((unsafe,))

    def test_prefetch_refuses_wrong_or_incomplete_bytes_instead_of_a_warm_claim(self):
        self.seal(INDEX, packages_index({DEB: b"expected"}))
        connection = self.connection()
        for route in (b"wrong", FakeResponse(b"expected", extra_length=100)):
            self.origins.routes[self.snapshot_url(DEB)] = route
            with self.assertRaises(OSError):
                connection.prefetch((self.target(DEB),))
            self.assertFalse(self.stored(DEB).exists())

    def test_prefetch_retries_the_last_archive_origin_and_still_verifies_its_bytes(self):
        content = b"the signed index names these exact archive bytes"
        self.seal(INDEX, packages_index({DEB: content}))
        attempts = iter([TimeoutError("cold archive timed out"), content])
        librarian = self.librarian_url(DEB)
        self.origins.routes[librarian] = lambda: next(attempts)
        connection = self.connection()
        connection.prefetch((self.target(DEB),))
        self.assertEqual(self.stored(DEB).read_bytes(), content)
        self.assertEqual(self.origins.calls.count(librarian), 2)
        self.assertEqual(self.events()[-1]["event"], "stored")
        self.assertEqual(self.events()[-1]["sha256"], sha256(content))

    def test_last_archive_origin_retry_keeps_the_existing_fetch_budget(self):
        self.seal(INDEX, packages_index({DEB: b"expected"}))
        librarian = self.librarian_url(DEB)
        timeouts = []

        def exhausted_origin(url, timeout):
            if url != librarian:
                raise http_error(url, 404)
            timeouts.append(timeout)
            self.clock.now += self.config.fetch_budget_seconds
            raise TimeoutError("last origin exhausted the fetch budget")

        connection = self.connection(opener=exhausted_origin)
        with self.assertRaises(OSError):
            connection.prefetch((self.target(DEB),))
        self.assertEqual(timeouts, [self.config.socket_timeout_seconds])
        self.assertEqual(self.events()[-1]["attempts"][-1]["outcome"], "budget")
        self.assertFalse(self.stored(DEB).exists())
        self.assertEqual(self.partials(), [])


class StoredAnswers(StoreCase):
    def test_stored_files_answer_pipelined_requests_without_any_origin(self) -> None:
        self.seal(DEB, b"deb bytes")
        self.seal(INRELEASE, b"release text")
        answers = self.get_ubuntu(DEB, INRELEASE)
        self.assertEqual([(status, body) for status, _, body in answers], [(200, b"deb bytes"), (200, b"release text")])
        for _, headers, _ in answers:
            self.assertEqual(headers["connection"], "keep-alive")
            self.assertEqual(headers["accept-ranges"], "bytes")
            self.assertIn("last-modified", headers)
        self.assertEqual(self.origins.calls, [])
        self.assertEqual([event["event"] for event in self.events()], ["hit", "hit"])

    def test_a_range_resumes_a_stored_file(self) -> None:
        path = self.seal(DEB, b"0123456789")
        modified = package_store.http_date(int(path.stat().st_mtime))
        target = self.target(DEB)
        answers = self.answers(
            request(target, headers={"Range": "bytes=6-", "If-Range": modified}),
            request(target, headers={"Range": "bytes=2-4"}),
            request(target, headers={"Range": "bytes=6-", "If-Range": "Thu, 01 Jan 1970 00:00:00 GMT"}),
            request(target, headers={"Range": "bytes=10-"}),
        )
        self.assertEqual(answers[0][0], 206)
        self.assertEqual(answers[0][1]["content-range"], "bytes 6-9/10")
        self.assertEqual(answers[0][2], b"6789")
        self.assertEqual((answers[1][0], answers[1][2]), (206, b"234"))
        self.assertEqual((answers[2][0], answers[2][2]), (200, b"0123456789"), "a stale If-Range must answer the whole file")
        self.assertEqual(answers[3][0], 416)
        self.assertEqual(answers[3][1]["content-range"], "bytes */10")

    def test_an_unchanged_file_answers_not_modified(self) -> None:
        path = self.seal(INRELEASE, b"release")
        modified = package_store.http_date(int(path.stat().st_mtime))
        answers = self.answers(
            request(self.target(INRELEASE), headers={"If-Modified-Since": modified}),
            request(self.target(INRELEASE), headers={"If-Modified-Since": "Thu, 01 Jan 1970 00:00:00 GMT"}),
        )
        self.assertEqual(answers[0][0], 304)
        self.assertEqual(answers[0][2], b"")
        self.assertEqual((answers[1][0], answers[1][2]), (200, b"release"))

    def test_head_answers_headers_only(self) -> None:
        self.seal(DEB, b"deb bytes")
        raw = self.exchange(request(self.target(DEB), method="HEAD"))
        head, _, rest = raw.partition(b"\r\n\r\n")
        self.assertIn(b"Content-Length: 9", head)
        self.assertEqual(rest, b"")


class FetchedAnswers(StoreCase):
    def test_a_missing_index_is_fetched_from_the_snapshot_and_sealed(self) -> None:
        body = packages_index({DEB: b"deb bytes"})
        self.origins.routes[self.snapshot_url(INDEX)] = body
        answers = self.assert_ok_body(INDEX, body)
        self.assertEqual(answers[0][1]["connection"], "keep-alive")
        self.assertEqual(self.stored(INDEX).read_bytes(), body)
        self.assertEqual(oct(self.stored(INDEX).stat().st_mode & 0o777), oct(0o444))
        event = self.events()[-1]
        self.assertEqual((event["event"], event["origin_kind"]), ("stored", "snapshot"))
        self.assertEqual(self.partials(), [])

    def test_a_by_hash_index_is_sealed_only_under_its_own_name(self) -> None:
        body = packages_index({DEB: b"deb bytes"})
        right = f"dists/noble/main/binary-amd64/by-hash/SHA256/{sha256(body)}"
        wrong = f"dists/noble/main/binary-amd64/by-hash/SHA256/{'0' * 64}"
        self.origins.routes[self.snapshot_url(right)] = body
        self.origins.routes[self.snapshot_url(wrong)] = body
        answers = self.get_ubuntu(right, wrong)
        self.assertEqual([status for status, _, _ in answers], [200, 200])
        self.assertTrue(self.stored(right).is_file())
        self.assertFalse(self.stored(wrong).exists(), "bytes contradicting the name must not be sealed")
        self.assertEqual([event["event"] for event in self.events()], ["stored", "rejected"])

    def test_a_refused_snapshot_archive_comes_from_a_mirror_and_is_verified_by_the_index(self) -> None:
        deb = b"icu library bytes" * 1000
        self.seal(INDEX, packages_index({DEB: deb}))
        self.origins.routes[self.snapshot_url(DEB)] = 503
        self.origins.routes[self.archive_url(DEB)] = deb
        self.assert_ok_body(DEB, deb)
        self.assertEqual(
            self.origins.calls,
            [self.snapshot_url(DEB), self.archive_url(DEB)],
            "an archive refused once by the snapshot moves straight to the next origin",
        )
        self.assertEqual(self.stored(DEB).read_bytes(), deb)
        event = self.events()[-1]
        self.assertEqual((event["event"], event["origin_kind"], event["expected"]), ("stored", "fallback", sha256(deb)))

    def test_the_librarian_is_asked_by_file_name_when_the_mirrors_have_dropped_a_version(self) -> None:
        deb = b"superseded kernel modules"
        self.seal(INDEX, packages_index({DEB: deb}))
        self.origins.routes[self.snapshot_url(DEB)] = 502
        self.origins.routes[self.librarian_url(DEB)] = deb
        self.assert_ok_body(DEB, deb)
        self.assertEqual(self.origins.calls[-1], f"https://librarian.test/+files/{Path(DEB).name}")
        self.assertTrue(self.stored(DEB).is_file())

    def test_an_archive_the_stored_indexes_do_not_name_is_passed_through_unsealed(self) -> None:
        deb = b"unknown archive"
        self.origins.routes[self.snapshot_url(DEB)] = deb
        self.assert_ok_body(DEB, deb)
        self.assertFalse(self.stored(DEB).exists())
        self.assertEqual(self.events()[-1]["event"], "unverified")
        self.assertEqual(self.partials(), [])

    def test_an_archive_contradicting_the_index_is_answered_but_never_sealed(self) -> None:
        self.seal(INDEX, packages_index({DEB: b"the archive the snapshot signed"}))
        self.origins.routes[self.snapshot_url(DEB)] = b"something else entirely"
        self.assert_ok_body(DEB, b"something else entirely", "APT is the judge of what it received")
        self.assertFalse(self.stored(DEB).exists())
        self.assertEqual(self.events()[-1]["event"], "rejected")

    def test_compressed_and_plain_indexes_all_name_archives(self) -> None:
        plain = b"plain archive"
        gz = b"gzip archive"
        xz = b"xz archive"
        self.seal("dists/noble/main/binary-amd64/Packages", packages_index({"pool/p/plain.deb": plain}, compress="none"))
        self.seal("dists/noble-updates/universe/binary-amd64/Packages.gz", packages_index({"pool/g/gz.deb": gz}, compress="gz"))
        self.seal(f"dists/noble-security/main/binary-amd64/by-hash/SHA256/{'a' * 64}", packages_index({"pool/x/xz.deb": xz}))
        self.seal("dists/noble/main/binary-arm64/Packages", packages_index({"pool/o/other.deb": b"other arch"}, compress="none"))
        index_map = package_store.IndexMap(self.store, SNAPSHOT)
        self.assertEqual(index_map.sha256_for("pool/p/plain.deb"), sha256(plain))
        self.assertEqual(index_map.sha256_for("pool/g/gz.deb"), sha256(gz))
        self.assertEqual(index_map.sha256_for("pool/x/xz.deb"), sha256(xz))
        self.assertIsNone(index_map.sha256_for("pool/o/other.deb"))

    def test_an_external_download_is_verified_by_its_pinned_digest(self) -> None:
        digest = sha256(self.external)
        self.origins.routes[EXTERNAL_URL] = self.external
        answers = self.answers(request(f"/external/{digest}/chrome-linux64.zip"))
        self.assertEqual((answers[0][0], answers[0][2]), (200, self.external))
        stored = self.store / "external" / digest / "chrome-linux64.zip"
        self.assertEqual(stored.read_bytes(), self.external)
        self.assertEqual(self.events()[-1]["origin_kind"], "external")

        self.origins.routes[EXTERNAL_URL] = b"a different build"
        stored.unlink()
        answers = self.answers(request(f"/external/{digest}/chrome-linux64.zip"))
        self.assertEqual(answers[0][0], 200)
        self.assertFalse(stored.exists(), "bytes that fail the pinned digest are never sealed")
        self.assertEqual(self.events()[-1]["event"], "rejected")

        answers = self.answers(
            request(f"/external/{'0' * 64}/chrome-linux64.zip"), request(f"/external/{digest}/other.zip")
        )
        self.assertEqual([status for status, _, _ in answers], [404, 404])

    def test_percent_encoded_plus_signs_reach_the_pool_path(self) -> None:
        deb_path = "pool/main/g/gcc-13/libstdc++6_13.2.0-23ubuntu4_amd64.deb"
        body = b"c++ runtime"
        self.seal(INDEX, packages_index({deb_path: body}))
        self.origins.routes[self.snapshot_url(deb_path)] = body
        self.assert_ok_body("pool/main/g/gcc-13/libstdc%2b%2b6_13.2.0-23ubuntu4_amd64.deb", body)
        self.assertEqual(self.stored(deb_path).read_bytes(), body)

    def test_a_range_on_an_unstored_file_answers_the_slice_and_seals_the_whole(self) -> None:
        body = packages_index({DEB: b"deb"})
        self.origins.routes[self.snapshot_url(INDEX)] = body
        answers = self.get_ubuntu(INDEX, headers={"Range": "bytes=10-"})
        self.assertEqual(answers[0][0], 206)
        self.assertEqual(answers[0][1]["content-range"], f"bytes 10-{len(body) - 1}/{len(body)}")
        self.assertEqual(answers[0][2], body[10:])
        self.assertEqual(self.stored(INDEX).read_bytes(), body)

    def test_an_undeclared_length_is_answered_then_closed_and_sealed_only_by_digest(self) -> None:
        release = b"release without a length"
        self.origins.routes[self.snapshot_url(INRELEASE)] = FakeResponse(release, declare_length=False)
        raw = self.exchange(request(self.target(INRELEASE)) * 2)
        head, _, body = raw.partition(b"\r\n\r\n")
        self.assertIn(b"Connection: close", head)
        self.assertNotIn(b"Content-Length", head)
        self.assertEqual(body, release, "the second pipelined request is dropped with the connection")
        self.assertFalse(self.stored(INRELEASE).exists(), "nothing proves an unmeasured stream was complete")
        self.assertEqual(self.events()[-1]["event"], "unverified")

        deb = b"deb without a length"
        self.seal(INDEX, packages_index({DEB: deb}))
        self.origins.routes[self.snapshot_url(DEB)] = FakeResponse(deb, declare_length=False)
        self.exchange(request(self.target(DEB)))
        self.assertEqual(self.stored(DEB).read_bytes(), deb, "the index digest proves the stream complete")


class FailedFetches(StoreCase):
    def test_every_origin_refusing_answers_bad_gateway_and_seals_nothing(self) -> None:
        self.origins.routes[self.snapshot_url(DEB)] = 503
        self.origins.routes[self.archive_url(DEB)] = urllib.error.URLError("timed out")
        self.origins.routes[self.librarian_url(DEB)] = 500
        answers = self.get_ubuntu(DEB, DEB)
        self.assertEqual([status for status, _, _ in answers], [502, 502], "the connection outlives a refused request")
        self.assertFalse(self.stored(DEB).exists())
        self.assertEqual(self.partials(), [])
        event = self.events()[0]
        self.assertEqual(event["event"], "failed")
        self.assertEqual([attempt["outcome"] for attempt in event["attempts"]],
                         [503, "<urlopen error timed out>"] + [500] * package_store.LAST_POOL_ORIGIN_ATTEMPTS)

    def test_a_file_absent_from_every_origin_answers_not_found(self) -> None:
        answers = self.get_ubuntu(DEB)
        self.assertEqual(answers[0][0], 404)
        self.assertEqual(self.events()[0]["event"], "missing")
        self.assertEqual(len(self.origins.calls), 3, "a missing file is not retried at any origin")

    def test_an_index_is_retried_at_its_only_origin(self) -> None:
        calls = iter([503, 503, packages_index({DEB: b"deb"})])
        self.origins.routes[self.snapshot_url(INDEX)] = lambda: next(calls)
        answers = self.get_ubuntu(INDEX)
        self.assertEqual(answers[0][0], 200)
        self.assertEqual(len(self.origins.calls), package_store.INDEX_ATTEMPTS)
        self.assertEqual(len(self.clock.slept), package_store.INDEX_ATTEMPTS - 1)

    def test_a_refusing_snapshot_is_skipped_for_later_archives_but_never_for_indexes(self) -> None:
        archives = {f"pool/main/p/pkg{number}/pkg{number}_1_amd64.deb": f"pkg {number}".encode() for number in range(5)}
        self.seal(INDEX, packages_index(archives))
        for path, body in archives.items():
            self.origins.routes[self.snapshot_url(path)] = 503
            self.origins.routes[self.archive_url(path)] = body
        self.origins.routes[self.snapshot_url(INRELEASE)] = b"release"
        answers = self.get_ubuntu(*archives, INRELEASE)
        self.assertEqual([status for status, _, _ in answers], [200] * 6)
        snapshot_calls = [call for call in self.origins.calls if call.startswith(SNAPSHOT_ORIGIN)]
        self.assertEqual(
            len(snapshot_calls),
            package_store.ORIGIN_SKIP_AFTER_FAILURES + 1,
            "after repeated refusals later archives go straight to the mirrors; the index still asks the snapshot",
        )
        self.assertEqual(snapshot_calls[-1], self.snapshot_url(INRELEASE))
        self.assertTrue(all(self.stored(path).is_file() for path in archives))

    def test_the_fetch_budget_bounds_the_origin_walk(self) -> None:
        def slow_refusal():
            self.clock.now += self.config.fetch_budget_seconds
            raise http_error("slow", 503)

        self.origins.routes[self.snapshot_url(DEB)] = slow_refusal
        self.origins.routes[self.archive_url(DEB)] = b"never asked"
        answers = self.get_ubuntu(DEB)
        self.assertEqual(answers[0][0], 502)
        self.assertEqual(self.origins.calls, [self.snapshot_url(DEB)])
        self.assertEqual(self.events()[0]["attempts"][-1]["outcome"], "budget")

    def test_a_cut_off_origin_leaves_nothing_in_the_store(self) -> None:
        body = b"x" * (3 * package_store.CHUNK_BYTES)
        self.origins.routes[self.snapshot_url(INDEX)] = FakeResponse(body, fail_after=package_store.CHUNK_BYTES)
        raw = self.exchange(request(self.target(INDEX)) * 2)
        head, _, received = raw.partition(b"\r\n\r\n")
        self.assertIn(f"Content-Length: {len(body)}".encode(), head)
        self.assertEqual(len(received), package_store.CHUNK_BYTES, "the short body is the client's only signal, so the connection closes")
        self.assertFalse(self.stored(INDEX).exists())
        self.assertEqual(self.partials(), [])
        self.assertEqual(self.events()[-1]["event"], "incomplete")

    def test_an_origin_overrunning_its_length_is_cut_off(self) -> None:
        body = b"y" * 100
        self.origins.routes[self.snapshot_url(INDEX)] = FakeResponse(body, extra_length=-10)
        self.exchange(request(self.target(INDEX)))
        self.assertFalse(self.stored(INDEX).exists())
        self.assertEqual(self.events()[-1]["event"], "incomplete")

    def test_a_departed_client_does_not_abandon_the_download(self) -> None:
        body = b"z" * (4 * package_store.CHUNK_BYTES)
        self.origins.routes[self.snapshot_url(INDEX)] = body
        written: list[bytes] = []

        def write(data: bytes) -> None:
            if len(written) >= 2:
                raise BrokenPipeError("guest closed the connection")
            written.append(data)

        self.exchange(request(self.target(INDEX)), write=write)
        self.assertEqual(self.stored(INDEX).read_bytes(), body, "the next attempt must find the file")
        self.assertEqual(self.events()[-1]["event"], "stored")

    def test_an_unwritable_store_still_answers(self) -> None:
        self.make_unwritable()
        body = b"release"
        self.origins.routes[self.snapshot_url(INRELEASE)] = body
        with mock.patch.object(package_store, "PartialFile", side_effect=PermissionError("fixture store is read-only")):
            self.assert_ok_body(INRELEASE, body)
        self.assertEqual([event["event"] for event in self.events()], ["unwritable", "verified"])
        self.assertFalse(self.stored(INRELEASE).exists())


class RequestValidation(StoreCase):
    def test_only_provisioning_paths_are_served(self) -> None:
        self.origins.routes = {}
        targets = [
            "/etc/passwd",
            self.target("../../etc/passwd"),
            self.target("pool/%2e%2e/etc/passwd"),
            "/ubuntu/20200101T000000Z/pool/main/a/a/a.deb",
            self.target("pool/main/a/a/a.deb?x=1"),
            self.target("other/thing"),
            self.target("pool/.hidden"),
            "ubuntu/relative",
        ]
        answers = self.answers(*(request(target) for target in targets))
        self.assertEqual([status for status, _, _ in answers], [404] * len(targets))
        self.assertEqual(self.origins.calls, [], "nothing outside the store namespace reaches any origin")
        self.assertTrue(all(event["event"] == "invalid" for event in self.events()))

    def test_other_methods_and_malformed_requests_close_the_connection(self) -> None:
        answers = self.answers(request(self.target(DEB), method="POST"), request(self.target(DEB)))
        self.assertEqual(len(answers), 1)
        self.assertEqual(answers[0][0], 405)
        self.assertEqual(answers[0][1]["connection"], "close")
        self.assertEqual(self.answers(b"GARBAGE\r\n\r\n")[0][0], 400)
        self.assertEqual(self.answers(b"GET /x HTTP/1.1\r\nHost: " + b"a" * 9000 + b"\r\n\r\n")[0][0], 400)
        self.assertEqual(self.exchange(b"\r\n"), b"", "a bare blank line before the end is not a request")

    def test_the_guest_target_resolves_every_snapshot_and_external_shape(self) -> None:
        digest = sha256(self.external)
        cases = {
            self.target("dists/noble/InRelease"): ("index", None, 1),
            self.target(f"dists/noble-updates/main/binary-amd64/by-hash/SHA256/{'b' * 64}"): ("index", "b" * 64, 1),
            self.target(DEB): ("pool", None, 3),
            f"/external/{digest}/chrome-linux64.zip": ("external", digest, 1),
        }
        for target, (kind, expected, origins) in cases.items():
            with self.subTest(target=target):
                resource = package_store.resolve_target(target, self.config)
                self.assertIsNotNone(resource)
                self.assertEqual((resource.kind, resource.expected_sha256, len(resource.origins)), (kind, expected, origins))
        pool = package_store.resolve_target(self.target(DEB), self.config)
        self.assertEqual(
            [url for url, _ in pool.origins],
            [self.snapshot_url(DEB), f"https://archive.test/ubuntu/{DEB}", f"https://librarian.test/+files/{Path(DEB).name}"],
        )
        self.assertEqual([tries for _, tries in pool.origins],
                         [package_store.POOL_ATTEMPTS] * 2 + [package_store.LAST_POOL_ORIGIN_ATTEMPTS])
        self.assertIsNone(package_store.resolve_target(self.target("dists/noble"), self.config))


class StoreMaintenance(StoreCase):
    def test_preparing_the_store_keeps_recent_entries_and_clears_partials(self) -> None:
        stale = time.time() - package_store.STALE_ENTRY_SECONDS - 3600
        recent = time.time() - 3600
        old_snapshot = self.store / "ubuntu" / "20200101T000000Z"
        recent_snapshot = self.store / "ubuntu" / "20260101T000000Z"
        unmarked_snapshot = self.store / "ubuntu" / "20250101T000000Z"
        old_external = self.store / "external" / ("c" * 64)
        recent_external = self.store / "external" / ("d" * 64)
        for directory, used in ((old_snapshot, stale), (recent_snapshot, recent), (old_external, stale), (recent_external, recent)):
            directory.mkdir(parents=True)
            atomic_file.write_bytes(directory / "payload", b"x")
            (directory / package_store.USED_MARKER_NAME).touch()
            os.utime(directory / package_store.USED_MARKER_NAME, (used, used))
        unmarked_snapshot.mkdir(parents=True)
        partial = self.store / package_store.PARTIAL_DIRECTORY_NAME
        partial.mkdir()
        atomic_file.write_bytes(partial / "leftover", b"half a file")

        self.assertTrue(package_store.prepare_store(self.config))

        self.assertTrue((self.store / "ubuntu" / SNAPSHOT / package_store.USED_MARKER_NAME).is_file())
        self.assertTrue((self.store / "external" / sha256(self.external) / package_store.USED_MARKER_NAME).is_file())
        self.assertFalse(old_snapshot.exists())
        self.assertFalse(unmarked_snapshot.exists())
        self.assertTrue((recent_snapshot / "payload").is_file(), "another revision's recent snapshot stays")
        self.assertFalse(old_external.exists())
        self.assertTrue((recent_external / "payload").is_file())
        self.assertEqual(list(partial.iterdir()), [])

    def test_an_unwritable_store_is_reported_rather_than_fatal(self) -> None:
        self.make_unwritable()
        with mock.patch.object(Path, "mkdir", side_effect=PermissionError("fixture store is read-only")):
            self.assertFalse(package_store.prepare_store(self.config))

    def test_the_summary_counts_what_the_store_did(self) -> None:
        self.assertIsNone(package_store.summarize_log(self.log))
        records = [
            {"event": "hit"}, {"event": "hit"},
            {"event": "stored", "origin_kind": "snapshot"},
            {"event": "stored", "origin_kind": "fallback"},
            {"event": "stored", "origin_kind": "external"},
            {"event": "unverified"}, {"event": "rejected"}, {"event": "incomplete"},
            {"event": "failed"}, {"event": "missing"}, {"event": "invalid"},
        ]
        atomic_file.write_text(self.log, "".join(json.dumps(record) + "\n" for record in records) + "not json\n")
        self.assertEqual(
            package_store.summarize_log(self.log),
            "Provisioning package store: 2 answered from the store, 1 fetched from the pinned snapshot, "
            "1 from fallback mirrors, 1 external downloads; 1 passed through unverified, "
            "1 rejected by verification, 1 cut off, 1 refused by every origin, 1 absent from every origin.",
        )
        atomic_file.write_text(self.log, json.dumps({"event": "hit"}) + "\n")
        self.assertEqual(
            package_store.summarize_log(self.log),
            "Provisioning package store: 1 answered from the store, 0 fetched from the pinned snapshot, "
            "0 from fallback mirrors, 0 external downloads.",
        )


class Wiring(StoreCase):
    def test_the_guestfwd_rule_spawns_the_exact_command_per_connection(self) -> None:
        command = package_store.serve_command(
            store=Path("/cache/with,comma/store"),
            log=Path("/work/package store.log"),
            snapshot=SNAPSHOT,
            external={sha256(self.external): EXTERNAL_URL},
        )
        self.assertEqual(command[:3], [sys.executable, os.fspath(package_store.SERVER_SCRIPT), "serve"])
        self.assertTrue(package_store.SERVER_SCRIPT.is_file())
        self.assertTrue(os.access(package_store.SERVER_SCRIPT, os.X_OK))
        self.assertIn(f"--external={sha256(self.external)}={EXTERNAL_URL}", command)
        rule = package_store.guestfwd_rule(command)
        prefix = f"guestfwd=tcp:{package_store.GUEST_ADDRESS}:{package_store.GUEST_PORT}-cmd:"
        self.assertTrue(rule.startswith(prefix))
        # QEMU splits netdev options on single commas; a doubled one survives.
        self.assertNotRegex(rule[len(prefix):], r"(^|[^,]),([^,]|$)")
        self.assertEqual(shlex.split(rule[len(prefix):].replace(",,", ",")), command)

    def test_the_provisioning_netdev_forwards_ssh_and_the_store(self) -> None:
        config = provisioning.provisioning_store_config(self.log, recipe=UBUNTU_24_04)
        self.assertEqual(config.store, provisioning.CACHE / package_store.STORE_DIRECTORY_NAME)
        self.assertEqual(config.snapshot, UBUNTU_24_04.package_snapshot)
        self.assertEqual(config.external, {UBUNTU_24_04.window_chrome_sha256: UBUNTU_24_04.window_chrome_url})
        netdev = provisioning.provisioning_netdev(21042, config, recipe=UBUNTU_24_04)
        self.assertTrue(netdev.startswith("user,id=net0,hostfwd=tcp:127.0.0.1:21042-:22,guestfwd=tcp:10.0.2.100:80-cmd:"))
        self.assertIn(os.fspath(config.store), netdev)
        self.assertIn(os.fspath(self.log), netdev)
        self.assertIn(f"--snapshot={UBUNTU_24_04.package_snapshot}", netdev)
        with self.assertRaisesRegex(RuntimeError, "no event log"):
            provisioning.provisioning_netdev(21042, package_store.StoreConfig(store=self.store, snapshot=SNAPSHOT), recipe=UBUNTU_24_04)

    def test_the_server_script_answers_a_connection_on_its_standard_streams(self) -> None:
        self.seal(DEB, b"deb bytes from the store")
        command = package_store.serve_command(
            store=self.store, log=self.log, snapshot=SNAPSHOT, external={}
        )
        completed = subprocess.run(
            command,
            input=request(self.target(DEB)) + request(f"/external/{'0' * 64}/none.zip"),
            capture_output=True,
            timeout=60,
            check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        answers = parse_responses(completed.stdout)
        self.assertEqual([(status, body) for status, _, body in answers], [(200, b"deb bytes from the store"), (404, b"not a provisioning resource\n")])
        self.assertEqual([event["event"] for event in self.events()], ["hit", "invalid"])
        self.assertEqual(completed.stderr, b"", "stderr is the connection itself and must stay silent")
