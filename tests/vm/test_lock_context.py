#!/usr/bin/env python3

from __future__ import annotations

from contextlib import contextmanager
import os
from pathlib import Path
import re
import sys
from typing import Callable, Iterator
import unittest
import warnings

TESTS = Path(__file__).resolve().parent
if os.fspath(TESTS) not in sys.path:
    sys.path.insert(0, os.fspath(TESTS))
from repo_test_support import ROOT, temp_dir  # noqa: E402

import lock_context  # noqa: E402
from lock_context import (  # noqa: E402
    acquisition_context,
    acquire_flock,
    acquire_ofd_write_lock_byte,
    clear_slot_context,
    describe_lock,
    held_flock,
    LockMode,
    LockPurpose,
    LockProvenance,
    publish_exclusive_context,
    publish_holder_set_member,
    publish_slot_context,
    published_holder,
    read_context,
    read_holder_set,
    read_slot_context,
    release_flock,
    release_ofd_write_lock_byte,
    validate_context,
)


class LockContextTests(unittest.TestCase):
    def setUp(self) -> None:
        self.path = temp_dir(self) / "coordination.lock"
        self.descriptor = os.open(self.path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC, 0o600)
        self.addCleanup(os.close, self.descriptor)

    def _try_exclusive(
        self, descriptor: int | None = None, *, purpose: LockPurpose = LockPurpose.CANONICAL_BUILD
    ) -> bool:
        return acquire_flock(
            self.descriptor if descriptor is None else descriptor,
            LockMode.EXCLUSIVE,
            blocking=False,
            purpose=purpose,
        )

    def _open_second_description(self) -> int:
        return os.open(self.path, os.O_RDWR | os.O_CLOEXEC)

    @contextmanager
    def _second_description(self) -> Iterator[int]:
        descriptor = self._open_second_description()
        try:
            yield descriptor
        finally:
            os.close(descriptor)

    def test_cli_release_unlocks_every_duplicate_before_a_restart_worker_acquires(self) -> None:
        # Shell fd 9 is copied into its children. Closing just one copy is
        # insufficient; the terminal handoff must unlock the shared description.
        duplicate = os.dup(self.descriptor)
        try:
            with self._second_description() as contender:
                self.assertTrue(self._try_exclusive(purpose=LockPurpose.CANONICAL_LAUNCH))
                self.assertFalse(self._try_exclusive(contender, purpose=LockPurpose.CANONICAL_RESTART))
                self.assertEqual(lock_context.main(["release-flock", "--fd", str(duplicate)]), 0)
                self.assertTrue(self._try_exclusive(contender, purpose=LockPurpose.CANONICAL_RESTART))
                release_flock(contender)
        finally:
            release_flock(self.descriptor)
            os.close(duplicate)

    def test_exclusive_record_round_trips_but_survives_unlock_as_advisory(self) -> None:
        self.assertTrue(self._try_exclusive())
        written = publish_exclusive_context(self.descriptor, LockPurpose.CANONICAL_BUILD)
        self.assertEqual(read_context(self.path), written)
        release_flock(self.descriptor)
        self.assertEqual(read_context(self.path), written)
        self.assertIn("purpose=canonical_build", describe_lock(self.path))

    def test_holder_set_records_concurrent_members_instead_of_one_owner(self) -> None:
        first = publish_holder_set_member(
            self.path,
            LockPurpose.DEPENDENCY_COMPILATION,
            LockMode.SHARED,
        )
        second = publish_holder_set_member(
            self.path,
            LockPurpose.DEPENDENCY_COMPILATION,
            LockMode.SHARED,
        )
        try:
            contexts = read_holder_set(self.path)
            self.assertEqual(len(contexts), 2)
            self.assertEqual(
                {context["provenance"] for context in contexts},
                {"holder_set_member"},
            )
        finally:
            first.close()
            second.close()
        self.assertEqual(read_holder_set(self.path), [])

    def test_a_holder_set_full_of_live_members_leaves_a_new_one_unpublished_instead_of_failing(self) -> None:
        """Exceeding `MAXIMUM_HOLDER_RECORDS` (>256 concurrent dependency compilations) on the cache
        lock must leave new diagnostic holder records unpublished without failing builds.
        """
        members = [
            publish_holder_set_member(self.path, LockPurpose.DEPENDENCY_COMPILATION, LockMode.SHARED)
            for _ in range(lock_context.MAXIMUM_HOLDER_RECORDS)
        ]
        try:
            extra = publish_holder_set_member(self.path, LockPurpose.DEPENDENCY_COMPILATION, LockMode.SHARED)
            self.assertIsNone(extra.path, "a full set publishes nothing more")
            self.assertEqual(extra.context["purpose"], LockPurpose.DEPENDENCY_COMPILATION.value)
            extra.close()
            self.assertEqual(len(read_holder_set(self.path)), lock_context.MAXIMUM_HOLDER_RECORDS)
            with published_holder(self.path, LockPurpose.DEPENDENCY_COMPILATION, LockMode.SHARED) as context:
                self.assertEqual(context["mode"], LockMode.SHARED.value)
        finally:
            for member in members:
                member.close()
        self.assertEqual(read_holder_set(self.path), [])

    def test_byte_range_slot_has_its_own_holder_set_record(self) -> None:
        slot = 3
        self.assertTrue(
            acquire_ofd_write_lock_byte(
                self.descriptor,
                slot,
                purpose=LockPurpose.VM_ACCEPTANCE_GUEST,
            )
        )
        written = publish_slot_context(
            self.descriptor,
            slot,
            LockPurpose.VM_ACCEPTANCE_GUEST,
        )
        self.assertEqual(read_slot_context(self.descriptor, slot), written)
        clear_slot_context(self.descriptor, slot)
        release_ofd_write_lock_byte(self.descriptor, slot)
        self.assertIsNone(read_slot_context(self.descriptor, slot))

    def _fork_a_copy_of_every_descriptor(self) -> Callable[[], None]:
        """Models a child started by another thread between fork and exec, which still inherits
        every fd (including O_CLOEXEC ones) until exec. Returns a callable that signals the child to
        exit and reaps it.
        """

        read_end, write_end = os.pipe()
        with warnings.catch_warnings():
            # Forking a threaded runner is what this test models; the child
            # only reads a pipe and exits.
            warnings.simplefilter("ignore", DeprecationWarning)
            child = os.fork()
        if child == 0:
            try:
                os.close(write_end)
                os.read(read_end, 1)
            finally:
                os._exit(0)
        os.close(read_end)

        def release() -> None:
            os.close(write_end)
            os.waitpid(child, 0)

        return release

    def test_leaving_a_held_flock_ends_it_for_a_forked_copy(self) -> None:
        holder = self._open_second_description()
        release_child: Callable[[], None] | None = None
        try:
            with held_flock(holder, LockMode.EXCLUSIVE, purpose=LockPurpose.CANONICAL_BUILD) as held:
                self.assertTrue(held)
                release_child = self._fork_a_copy_of_every_descriptor()
            os.close(holder)
            holder = -1
            self.assertTrue(self._try_exclusive())
        finally:
            if holder >= 0:
                os.close(holder)
            if release_child is not None:
                release_child()

    def test_a_close_alone_leaves_the_flock_to_a_forked_copy(self) -> None:
        holder = self._open_second_description()
        release_child: Callable[[], None] | None = None
        try:
            self.assertTrue(self._try_exclusive(holder))
            release_child = self._fork_a_copy_of_every_descriptor()
            os.close(holder)
            holder = -1
            self.assertFalse(self._try_exclusive())
            release_child()
            release_child = None
            self.assertTrue(self._try_exclusive())
        finally:
            if holder >= 0:
                os.close(holder)
            if release_child is not None:
                release_child()

    def test_a_contended_offer_holds_nothing_and_releases_nothing(self) -> None:
        self.assertTrue(self._try_exclusive())
        with self._second_description() as contender:
            with held_flock(
                contender, LockMode.EXCLUSIVE, purpose=LockPurpose.CANONICAL_BUILD, blocking=False
            ) as held:
                self.assertFalse(held)
            self.assertFalse(self._try_exclusive(contender))

    def test_a_blocking_hold_announces_its_wait_once_before_waiting(self) -> None:
        self.assertTrue(self._try_exclusive())
        announcements: list[bool] = []

        def announce() -> None:
            announcements.append(True)
            # The holder lets go while the waiter announces, so the wait
            # that follows ends at once.
            release_flock(self.descriptor)

        with self._second_description() as waiter:
            for _ in range(2):
                with held_flock(
                    waiter, LockMode.EXCLUSIVE, purpose=LockPurpose.CANONICAL_BUILD, on_wait=announce
                ) as held:
                    self.assertTrue(held)
                # First hold announces once; the second uncontended hold never announces.
                self.assertEqual(announcements, [True])

    def test_leaving_a_hold_by_an_exception_still_unlocks(self) -> None:
        with self._second_description() as holder:
            with self.assertRaises(RuntimeError):
                with held_flock(holder, LockMode.EXCLUSIVE, purpose=LockPurpose.CANONICAL_BUILD):
                    raise RuntimeError("the guarded work failed")
            self.assertTrue(self._try_exclusive())

    def test_untyped_purpose_is_rejected_before_acquisition(self) -> None:
        with self.assertRaises(TypeError):
            acquire_flock(
                self.descriptor,
                LockMode.EXCLUSIVE,
                blocking=False,
                purpose="canonical_build",  # type: ignore[arg-type]
            )

    def test_record_validation_matches_rust_integer_bounds(self) -> None:
        context = acquisition_context(
            LockPurpose.CANONICAL_BUILD,
            LockMode.EXCLUSIVE,
            LockProvenance.EXCLUSIVE_ACQUISITION,
        )
        for field, invalid in (
            ("uid", True),
            ("pid", 1 << 32),
            ("acquired_unix_ms", -1),
            ("executable_inode", 1 << 64),
        ):
            with self.subTest(field=field):
                malformed = context.copy()
                malformed[field] = invalid
                with self.assertRaises(ValueError):
                    validate_context(malformed)

    def test_python_and_rust_share_the_complete_typed_purpose_catalog(self) -> None:
        rust_source = (
            ROOT / "crates" / "seeddesk-core" / "src" / "lock_diagnostics.rs"
        ).read_text(encoding="utf-8")
        purpose_implementation = rust_source.split(
            "impl CrossProcessLockPurpose", maxsplit=1
        )[1].split("#[derive", maxsplit=1)[0]
        rust_purposes = set(
            re.findall(
                r'Self::[A-Za-z0-9_]+ => "([a-z0-9_]+)"', purpose_implementation
            )
        )
        self.assertEqual(rust_purposes, {purpose.value for purpose in LockPurpose})

    def test_seeddesk_sources_use_typed_app_lock_purposes(self) -> None:
        """SeedDesk code must call the typed LockPurpose methods on HeldLock,
        never the legacy purpose-free wrappers retained only for external
        asset repositories."""

        def strip_comments_and_strings(source: str) -> str:
            out: list[str] = []
            index = 0
            length = len(source)
            while index < length:
                ch = source[index]
                if ch == "/" and index + 1 < length and source[index + 1] == "/":
                    end = source.find("\n", index + 2)
                    if end == -1:
                        end = length
                    out.append(" " * (end - index))
                    index = end
                elif ch == "/" and index + 1 < length and source[index + 1] == "*":
                    depth = 1
                    cursor = index + 2
                    while cursor < length and depth > 0:
                        if source[cursor : cursor + 2] == "/*":
                            depth += 1
                            cursor += 2
                        elif source[cursor : cursor + 2] == "*/":
                            depth -= 1
                            cursor += 2
                        else:
                            cursor += 1
                    out.append(
                        "".join(
                            "\n" if c == "\n" else " " for c in source[index:cursor]
                        )
                    )
                    index = cursor
                elif ch == '"' or (
                    ch in ("b", "c")
                    and index + 1 < length
                    and source[index + 1] == '"'
                    and (
                        index == 0
                        or not (
                            source[index - 1].isalnum() or source[index - 1] == "_"
                        )
                    )
                ):
                    cursor = index + (2 if ch != '"' else 1)
                    while cursor < length:
                        if source[cursor] == "\\":
                            cursor += 2
                        elif source[cursor] == '"':
                            cursor += 1
                            break
                        else:
                            cursor += 1
                    out.append(
                        "".join(
                            "\n" if c == "\n" else " " for c in source[index:cursor]
                        )
                    )
                    index = cursor
                elif (
                    ch == "r"
                    or (
                        ch in ("b", "c")
                        and index + 1 < length
                        and source[index + 1] == "r"
                    )
                ) and (
                    index == 0
                    or not (source[index - 1].isalnum() or source[index - 1] == "_")
                ):
                    cursor = index + (1 if ch == "r" else 2)
                    hashes = 0
                    while cursor < length and source[cursor] == "#":
                        hashes += 1
                        cursor += 1
                    if cursor < length and source[cursor] == '"':
                        closing = '"' + ("#" * hashes)
                        end = source.find(closing, cursor + 1)
                        stop = length if end == -1 else end + len(closing)
                        out.append(
                            "".join(
                                "\n" if c == "\n" else " " for c in source[index:stop]
                            )
                        )
                        index = stop
                    else:
                        out.append(ch)
                        index += 1
                else:
                    out.append(ch)
                    index += 1
            return "".join(out)

        held_lock_legacy = re.compile(
            r"\bHeldLock::(try_exclusive|exclusive|is_held_elsewhere)\s*\("
        )
        lock_module_legacy = re.compile(
            r"\b(?:HeldLock|Self)::(try_exclusive|exclusive|is_held_elsewhere)\s*\("
        )

        def scan_source(relative: str, source: str) -> list[str]:
            pattern = (
                lock_module_legacy
                if relative == "crates/apps/seeddesk-app-storage/src/lock.rs"
                else held_lock_legacy
            )
            cleaned = strip_comments_and_strings(source)
            return [
                f"{relative}:{cleaned.count(chr(10), 0, match.start()) + 1}: {match.group(0).strip()}"
                for match in pattern.finditer(cleaned)
            ]

        self.assertEqual(
            scan_source(
                "apps/demo/src/main.rs",
                """
                // HeldLock::try_exclusive(ignored_comment)
                let _ = "HeldLock::is_held_elsewhere(ignored_string)";
                let _ = HeldLock::try_exclusive_for(f, P);
                let _ = HeldLock::try_exclusive_data_for(f, P);
                let _ = HeldLock::exclusive_for(f, P);
                let _ = HeldLock::exclusive_data_for(f, P);
                let _ = HeldLock::is_held_elsewhere_for(f, P);
                let _ = HeldLock::try_exclusive(f);
                let _ = HeldLock::exclusive(f);
                let _ = HeldLock::is_held_elsewhere(f);
                """,
            ),
            [
                "apps/demo/src/main.rs:9: HeldLock::try_exclusive(",
                "apps/demo/src/main.rs:10: HeldLock::exclusive(",
                "apps/demo/src/main.rs:11: HeldLock::is_held_elsewhere(",
            ],
        )

        findings: list[str] = []
        excluded = {"third-party", "target", "app-repositories"}
        for directory in ("apps", "crates", "src", "root"):
            base = ROOT / directory
            if not base.is_dir():
                continue
            for path in sorted(base.rglob("*.rs")):
                relative_parts = path.relative_to(ROOT).parts
                if any(part in excluded for part in relative_parts):
                    continue
                text = path.read_text(encoding="utf-8")
                relative = path.relative_to(ROOT).as_posix()
                if "HeldLock" not in text and relative != "crates/apps/seeddesk-app-storage/src/lock.rs":
                    continue
                findings.extend(scan_source(relative, text))

        self.assertEqual(findings, [], "\n".join(findings))
