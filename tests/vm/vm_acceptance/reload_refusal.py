"""Broker enforces undilated 20s snapshot and 10s first-exchange silence bounds; under host disk
saturation (e.g. 20 concurrent guests), healthy candidates can time out. Retries occur only when
both a reload clock refusal and guest I/O pressure confirm disk starvation within the operation
deadline.
"""
from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

REFUSED_BY_A_RELOAD_CLOCK = (
    "exceeded the generation snapshot deadline",
    "desktop generation response read timed out",
)
# Minimum I/O stall seconds before attributing a clock refusal to disk starvation rather than the
# candidate: healthy guests spend milliseconds, whereas starved refusals took many seconds.
STARVED_IO_SECONDS = 1.0

# Reads the guest's I/O pressure. `/proc/pressure/io` is the kernel's own
# account; its `some total=` is microseconds during which at least one task
# waited on I/O.
READ_IO_PRESSURE = "cat /proc/pressure/io"


def io_stall_microseconds(pressure: str) -> int | None:
    for line in pressure.splitlines():
        kind, *fields = line.split()
        if kind != "some":
            continue
        for field in fields:
            name, _, value = field.partition("=")
            if name == "total" and value.isdigit():
                return int(value)
    return None


def guest_io_stall_microseconds(guest) -> int | None:
    result = guest.ssh(READ_IO_PRESSURE, check=False)
    if result.returncode != 0:
        return None
    return io_stall_microseconds(result.stdout)


@dataclass(frozen=True)
class RefusedAttempt:

    error: str
    stall_before: int | None
    stall_after: int | None

    @property
    def names_a_reload_clock(self) -> bool:
        return any(fragment in self.error for fragment in REFUSED_BY_A_RELOAD_CLOCK)

    @property
    def stalled_seconds(self) -> float | None:
        if self.stall_before is None or self.stall_after is None:
            return None
        return max(0, self.stall_after - self.stall_before) / 1_000_000

    @property
    def starved(self) -> bool:
        stalled = self.stalled_seconds
        return self.names_a_reload_clock and stalled is not None and stalled >= STARVED_IO_SECONDS

    def failure(self, what: str) -> str:
        stalled = self.stalled_seconds
        if not self.names_a_reload_clock:
            return f"{what} was refused: {self.error}"
        if stalled is None:
            return (f"{what} was refused when one of the broker's reload clocks ran out, "
                    f"and the guest could not report its I/O pressure to say whether its "
                    f"disk was the cause: {self.error}")
        return (f"{what} was refused when one of the broker's reload clocks ran out "
                f"although the guest spent only {stalled:.1f} s stalled on its disk, so "
                f"the candidate itself was slow: {self.error}")


def repeat_starved_refusals(
    attempt: Callable[[], str | None],
    stall: Callable[[], int | None],
    check_deadline: Callable[[], None],
    what: str,
) -> int:
    """Run attempt (returns None when active, or broker refusal text) until active, retrying only
    starved refusals. Returns retry count and raises with the broker's words on any other refusal.
    """
    repeated = 0
    while True:
        check_deadline()
        before = stall()
        error = attempt()
        if error is None:
            return repeated
        refused = RefusedAttempt(error, before, stall())
        if not refused.starved:
            raise RuntimeError(refused.failure(what))
        repeated += 1
