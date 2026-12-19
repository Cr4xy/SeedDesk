#!/usr/bin/env python3

from __future__ import annotations

import os
from pathlib import Path
import re
import subprocess
import sys
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import host_pressure  # noqa: E402

RUST_HALF = ROOT / "crates/seeddesk-mutator-backend/src/host_pressure.rs"


class FlatFactor(unittest.TestCase):

    def test_the_factor_is_the_constant_and_does_not_read_the_machine(self) -> None:
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop(host_pressure.PINNED_DILATION_VARIABLE, None)
            # No load average, no core count, no /proc: opening anything at all
            # while measuring the factor would be a regression to the old valve.
            with mock.patch.object(host_pressure, "open", side_effect=AssertionError, create=True):
                self.assertEqual(host_pressure.dilation(), host_pressure.GENEROUS_STALL_FACTOR)
                self.assertEqual(host_pressure.dilation(), 10.0)

    def test_a_budget_is_the_written_one_times_the_factor(self) -> None:
        with mock.patch.object(host_pressure, "dilation", return_value=10.0):
            self.assertEqual(host_pressure.dilated(60.0), 600.0)
            self.assertEqual(host_pressure.dilated(0.0), 0.0)

    def test_reset_cache_is_harmless(self) -> None:
        host_pressure.reset_cache()
        self.assertEqual(host_pressure.dilation(), host_pressure.GENEROUS_STALL_FACTOR)


class Pinning(unittest.TestCase):

    def test_a_pinned_factor_replaces_the_constant(self) -> None:
        with mock.patch.dict(os.environ, {host_pressure.PINNED_DILATION_VARIABLE: "4"}):
            self.assertEqual(host_pressure.dilation(), 4.0)
            self.assertEqual(host_pressure.dilated(30.0), 120.0)

    def test_a_pinned_factor_stays_inside_the_ceiling_and_floor(self) -> None:
        for pinned, expected in (("0.1", 1.0), ("999", host_pressure.MAXIMUM_DILATION)):
            with self.subTest(pinned=pinned):
                with mock.patch.dict(os.environ, {host_pressure.PINNED_DILATION_VARIABLE: pinned}):
                    self.assertEqual(host_pressure.dilation(), expected)

    def test_an_unusable_pin_is_ignored_rather_than_fatal(self) -> None:
        for unusable in ("as-long-as-needed", "nan", "inf"):
            with self.subTest(pin=unusable):
                with mock.patch.dict(os.environ, {host_pressure.PINNED_DILATION_VARIABLE: unusable}):
                    self.assertEqual(host_pressure.dilation(), host_pressure.GENEROUS_STALL_FACTOR)


class TimeoutReport(unittest.TestCase):

    def test_an_unstretched_budget_reads_exactly_as_it_always_did(self) -> None:
        self.assertEqual(
            host_pressure.timeout_report("guest command", 60.0, 60.0),
            "guest command exceeded its 60-second deadline",
        )

    def test_a_generous_budget_says_so_so_the_reader_knows_it_is_a_stall(self) -> None:
        report = host_pressure.timeout_report("guest command", 60.0, 600.0)
        self.assertEqual(
            report,
            "guest command exceeded its 600-second deadline; the 60-second "
            "budget was made 10× generous, so running past it is a hard stall, "
            "not a slow host",
        )

    def test_the_report_never_blames_the_host(self) -> None:
        report = host_pressure.timeout_report("guest command", 60.0, 600.0)
        self.assertNotIn("load", report)
        self.assertNotIn("core", report)


class DeclarationHalves(unittest.TestCase):
    """This module and the Mutator's must not drift apart."""

    def _rust_const(self, name: str) -> float:
        rust = RUST_HALF.read_text(encoding="utf-8")
        declared = re.search(rf"{name}: f64 = ([0-9.]+);", rust)
        self.assertIsNotNone(declared, f"{name} not found in the Rust half")
        assert declared is not None
        return float(declared.group(1))

    def test_both_halves_use_the_same_flat_factor(self) -> None:
        self.assertEqual(self._rust_const("GENEROUS_STALL_FACTOR"), host_pressure.GENEROUS_STALL_FACTOR)

    def test_both_halves_bound_a_pin_at_the_same_ceiling(self) -> None:
        self.assertEqual(self._rust_const("MAXIMUM_DILATION"), host_pressure.MAXIMUM_DILATION)

    def test_both_halves_read_the_same_pin(self) -> None:
        rust = RUST_HALF.read_text(encoding="utf-8")
        self.assertIn(f'"{host_pressure.PINNED_DILATION_VARIABLE}"', rust)

    def test_neither_half_still_reads_a_load_average(self) -> None:
        rust = RUST_HALF.read_text(encoding="utf-8")
        self.assertNotIn("/proc/loadavg", rust)
        self.assertNotIn("loadavg", Path(host_pressure.__file__).read_text(encoding="utf-8"))


class GuestBudgets(unittest.TestCase):

    def test_a_guest_command_is_given_a_generous_budget(self) -> None:
        sys.path.insert(0, os.fspath(ROOT / "tests/vm"))
        import vm_test  # noqa: F401  (sets the harness import path)
        import vm_transport

        recorded: dict[str, float] = {}

        def runner(*_args: object, **kwargs: object) -> subprocess.CompletedProcess:
            recorded["timeout"] = float(kwargs["timeout"])
            raise subprocess.TimeoutExpired(["ssh"], float(kwargs["timeout"]))

        transport = vm_transport.MultiplexedSsh(
            key=Path("key"),
            port=1,
            known_hosts=Path("known_hosts"),
            control_path=Path("control"),
            log_path=Path("log"),
            metrics=vm_transport.TransportMetrics(),
            runner=runner,
        )
        with (
            mock.patch.object(transport, "_ensure_started"),
            mock.patch.object(host_pressure, "dilation", return_value=10.0),
        ):
            with self.assertRaises(RuntimeError) as raised:
                transport.command("true", timeout=60.0)

        self.assertEqual(recorded["timeout"], 600.0)
        self.assertIn("600-second deadline", str(raised.exception))
        self.assertIn("60-second budget was made 10× generous", str(raised.exception))
