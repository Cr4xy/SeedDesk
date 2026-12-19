from __future__ import annotations

from . import account_locations as locations

from collections.abc import Callable
import json
import re
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .operation import event_seconds
from .configuration import Clock, SYSTEM_CLOCK
from .core import require
from .journal import wait_for_guest_path
from .terminal import submit_terminal_command
from .visual_constants import ACTION_OUTCOME_TIMEOUT, SEEDTERM_PROCESS_PATTERN


def _wait_for_cgroup_sent_bytes(
    network_document: Callable[[], dict[str, object]],
    group_sample: Callable[[dict[str, object], int], dict[str, object] | None],
    identity: int,
    earlier: int,
    *,
    minimum_increase: int = 1,
    seconds: float = 15.0,
    clock: Clock = SYSTEM_CLOCK,
) -> tuple[int, dict[str, object]]:
    """Await a snapshot reaching the full required byte delta; periodic mid-burst snapshots prove
    attribution is live, not that the completed burst was fully counted.
    """

    target = earlier + max(minimum_increase, 1)
    document: dict[str, object] = {}
    sent = earlier
    with bounded_wait(
        MarginKind.NETWORK_STATE, seconds, clock=clock.monotonic
    ) as wait:
        while not wait.expired:
            document = network_document()
            sample = group_sample(document, identity)
            if sample is not None:
                sent = int(sample.get("sent_bytes", earlier))
                if sent >= target:
                    wait.matched = True
                    break
            clock.sleep(0.25)
    return sent, document


def verify_application_network_activity_is_attributed(
    guest: Guest,
) -> None:
    """Verify the shared root-cgroup ingress/egress eBPF map attributes both a SeedDesk terminal
    launch and a non-SeedDesk systemd service sending a completed burst.
    """
    publication = locations.resolve("APPLICATION_NETWORK_ACCOUNTING_PATH")
    state = "/home/seedtest/.local/state/seeddesk-task-manager"
    # Match history-v*.log across private schema versions; the prior background-half check purged
    # inherited versions before this session, avoiding version coupling.
    history = f"{state}/history-v*.log"

    def network_document() -> dict[str, object]:
        read = guest.ssh(f"sudo cat {publication}", check=False)
        try:
            document = json.loads(read.stdout)
        except (TypeError, json.JSONDecodeError):
            return {}
        return document if isinstance(document, dict) else {}

    def cgroup_path(pid: int) -> tuple[str, str]:
        membership = guest.ssh(f"cat /proc/{pid}/cgroup").stdout
        matched = re.search(r"^0::(/.*)$", membership, re.MULTILINE)
        require(
            matched is not None,
            f"process {pid} has no unified cgroup membership: {membership!r}",
            "keep every measured workload in the unified cgroup hierarchy",
            f"cat /proc/{pid}/cgroup; sudo cat {publication}",
        )
        assert matched is not None
        return matched.group(1), membership

    def cgroup_id(path: str) -> int:
        named = "/sys/fs/cgroup" + path
        return int(guest.ssh(f"stat -Lc %i {shlex.quote(named)}").stdout.strip())

    def group_sample(
        document: dict[str, object], identity: int
    ) -> dict[str, object] | None:
        groups = document.get("groups")
        if not isinstance(groups, list):
            return None
        return next(
            (
                group
                for group in groups
                if isinstance(group, dict) and group.get("cgroup_id") == identity
            ),
            None,
        )

    def wait_for_sent_bytes(
        identity: int,
        earlier: int,
        *,
        minimum_increase: int = 1,
        seconds: float = 15.0,
    ) -> tuple[int, dict[str, object]]:
        return _wait_for_cgroup_sent_bytes(
            network_document,
            group_sample,
            identity,
            earlier,
            minimum_increase=minimum_increase,
            seconds=seconds,
        )

    def attributed_to(path: str, seconds: float = 20.0) -> tuple[int, int, int] | None:
        attributed: tuple[int, int, int] | None = None
        with bounded_wait(MarginKind.GUEST_FILE, seconds) as wait:
            while not wait.expired:
                recent = guest.ssh(f"sudo tail -n 30 {history}", check=False).stdout
                for line in reversed(recent.splitlines()):
                    _, separator, suffix = line.partition("\t")
                    if not separator:
                        continue
                    try:
                        process_history = json.loads(suffix)
                    except json.JSONDecodeError:
                        continue
                    processes = process_history.get("p", [])
                    if process_history.get("w") is None or not isinstance(processes, list):
                        continue
                    for process in processes:
                        # The stored process keeps its first eight positions
                        # as later versions append to it (disk use, v11).
                        if not isinstance(process, list) or len(process) < 8:
                            continue
                        pid, received, sent = process[0], process[6], process[7]
                        if not all(isinstance(value, int) for value in (pid, received, sent)):
                            continue
                        if received + sent <= 0:
                            continue
                        membership = guest.ssh(f"cat /proc/{pid}/cgroup", check=False).stdout
                        if re.search(rf"^0::{re.escape(path)}$", membership, re.MULTILINE):
                            attributed = (pid, received, sent)
                            break
                    if attributed is not None:
                        break
                if attributed is not None:
                    wait.matched = True
                    break
                time.sleep(0.5)
        return attributed

    terminal_pid = int(
        guest.ssh(
            f"pgrep -n -U seedtest -f '{SEEDTERM_PROCESS_PATTERN}'"
        ).stdout.strip()
    )
    terminal_path, membership = cgroup_path(terminal_pid)
    matched = re.search(
        r"(?:^|/)seeddesk-applications/launch-(\d+)(?:/|$)",
        membership,
        re.MULTILINE,
    )
    require(
        matched is not None,
        f"the launched terminal is not in an application accounting cgroup: {membership!r}",
        "place each registered launch below the login session before it execs",
        f"cat /proc/{terminal_pid}/cgroup; sudo cat {publication}",
    )
    assert matched is not None
    terminal_cgroup = cgroup_id(terminal_path)

    before: dict[str, object] = {}
    with bounded_wait(MarginKind.NETWORK_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the machine-wide accounting document")) as wait:
        while not wait.expired:
            before = network_document()
            if before.get("available") is True and before.get("coverage") == "machine":
                wait.matched = True
                break
            time.sleep(0.25)
    require(
        before.get("available") is True and before.get("coverage") == "machine",
        f"the broker published no usable machine-wide accounting document: {before!r}",
        "attach one shared counter pair at the root of the unified cgroup hierarchy",
        f"sudo cat {publication}; journalctl -t seeddesk -o cat | grep application_network",
    )
    before_sample = group_sample(before, terminal_cgroup)
    sent_before = int(before_sample.get("sent_bytes", 0)) if before_sample else 0
    # Let Task Manager observe an overall baseline even when this particular
    # cgroup has not sent a packet and therefore has no map entry yet.
    time.sleep(1.5)

    marker = "/home/seedtest/seeddesk-network-attributed"
    guest.ssh(f"rm -f {marker}")
    require(
        submit_terminal_command(
            guest,
            "python3 -c \"import socket;s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);"
            "[s.sendto(b'x'*1200,('10.0.2.2',9)) for _ in range(512)]\""
            f" && touch {marker}",
            marker,
            seconds=15.0,
        ),
        "the focused terminal did not finish its deterministic network burst",
        "keep the real application keyboard route working while accounting its descendants",
        f"test -e {marker}; journalctl -t seeddesk -o cat",
    )

    sent_after, after = wait_for_sent_bytes(terminal_cgroup, sent_before)
    require(
        sent_after > sent_before,
        f"terminal cgroup {terminal_cgroup}'s sent counter stayed at {sent_before}: {after!r}",
        "key admitted egress packet lengths by the socket's cgroup id",
        f"sudo cat {publication}; cat /proc/{terminal_pid}/cgroup; journalctl -t seeddesk -o cat | grep application_network",
    )
    attributed = attributed_to(terminal_path)
    guest.ssh(f"rm -f {marker}")
    require(
        attributed is not None,
        f"Task Manager recorded no network rate for terminal cgroup {terminal_cgroup}",
        "subtract successive cgroup counters and retain the busiest workloads with each graph sample",
        f"sudo tail -n 20 {history}; sudo cat {publication}",
    )

    unit = "seeddesk-network-attribution-probe.service"
    completion_path = "/run/seeddesk-network-attribution-complete"
    packets = 4096
    guest.ssh(
        f"sudo systemctl stop {unit} >/dev/null 2>&1 || true; "
        f"sudo systemctl reset-failed {unit} >/dev/null 2>&1 || true; "
        f"sudo rm -f {completion_path}"
    )
    program = (
        "import os,socket,time;time.sleep(2);s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);"
        f"[s.sendto(b'x'*1200,('10.0.2.2',9)) for _ in range({packets})];"
        f"staged='{completion_path}.partial';"
        "output=open(staged,'w');output.close();"
        f"os.replace(staged,'{completion_path}');"
        "time.sleep(20)"
    )
    guest.ssh(
        "sudo systemd-run --quiet "
        f"--unit={unit} --property=Type=simple /usr/bin/python3 -c {shlex.quote(program)}"
    )
    service_pid = 0
    with bounded_wait(MarginKind.PROCESS_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the system service's main process")) as wait:
        while not wait.expired:
            shown = guest.ssh(
                f"systemctl show {unit} -p MainPID --value", check=False
            ).stdout.strip()
            service_pid = int(shown) if shown.isdigit() else 0
            if service_pid > 0:
                wait.matched = True
                break
            time.sleep(0.2)
    require(
        service_pid > 0,
        "the independent system service did not start",
        "keep the VM's transient-service probe available for machine-wide attribution",
        f"systemctl status {unit}; journalctl -u {unit} -o cat",
    )
    service_path, _ = cgroup_path(service_pid)
    require(
        "seeddesk-applications" not in service_path,
        f"the independent service unexpectedly entered SeedDesk's cgroup: {service_path}",
        "run the coverage probe as an ordinary system service outside SeedDesk",
        f"cat /proc/{service_pid}/cgroup",
    )
    service_cgroup = cgroup_id(service_path)
    require(
        wait_for_guest_path(guest, completion_path, present=True, seconds=15.0),
        "the independent service did not finish its network burst",
        "keep the root cgroup program packet-admitting under sustained traffic",
        f"systemctl status {unit}; journalctl -u {unit} -o cat",
    )
    service_sent, service_document = wait_for_sent_bytes(
        service_cgroup,
        0,
        minimum_increase=packets * 1200,
    )
    require(
        service_sent >= packets * 1200,
        f"the non-SeedDesk service cgroup recorded only {service_sent} bytes: {service_document!r}",
        "count sockets from every descendant of the machine cgroup, not only SeedDesk launches",
        f"sudo cat {publication}; cat /proc/{service_pid}/cgroup",
    )
    service_attributed = attributed_to(service_path)
    guest.ssh(
        f"sudo systemctl stop {unit} >/dev/null 2>&1 || true; sudo rm -f {completion_path}"
    )
    require(
        service_attributed is not None,
        f"Task Manager recorded no process rate for non-SeedDesk cgroup {service_cgroup}",
        "resolve every published cgroup id to its representative running process",
        f"sudo tail -n 30 {history}; sudo cat {publication}",
    )
