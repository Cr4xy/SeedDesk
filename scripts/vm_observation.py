"""
Fixed, content-free VM timing schema: host boundaries use host CLOCK_MONOTONIC, journal boundaries
use guest CLOCK_MONOTONIC, and command intervals use guest CLOCK_BOOTTIME (suspend-inclusive,
centisecond resolution).
Never subtract absolute readings across different domains; journald's timestamp is receipt time, not
application operation start time.
"""

from dataclasses import asdict, dataclass


@dataclass
class ObservationTiming:
    host_request_ns: int = 0
    host_response_ns: int = 0
    guest_started_ns: int = 0
    guest_finished_ns: int = 0
    command_attempts: int = 0
    command_timed_attempts: int = 0
    guest_operation_ns: int = 0
    guest_timer_resolution_ns: int = 0
    host_round_trip_ns: int = 0
    host_retry_sleep_ns: int = 0
    host_reconnect_ns: int = 0
    host_predicate_ns: int = 0
    predicate_evaluations: int = 0
    host_match_ns: int = 0
    host_frontier_arrival_ns: int = 0
    host_frontier_visible_ns: int = 0
    guest_frontier_journal_ns: int = 0
    guest_frontier_relay_ns: int = 0
    frontier_sequence: int = 0
    initial_sequence: int = 0
    wakeups: int = 0
    host_barrier_arrival_ns: int = 0
    guest_barrier_journal_ns: int = 0
    guest_barrier_relay_ns: int = 0
    recovery_barriers: int = 0
    stream_restarts: int = 0
    requested_window_ns: int = 0
    negative_window: int = 0
    matched_initial_snapshot: int = 0
    polling_fallback: int = 0
    snapshot_builds: int = 0
    snapshot_reuses: int = 0
    host_snapshot_build_ns: int = 0
    command_timeouts: int = 0

    def dictionary(self) -> dict[str, object]:
        values = asdict(self)
        if any(type(value) is not int or value < 0 for value in values.values()):
            raise ValueError("VM observation timing requires nonnegative integer fields")
        return {
            "schema": 1,
            "host_clock": "host_monotonic",
            "guest_journal_clock": "guest_boot_monotonic",
            "guest_command_clock": "guest_boottime",
            "one_way_delivery": "unmeasured_unsynchronized_clocks",
            **values,
        }
