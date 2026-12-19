from __future__ import annotations

from dataclasses import dataclass
import json
import math
import shlex
import re
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from host_pressure import dilated

from .application_operations import ApplicationObserver, ProcessIdentity
from .causal_wait import await_condition
from .configuration import AGENT_MODELS
from .operation import operation_scope
from .core import require
from .light_observer import guest_control_span
from .margins import MarginKind, bounded_wait
from .journal import (
    journal_record,
    wait_for_journal,
)
from .keyboard import (
    press_key,
    type_text,
)
from .mutator_pointer import click_mutator_position
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    MUTATOR_CHAT_LIST_TOP,
)

MUTATOR_AGENT_PATTERNS = {
    # Chat Codex app-servers carry -c MCP-server overrides while usage-reading app-servers carry
    # none; matching -c distinguishes them alongside the PID-namespace check below.
    "codex": (
        "'^/usr/bin/python3 /home/seedtest/\\.nvm/versions/node/v24\\.18\\.1/bin/codex"
        " -c .* app-server$'"
    ),
    # A Claude chat streams partial messages; the usage reading, a control
    # session the Mutator also runs in a PID namespace of its own, never does.
    "claude": (
        "'^/usr/bin/python3 /home/seedtest/\\.local/bin/claude --print .*"
        "--include-partial-messages( |$)'"
    ),
}
# Account readings run providers in the same bwrap sandbox under the Mutator frontend rather than a
# chat host, so query this pattern under a chat host PID only to avoid transiently matching
# readings.
MUTATOR_CHAT_AGENT_CHILD = (
    "'^/usr/bin/bwrap .*/home/seedtest/"
    "(\\.nvm/versions/node/v24\\.18\\.1/bin/codex|\\.local/bin/claude)( |$)'"
)
# The sidebar rows the restored chats occupy, oldest first. The list starts at
# MUTATOR_CHAT_LIST_TOP with CHAT_ROW_HEIGHT (48) rows CHAT_ROW_GAP (7) apart;
# derive every vertical center from the shared list origin.
MUTATOR_CHAT_ROWS = tuple(MUTATOR_CHAT_LIST_TOP + 24 + row * 55 for row in range(5))
# The center of the sidebar's second button, mirrored from NEW_APP_TOP (76)
# and NEW_APP_HEIGHT (44): the (+) New App button standing under (+) New Chat.
MUTATOR_NEW_APP_BUTTON = (110, 98)
MUTATOR_NEW_APP_FORM_PATTERN = (
    r"mutator_new_app_picker_opened [^\n]*"
    r"create=(-?[0-9]+),(-?[0-9]+),([0-9]+),([0-9]+)"
)
# Bottom-pinned sidebar row centers above the window bottom: Archive = SIDEBAR_PADDING (14) +
# ARCHIVE_ROW_HEIGHT (40)/2 = 34; Merge Manager = 14 + 40 + MANAGER_ROW_BOTTOM_GAP (12) +
# MANAGER_ROW_HEIGHT (48)/2 = 90.
MUTATOR_ARCHIVE_ROW_RISE = 34
MUTATOR_MANAGER_ROW_RISE = 90
# The local time each message reached its agent under, as the double recorded
# it beside the message. Rust unit tests prove how the line is written; this
# layer proves a real chat process is actually handed one.
MUTATOR_SEND_TIME = re.compile(r"\[Sent \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [+-]\d{2}:\d{2}\]")
# The repository-scoped daemon has the first name in an installed generation
# and the second in Cargo's development output. Linux `comm` may truncate the
# latter, so both are matched as prefixes in a single process-table sample.
MERGE_MANAGER_COMMAND_PREFIXES = ("merge-manager", "seeddesk-merge")


@dataclass(frozen=True)
class MutatorProcessForest:

    session: str
    roots: tuple[ProcessIdentity, ...]
    processes: tuple[ProcessIdentity, ...]
    persistent: tuple[ProcessIdentity, ...] = ()


MUTATOR_FRONTEND_PARENT = r'''
import json, os, sys
from pathlib import Path

pid, birth, root = json.loads(sys.argv[1])
def read(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    if fields[0] in ("Z", "X", "x"):
        raise RuntimeError("a Mutator window process exited before lineage admission")
    return int(fields[19]), int(fields[1])

before = read(pid)
if before[0] != birth or before[1] <= 1:
    raise RuntimeError("the retained native frontend changed birth or lost its parent")
parent = before[1]
parent_before = read(parent)
if parent == root:
    status = Path(f"/proc/{parent}/status").read_text()
    uids = next(line.split()[1:] for line in status.splitlines() if line.startswith("Uid:"))
    parent_exe = Path(f"/proc/{parent}/exe").stat()
    frontend_exe = Path(f"/proc/{pid}/exe").stat()
    if (len(uids) != 4 or any(int(uid) != os.getuid() for uid in uids[:3])
            or (parent_exe.st_dev, parent_exe.st_ino) != (frontend_exe.st_dev, frontend_exe.st_ino)):
        raise RuntimeError("the canonical root is not the account's actual Mutator guardian")
if read(pid) != before or read(parent) != parent_before:
    raise RuntimeError("the frontend parent changed during lineage admission")
print(json.dumps([parent, parent_before[0]]))
'''


def capture_mutator_guardian(guest, instance, *, observer, deadline):
    """Joins a canonical launch to the native frontend's parent guardian (broker holds the spawner
    or pre-install isolation wrapper; names or journal PIDs cannot substitute). Keep instance
    unchanged for launch retirement and crash-capsule identity.
    """
    instance.check(guest)
    root, frontend = instance.process, instance.client_process
    if instance.application != "mutator" or root is None or frontend is None or root == frontend:
        raise RuntimeError("the Mutator window has no distinct canonical root and native frontend")
    with operation_scope(deadline, guest=guest):
        def parent_birth():
            answer = guest.ssh("python3 -c " + shlex.quote(MUTATOR_FRONTEND_PARENT) + " "
                               + shlex.quote(json.dumps([frontend.pid, frontend.start_ticks, root.pid])))
            row = json.loads(answer.stdout)
            if type(row) is not list or len(row) != 2:
                raise RuntimeError("the native frontend supplied no exact guardian birth")
            return ProcessIdentity(*row)

        guardian = parent_birth()
        for _ in range(2):
            current = observer.refresh(instance, deadline)
            if (current is None or current.process != root
                    or current.client_process != frontend):
                raise RuntimeError("the canonical Mutator window changed during lineage admission")
            root.require_current(guest)
            frontend.require_current(guest)
            processes, _ = capture_process_forest(guest, (root,), deadline=deadline)
            if guardian == frontend or not {guardian, frontend}.issubset(processes):
                raise RuntimeError("the guardian and native frontend do not belong to this canonical launch")
            if parent_birth() != guardian:
                raise RuntimeError("the native frontend was reparented during lineage admission")
            guardian.require_current(guest)
        current = observer.refresh(instance, deadline)
        if (current is None or current.process != root or current.client_process != frontend):
            raise RuntimeError("the canonical Mutator window changed after its process census")
        root.require_current(guest)
        guardian.require_current(guest)
        frontend.require_current(guest)
        return guardian


def capture_mutator_guardians(guest, *, observer, deadline):
    snapshot = observer.read(deadline)
    serials = frozenset(launch["serial"] for launch in snapshot["launches"])
    guardians = {}
    for launch in snapshot["launches"]:
        if launch["application_id"] != "mutator":
            continue
        instances = observer.candidates(snapshot, "mutator",
                                        excluding=serials - {launch["serial"]})
        for instance in instances:
            guardian = capture_mutator_guardian(guest, instance, observer=observer, deadline=deadline)
            if guardian in guardians:
                raise RuntimeError("a guardian belongs to more than one canonical Mutator window")
            guardians[guardian] = instance
    return guardians


def capture_process_forest(guest, roots, *, deadline, excluded=()):
    """Exclusions require full published manager identities including executable inode (never comm
    or reusable PIDs); guest rechecks root liveness post-census, and captured descendants keep their
    original births even if they exit or detach mid-read.
    """
    roots = tuple(dict.fromkeys(roots))
    if not roots or any(type(root) is not ProcessIdentity for root in roots):
        raise ValueError("a process census needs exact nonempty root births")
    with operation_scope(deadline, guest=guest):
        request = dict(roots=[[p.pid, p.start_ticks] for p in roots], excluded=list(excluded))
        result = guest.ssh("python3 -c " + shlex.quote(PROCESS_FOREST_CENSUS) + " "
                           + shlex.quote(json.dumps(request, separators=(",", ":"))))
        value = json.loads(result.stdout)
        if type(value) is not dict or set(value) != {"processes", "persistent"}:
            raise RuntimeError("the process census returned incomplete evidence")
        parsed = []
        for name in ("processes", "persistent"):
            rows = value[name]
            if type(rows) is not list or any(type(row) is not list or len(row) != 2 for row in rows):
                raise RuntimeError("the process census returned malformed births")
            identities = tuple(ProcessIdentity(*row) for row in rows)
            if len(set(identities)) != len(identities):
                raise RuntimeError("the process census repeated a birth")
            parsed.append(identities)
        if not set(roots).issubset(parsed[0]) or set(parsed[0]) & set(parsed[1]):
            raise RuntimeError("the process census lost a root or excluded an owned birth")
        return tuple(parsed)


def capture_mutator_session(guest, *, deadline, project_root="/home/seedtest/SeedDesk"):
    with operation_scope(deadline, guest=guest):
        observer = ApplicationObserver(guest)
        before = observer.read(deadline)
        roots = tuple(observer.process(launch) for launch in before["launches"]
                      if launch["application_id"] == "mutator")
        if not roots or any(root is None for root in roots):
            raise RuntimeError("the current broker has no live canonical Mutator roots")
        owner_result = guest.ssh(
            "/opt/seeddesk/seeddesk-merge-manager --repo " + shlex.quote(project_root)
            + " owner-status")
        owner = json.loads(owner_result.stdout)
        if type(owner) is not dict or type(owner.get("schema")) is not int or owner["schema"] != 1:
            raise RuntimeError("the persistent manager supplied no supported owner record")
        if owner.get("status") == "owned":
            record = owner.get("owner")
            fields = ("pid", "start_ticks", "executable_device", "executable_inode")
            if (type(record) is not dict or type(record.get("schema")) is not int or record["schema"] != 1
                    or any(type(record.get(name)) is not int or record[name] < 0 for name in fields)
                    or record["pid"] <= 0):
                raise RuntimeError("the persistent manager owner identity is incomplete")
            excluded = [{name: record[name] for name in fields}]
        elif owner.get("status") == "free":
            excluded = []
        else:
            raise RuntimeError("the persistent manager owner status is unknown")
        processes, persistent = capture_process_forest(guest, roots, deadline=deadline, excluded=excluded)
        after = observer.read(deadline)
        current = tuple(observer.process(launch) for launch in after["launches"]
                        if launch["application_id"] == "mutator")
        if set(current) != set(roots):
            raise RuntimeError("the Mutator launch roots changed during their process census")
        return MutatorProcessForest(before["session_id"], roots, processes, persistent)


def wait_for_process_births_gone(guest, processes, *, deadline):
    """Opens all exact pidfds before waiting (exited zombies stay pending; an unrelated replacement
    PID proves retirement). Passive only (never signals or repeats actions) and fails on
    non-disappearance /proc errors instead of treating them as absent.
    """
    processes = tuple(dict.fromkeys(processes))
    if any(type(process) is not ProcessIdentity for process in processes):
        raise TypeError("process retirement requires retained ProcessIdentity values")
    if not processes:
        return True
    with operation_scope(deadline, guest=guest):
        request = dict(processes=[[p.pid, p.start_ticks] for p in processes], seconds=deadline.remaining)
        result = guest.ssh("python3 -c " + shlex.quote(PROCESS_BIRTH_RETIREMENT) + " "
                           + shlex.quote(json.dumps(request, separators=(",", ":"))))
        value = json.loads(result.stdout)
        if (type(value) is not dict or set(value) != {"complete", "remaining"}
                or type(value["complete"]) is not bool or type(value["remaining"]) is not list):
            raise RuntimeError("process retirement returned malformed terminal evidence")
        remaining = tuple(ProcessIdentity(*row) for row in value["remaining"])
        if not set(remaining).issubset(processes) or value["complete"] != (not remaining):
            raise RuntimeError("process retirement returned foreign or contradictory evidence")
        return value["complete"]


PROCESS_FOREST_CENSUS = r'''
import json, sys
from pathlib import Path

request = json.loads(sys.argv[1])
def read(pid):
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    except (FileNotFoundError, ProcessLookupError):
        return None
    return (int(fields[19]), int(fields[1]), fields[0])

table = {}
for path in Path("/proc").iterdir():
    if path.name.isdecimal():
        row = read(int(path.name))
        if row is not None:
            table[int(path.name)] = row
roots = {pid for pid, birth in request["roots"]}
for pid, birth in request["roots"]:
    row = table.get(pid)
    if row is None or row[0] != birth or row[2] in ("Z", "X", "x"):
        raise RuntimeError("a retained process root exited or changed birth")
excluded = set()
for owner in request["excluded"]:
    pid = owner["pid"]
    row = table.get(pid)
    if row is None or row[0] != owner["start_ticks"] or row[2] in ("Z", "X", "x"):
        continue
    try:
        executable = Path(f"/proc/{pid}/exe").stat()
    except (FileNotFoundError, ProcessLookupError):
        continue
    if (executable.st_dev, executable.st_ino) != (owner["executable_device"], owner["executable_inode"]):
        raise RuntimeError("the published manager executable identity changed")
    excluded.add(pid)
if roots & excluded:
    raise RuntimeError("a persistent manager cannot exclude a Mutator root")
def descendants(seeds, forbidden):
    selected = set(seeds)
    pending = list(seeds)
    while pending:
        parent = pending.pop()
        for pid, (_, ppid, _) in table.items():
            if ppid == parent and pid not in selected and pid not in forbidden:
                selected.add(pid)
                pending.append(pid)
    return selected
persistent = descendants(excluded, set())
selected = descendants(roots, persistent)
for pid in selected | persistent:
    current = read(pid)
    if pid in roots and (current is None or current[0] != table[pid][0]
                         or current[2] in ("Z", "X", "x")):
        raise RuntimeError("a retained process root retired during its census")
    parent = table[pid][1]
    if parent in selected | persistent and table[parent][0] > table[pid][0]:
        raise RuntimeError("a reused parent PID cannot establish process ancestry")
print(json.dumps({"processes": [[pid, table[pid][0]] for pid in sorted(selected)],
                  "persistent": [[pid, table[pid][0]] for pid in sorted(persistent)]}))
'''


PROCESS_BIRTH_RETIREMENT = r'''
import json, os, select, sys, time
from pathlib import Path

request = json.loads(sys.argv[1])
end = time.monotonic() + request["seconds"]
def birth(pid):
    try:
        return int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19])
    except (FileNotFoundError, ProcessLookupError):
        return None

leases = {}
poller = select.poll()
try:
    remaining = {}
    for pid, expected in request["processes"]:
        if birth(pid) != expected:
            continue
        try:
            descriptor = os.pidfd_open(pid)
        except ProcessLookupError:
            continue
        leases[descriptor] = pid
        if birth(pid) != expected:
            continue
        poller.register(descriptor, select.POLLIN)
        remaining[pid] = expected
    while remaining:
        for pid, expected in tuple(remaining.items()):
            if birth(pid) != expected:
                del remaining[pid]
        if not remaining or time.monotonic() >= end:
            break
        for descriptor, _ in poller.poll(max(0, min(50, int((end - time.monotonic()) * 1000)))):
            # A readable pidfd proves exit, but its zombie must still be reaped.
            poller.unregister(descriptor)
    print(json.dumps({"complete": not remaining, "remaining": sorted(remaining.items())}))
finally:
    for descriptor in leases:
        os.close(descriptor)
'''


def chat_agent_pid(guest: Guest, backend: str) -> str:
    """Chat agents are PID-namespace inits (NSpid has 2+ entries), distinguishing them from
    identical-cmdline unsandboxed usage readings that would otherwise win sort -rn while briefly
    running.
    """
    return guest.ssh(
        f"pgrep -U seedtest -f {MUTATOR_AGENT_PATTERNS[backend]} | sort -rn | "
        "while read pid; do "
        "if grep -qE '^NSpid:[[:space:]]+[0-9]+[[:space:]]+[0-9]+' /proc/$pid/status "
        "2>/dev/null; then echo $pid; break; fi; done",
        check=False,
    ).stdout.strip()


@dataclass(frozen=True)
class ChatProcessTree:
    session: str
    guardian: ProcessIdentity
    host: ProcessIdentity
    provider: ProcessIdentity


def capture_chat_process_tree(guest, backend, identity, journal, *, observer, deadline):
    """Ties the observer to the source operation and current guardian only: cumulative journals can
    hold stale admissions from prior guardians, and duplicate current admissions are ambiguous.
    """
    if re.fullmatch(r"[0-9a-f]{32}", identity) is None:
        raise ValueError("provider discovery needs the exact chat identity")
    with operation_scope(deadline, guest=guest):
        windows = capture_mutator_guardians(guest, observer=observer, deadline=deadline)
        roots = {guardian.pid: guardian for guardian in windows}
        admissions = re.findall(
            rf"mutator_chat_host_started chat={re.escape(identity)} "
            r"guardian_pid=([1-9][0-9]*) host_pid=([1-9][0-9]*)(?:\s|$)", journal,
        )
        admissions = [(guardian, host) for guardian, host in admissions if int(guardian) in roots]
        if len(admissions) != 1:
            raise RuntimeError("the exact chat has no unique admission under its current canonical guardian")
        guardian_pid, host_pid = map(int, admissions[0])
        guardian = roots.get(guardian_pid)
        if guardian is None:
            raise RuntimeError("the admitted chat host belongs to no current canonical guardian")
        forest, _ = capture_process_forest(guest, (guardian,), deadline=deadline)
        hosts = [process for process in forest if process.pid == host_pid and process != guardian]
        if len(hosts) != 1:
            raise RuntimeError("the admitted host is not below its exact current guardian")
        host = hosts[0]
        forest, _ = capture_process_forest(guest, (host,), deadline=deadline)
        request = dict(processes=[[p.pid, p.start_ticks] for p in forest if p != host],
                       pattern=MUTATOR_AGENT_PATTERNS[backend].strip("'"))
        answer = guest.ssh("python3 -c " + shlex.quote(PROVIDER_DISCOVERY) + " "
                           + shlex.quote(json.dumps(request, separators=(",", ":"))))
        value = json.loads(answer.stdout)
        if type(value) is not list or len(value) != 1 or type(value[0]) is not list or len(value[0]) != 2:
            raise RuntimeError("the exact chat host has no unique live provider")
        provider = ProcessIdentity(*value[0])
        if provider not in forest or provider == host:
            raise RuntimeError("provider discovery returned a foreign process birth")
        guardian.require_current(guest)
        host.require_current(guest)
        provider.require_current(guest)
        instance = windows[guardian]
        if capture_mutator_guardian(guest, instance, observer=observer, deadline=deadline) != guardian:
            raise RuntimeError("the admitted chat's guardian left the current canonical launches")
        return ChatProcessTree(instance.session, guardian, host, provider)


def chat_agent_process(guest, backend, identity, fresh_journal, *, observer, deadline):
    return capture_chat_process_tree(guest, backend, identity, fresh_journal,
                                     observer=observer, deadline=deadline).provider


def provider_marker(guest, provider, path, *, deadline, release=False):
    if type(provider) is not ProcessIdentity or type(release) is not bool:
        raise TypeError("provider marker access requires one exact retained birth")
    with operation_scope(deadline, guest=guest):
        request = dict(pid=provider.pid, birth=provider.start_ticks, path=path, release=release)
        answer = guest.ssh("python3 -c " + shlex.quote(PROVIDER_MARKER) + " "
                           + shlex.quote(json.dumps(request, separators=(",", ":"))))
        value = json.loads(answer.stdout)
        if type(value) is not bool or (release and value is not True):
            raise RuntimeError("the exact provider returned no valid marker completion")
        return value


def wait_for_provider_marker(guest, provider, path, *, present, deadline):
    if type(present) is not bool:
        raise TypeError("provider marker observations require an explicit presence outcome")
    await_condition(lambda: provider_marker(guest, provider, path, deadline=deadline),
                    lambda value: value is present, boundary="the exact provider's fixture marker",
                    seconds=deadline.remaining)
    return True


PROVIDER_DISCOVERY = r'''
import json, re, sys
from pathlib import Path
request = json.loads(sys.argv[1])
matches = []
for pid, birth in request["processes"]:
    root = Path(f"/proc/{pid}")
    def current():
        fields = (root / "stat").read_text().rsplit(")", 1)[1].split()
        return int(fields[19]) == birth and fields[0] not in ("Z", "X", "x")
    try:
        if not current():
            continue
        arguments = (root / "cmdline").read_bytes().rstrip(b"\0").replace(b"\0", b" ").decode()
        namespace = re.search(r"^NSpid:\s+([0-9 \t]+)$", (root / "status").read_text(), re.M)
        if current() and namespace and len(namespace.group(1).split()) >= 2 and re.search(request["pattern"], arguments):
            matches.append([pid, birth])
    except (FileNotFoundError, ProcessLookupError):
        pass
print(json.dumps(matches))
'''


PROVIDER_MARKER = r'''
import json, os, re, select, stat, sys
from pathlib import Path
request = json.loads(sys.argv[1])
pid, expected = request["pid"], request["birth"]
path = request["path"]
if re.fullmatch(r"/tmp/[A-Za-z0-9][A-Za-z0-9._-]*", path) is None:
    raise ValueError("provider controls must name one fixture file in its private tmp")
lease = os.pidfd_open(pid)
root = None
def current():
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    if int(fields[19]) != expected or fields[0] in ("Z", "X", "x"):
        raise RuntimeError("the retained provider exited or its PID was reused")
try:
    current()
    root = os.open(f"/proc/{pid}/root", os.O_PATH | os.O_DIRECTORY)
    current()
    poll = select.poll()
    poll.register(lease, select.POLLIN)
    if poll.poll(0):
        raise RuntimeError("the retained provider exited before marker access")
    if request["release"]:
        # The provider creates this empty endpoint inside its private tmp.
        # Do not create or truncate it: absence or prior consumption is a fault.
        descriptor = os.open(path.lstrip("/"), os.O_WRONLY | os.O_NOFOLLOW, dir_fd=root)
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size != 0:
                raise RuntimeError("the provider release endpoint is not an empty regular file")
            if os.write(descriptor, b"x") != 1:
                raise RuntimeError("the provider release was incomplete")
        finally:
            os.close(descriptor)
        result = True
    else:
        try:
            os.stat(path.lstrip("/"), dir_fd=root)
            result = True
        except FileNotFoundError:
            result = False
    current()
    if poll.poll(0):
        raise RuntimeError("the provider exited during marker access")
    print(json.dumps(result))
finally:
    if root is not None:
        os.close(root)
    os.close(lease)
'''


def mutator_frontend_pid(guest: Guest, guardian_pid: str) -> str:
    return guest.ssh(
        f"pgrep -P {guardian_pid} -x mutator-ui || true", check=False
    ).stdout.strip()


def parse_mutator_guardians(process_table: str) -> set[str]:
    """Guardians are the only no-arg mutator role (excluding mutator-ui and reparented source-review
    helpers). Exclude matched children because background helpers between fork() and execve()
    inherit comm=='mutator' and no args, and guardians never spawn guardians.
    """
    candidates: dict[str, str] = {}
    for line in process_table.splitlines():
        fields = line.split(maxsplit=3)
        if len(fields) != 4:
            continue
        pid, parent, command, command_line = fields
        argv = command_line.split()
        if (
            pid.isdigit()
            and parent.isdigit()
            and command == "mutator"
            and len(argv) == 1
            and not argv[0].startswith("[")
        ):
            candidates[pid] = parent
    return {pid for pid, parent in candidates.items() if parent not in candidates}


def mutator_guardian_pids(guest: Guest) -> set[str]:
    table = guest.ssh(
        "ps -U seedtest -o pid=,ppid=,comm=,args=", check=False
    ).stdout
    return parse_mutator_guardians(table)


def parse_process_forest(
    process_table: str,
    roots: set[str],
    *,
    excluded_command_prefixes: tuple[str, ...] = (),
) -> set[str]:
    """Traverses one stable ps snapshot in Python instead of racing pgrep -P across exiting
    processes (e.g., chat host -> bwrap -> provider -> build), excluding persistent subtrees like
    merge-manager without weakening sibling ownership checks.
    """
    children: dict[str, set[str]] = {}
    excluded: set[str] = set()
    for line in process_table.splitlines():
        fields = line.split()
        if len(fields) < 2 or not all(field.isdigit() for field in fields[:2]):
            continue
        pid, parent = fields[:2]
        children.setdefault(parent, set()).add(pid)
        if len(fields) >= 3 and fields[2].startswith(excluded_command_prefixes):
            excluded.add(pid)
    forest = {pid for pid in roots if pid.isdigit()}
    pending = list(forest)
    while pending:
        parent = pending.pop()
        for child in children.get(parent, set()):
            if child not in forest and child not in excluded:
                forest.add(child)
                pending.append(child)
    return forest


def process_forest(
    guest: Guest,
    *roots: str,
    excluded_command_prefixes: tuple[str, ...] = (),
) -> set[str]:
    table = guest.ssh("ps -e -o pid=,ppid=,comm=", check=False).stdout
    return parse_process_forest(
        table,
        set(roots),
        excluded_command_prefixes=excluded_command_prefixes,
    )


def process_is_descendant(guest: Guest, pid: str, ancestor: str) -> bool:
    return pid in process_forest(guest, ancestor) - {ancestor}


def process_set_is_gone(guest: Guest, processes: set[str]) -> bool:
    if not processes:
        return True
    expression = " -a ".join(f"! -e /proc/{pid}" for pid in sorted(processes, key=int))
    return guest.ssh(f"test {expression}", check=False).returncode == 0


def wait_for_process_set_gone(
    guest: Guest, processes: set[str], seconds: float = 20
) -> bool:
    if not processes:
        return True
    if not math.isfinite(seconds) or seconds < 0:
        raise ValueError("a process-exit wait needs a non-negative bounded deadline")
    expression = " -a ".join(
        f"! -e /proc/{pid}" for pid in sorted(processes, key=int)
    )
    looks = int(seconds / 0.1)
    command = f"test {expression}"
    if looks:
        command = (
            f"for _ in $(seq {looks}); do test {expression} && exit 0; "
            f"sleep 0.1; done; test {expression}"
        )
    args = getattr(guest, "__dict__", {}).get("args")
    with guest_control_span(
        getattr(args, "mode", "full"),
        "state_observation_wait",
        purpose="process_exit",
    ) as observation:
        settled = guest.ssh(command, check=False)
        assert observation is not None
        if settled.returncode == 0:
            observation.outcome = "matched"
            return True
        matched = process_set_is_gone(guest, processes)
        observation.outcome = "matched_after_recheck" if matched else "deadline"
        return matched


def process_survivor_report(guest: Guest, processes: set[str]) -> str:
    if not processes:
        return "none captured"
    pids = ",".join(sorted(processes, key=int))
    report = guest.ssh(
        f"ps -o pid=,ppid=,stat=,comm=,args= -p {pids}", check=False
    ).stdout.strip()
    return report or "none"


def mutator_session_processes(guest: Guest) -> set[str]:
    """Excludes the repository-scoped merge manager because it is deliberately persistent across
    windows and sessions.
    """
    return process_forest(
        guest,
        *mutator_guardian_pids(guest),
        excluded_command_prefixes=MERGE_MANAGER_COMMAND_PREFIXES,
    )


def mutator_chat_host_pid(
    journal: str, identity: str, guardian_pid: int | str | None = None
) -> str:
    if guardian_pid is None:
        guardian = r"\d+"
    else:
        require(
            (type(guardian_pid) is int and guardian_pid > 0)
            or (type(guardian_pid) is str
                and re.fullmatch(r"[1-9][0-9]*", guardian_pid) is not None),
            "the Mutator guardian must have a positive process identity",
            "retain the typed fixture PID or canonical PID from process discovery",
            "ps -U seedtest -o pid=,ppid=,comm=,args=",
        )
        # The fixture stays numeric through restoration and consumption. Only
        # this journal text boundary renders it; bool and arbitrary objects
        # cannot become an apparent process identity through coercion.
        guardian = str(guardian_pid)
    matches = re.findall(
        rf"mutator_chat_host_started chat={re.escape(identity)} "
        rf"guardian_pid={guardian} host_pid=(\d+)",
        journal,
    )
    return matches[-1] if matches else ""


def mapped_window_rectangle(journal: str, application_id: str) -> tuple[int, int, int, int] | None:
    """Replays broker window IDs so a later closed window never hides an earlier live sibling behind
    a stale map; falls back to newest-record interpretation for older broker logs lacking window
    IDs.
    """
    live: dict[int, tuple[int, int, int, int]] = {}
    newest_legacy: tuple[int, int, int, int] | None = None
    identified = False
    for line in journal.splitlines():
        if f'"application_id":"{application_id}"' not in line:
            continue
        if '"event":"application_mapped"' in line:
            fields = {
                name: int(value)
                for name, value in re.findall(
                    r'"(window|x|y|width|height)":(-?\d+)', line
                )
            }
            if {"x", "y", "width", "height"} > fields.keys():
                continue
            rectangle = (
                fields["x"],
                fields["y"],
                fields["width"],
                fields["height"],
            )
            if "window" not in fields:
                newest_legacy = rectangle
                continue
            identified = True
            window = fields["window"]
            # Re-mapping one live xdg role makes it the newest candidate too.
            live.pop(window, None)
            live[window] = rectangle
        elif '"event":"application_unmapped"' in line:
            match = re.search(r'"window":(\d+)', line)
            if match is not None:
                identified = True
                live.pop(int(match.group(1)), None)
    if identified:
        newest = next(reversed(live), None)
        return None if newest is None else live[newest]
    return newest_legacy


def surviving_mapped_window_rectangle(
    journal: str, application_id: str
) -> tuple[int, int, int, int] | None:
    """Uses window-ID replay when present; for older broker logs without IDs, retires the newest
    unretired map because the second Mutator window opened over and closed before the first (picking
    the newest destroyed map would click underneath).
    """
    lifecycle = [
        line
        for line in journal.splitlines()
        if f'"application_id":"{application_id}"' in line
        and (
            '"event":"application_mapped"' in line
            or '"event":"application_unmapped"' in line
        )
    ]
    if any(re.search(r'"window":\d+', line) for line in lifecycle):
        return mapped_window_rectangle(journal, application_id)

    mapped: list[tuple[int, int, int, int]] = []
    for line in lifecycle:
        if '"event":"application_mapped"' in line:
            fields = {
                name: int(value)
                for name, value in re.findall(r'"(x|y|width|height)":(-?\d+)', line)
            }
            if {"x", "y", "width", "height"} <= fields.keys():
                mapped.append(
                    (fields["x"], fields["y"], fields["width"], fields["height"])
                )
        elif '"event":"application_unmapped"' in line and mapped:
            mapped.pop()
    return mapped[-1] if mapped else None


def application_started_pids(journal: str, application_id: str) -> list[int]:
    """Read launch PIDs from event fields, never from the enclosing trace span."""
    pids: list[int] = []
    for line in journal.splitlines():
        if '"event":"application_process_started"' not in line:
            continue
        record = journal_record(line)
        if record is None:
            continue
        fields = record.get("fields")
        if not isinstance(fields, dict) or fields.get("application_id") != application_id:
            continue
        pid = fields.get("pid")
        if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0:
            pids.append(pid)
    return pids


def application_client_pid(
    journal: str, application_id: str, launch_pid: int
) -> int | None:
    expected_application = f'Some("{application_id}")'
    expected_launch = f"Some({launch_pid})"
    for line in reversed(journal.splitlines()):
        if '"event":"wayland_client_connected"' not in line:
            continue
        record = journal_record(line)
        if record is None:
            continue
        fields = record.get("fields")
        if not isinstance(fields, dict):
            continue
        if (
            fields.get("application_id") != expected_application
            or fields.get("launch_pid") != expected_launch
        ):
            continue
        pid = fields.get("pid")
        if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0:
            return pid
    return None


def submit_existing_chat_message(
    guest: Guest,
    journal: str,
    identity: str,
    text: str,
    *,
    seconds: float | None = None,
) -> str:
    """Type one message once and retry Enter until Mutator durably admits it.

    The emulated keyboard's short host-timed pulse can disappear while a
    loaded guest is recreating the chat's checkout and provider. The complete
    draft must not be typed twice: if the first Enter reached Mutator but its
    startup could not finish yet, that draft deliberately remains in the
    field. Retrying only Enter is harmless after admission too, because an
    existing chat's now-empty field sends nothing.
    """
    admitted = f"mutator_durable_submit_admitted chat={identity} request="
    admitted_before = journal.count(admitted)
    type_text(guest, text)
    if seconds is None:
        seconds = dilated(30.0)
    with bounded_wait(MarginKind.MUTATOR_STATE, seconds) as wait:
        while True:
            press_key(guest, "ret")
            remaining = wait.remaining
            # Retried Enter wait uses exact written seconds without dilation; stretching it would
            # delay lost-key retries tenfold.
            journal, accepted = wait_for_journal(
                guest,
                journal,
                lambda log: log.count(admitted) > admitted_before,
                min(2.0, remaining),
                branches=True,
            )
            if accepted:
                wait.matched = True
                return journal
            if remaining <= 0:
                break
    require(
        False,
        "the emulated Enter key never made Mutator durably accept the chat message",
        "inspect the guest keyboard input path and Mutator's durable submission diagnostics",
        "journalctl -t seeddesk -o cat",
    )
    return journal


def resume_recorded_conversations(
    guest: Guest,
    journal: str,
    *,
    chats: list[tuple[str, str]],
    retired_processes,
    retained_chats,
    deadline,
) -> str:
    """Resumes the two original durable sessions via Super+A and Continue using source-side session
    IDs/bytes, proving old births retired and new guardian/host/provider ownership plus reply
    without starting any fixture process (installed guardian/Guest keep custody).
    """
    from contextlib import ExitStack
    from .application_operations import ApplicationObserver, new_journal_lines
    from .causal_wait import await_condition
    from .consent import read_consent_evidence
    from .resumed_conversation import resumed_conversation_complete, resumed_turn_completed
    from .journal import journal_snapshot
    from .operation import operation_scope

    originals = {chat.identity: chat for chat in retained_chats}
    if (len(originals) != len(retained_chats) or len(chats) != len(originals)
            or {identity for _, identity in chats} != set(originals)
            or any(originals[identity].model != model
                   or originals[identity].backend != AGENT_MODELS[model][0]
                   for model, identity in chats)):
        raise RuntimeError("resume did not receive exactly the retained original conversations")
    with operation_scope(deadline, guest=guest):
        require(wait_for_process_births_gone(guest, retired_processes, deadline=deadline),
                "the original Mutator process births were not retired before resume",
                "reap the original guardian, hosts, providers and sampled descendants",
                "ps -ef --forest")
        # Retain the installed scenario's broader absence witness until the
        # complete original login-scope creator fence has its own proof. This
        # query grants no process ownership and selects no replacement PID.
        require(not mutator_guardian_pids(guest),
                "a Mutator guardian still exists before the replacement window opens",
                "retire every old guardian as well as the captured original births",
                "ps -ef --forest")
        require(guest.ssh("/opt/seeddesk/account-session active", check=False).returncode == 0,
                "the replacement SeedDesk session is not running",
                "keep the installed replacement active through conversation resume",
                "systemctl status seeddesk-login@seedtest.service")
        observer = ApplicationObserver(guest)
        initial = observer.read(deadline)
        if any(launch["application_id"] == "mutator" for launch in initial["launches"]):
            raise RuntimeError("the replacement session already has a Mutator launch")
        if any(chat.tree.session == initial["session_id"] for chat in retained_chats):
            raise RuntimeError("resume still observes the original broker session")

        before_open = journal_snapshot(guest)
        mapped = r'"event":"application_mapped"[^\n]*"application_id":"mutator"'
        press_key(guest, "meta_l-a")
        journal, opened = wait_for_journal(
            guest, before_open,
            lambda log: re.search(mapped, new_journal_lines(before_open, log)) is not None
            and "mutator_window_configure activated=true" in new_journal_lines(before_open, log)
            and "mutator_keyboard_focus focused=true" in new_journal_lines(before_open, log),
            deadline.remaining)
        require(opened, "no fresh Mutator window opened for the retained conversations",
                "map and focus the replacement session's Super+A launch", "journalctl -t seeddesk -o cat")
        forest = capture_mutator_session(guest, deadline=deadline)
        current = observer.read(deadline)
        candidates = observer.candidates(current, "mutator")
        if (len(forest.roots) != 1 or len(candidates) != 1
                or forest.session != initial["session_id"]
                or candidates[0].process != forest.roots[0]
                or candidates[0].client_process not in forest.processes
                or set(forest.processes) & set(retired_processes)):
            raise RuntimeError("the resuming window has no distinct canonical guardian and frontend")
        guardian = capture_mutator_guardian(guest, candidates[0], observer=observer, deadline=deadline)
        if guardian not in forest.processes:
            raise RuntimeError("the resuming guardian left its captured canonical process forest")
        frontend = candidates[0].client_process
        guardian.require_current(guest)
        frontend.require_current(guest)
        journal, listed = wait_for_journal(
            guest, journal,
            lambda log: all(re.search(r"mutator_shared_chat_discovered chat=" + re.escape(identity)
                                     + r"(?: |\n|$)", new_journal_lines(before_open, log))
                            for _, identity in chats), deadline.remaining)
        require(listed, "the new Mutator did not list both original durable chats",
                "discover each stored UUID in the replacement window", "journalctl -t seeddesk -o cat")

        # The original scenario creates these records oldest first. Preserve
        # its installed sidebar/input witness, then bind every result to UUID.
        for index, (model, identity) in enumerate(chats):
            original = originals[identity]
            backend = original.backend
            guardian.require_current(guest)
            frontend.require_current(guest)
            before_select = journal_snapshot(guest)
            journal = click_mutator_position(guest, (110, MUTATOR_CHAT_ROWS[index]), f"Some(Chat({index}))")
            journal, selected = wait_for_journal(
                guest, journal,
                lambda log: re.search(r"mutator_chat_selected chat=" + re.escape(identity)
                                     + r"(?: |\n|$)", new_journal_lines(before_select, log)) is not None,
                deadline.remaining)
            require(selected, "the retained chat did not open in the new window",
                    "select the original UUID before its one new prompt", "journalctl -t seeddesk -o cat")
            before_submit = journal_snapshot(guest)
            def took_up(log):
                return resumed_turn_completed(original, before_submit, log)
            journal = submit_existing_chat_message(guest, journal, identity, "Continue")
            journal, answered = wait_for_journal(guest, journal, took_up, deadline.remaining)
            require(answered, "the original provider session did not complete its resumed turn",
                    "resume the retained session on its recorded model exactly once", "journalctl -t seeddesk -o cat")
            tree = capture_chat_process_tree(guest, backend, identity, journal,
                                             observer=observer, deadline=deadline)
            if (tree.session != initial["session_id"] or tree.guardian != guardian
                    or {tree.guardian, tree.host, tree.provider} & set(retired_processes)
                    or tree == original.tree):
                raise RuntimeError("the resumed conversation does not belong to the new guardian")
            def read_resumed():
                observer.read(deadline)
                with ExitStack() as scope:
                    for process in (tree.guardian, tree.host, tree.provider):
                        scope.enter_context(process.checked(guest))
                    state = read_consent_evidence(guest, tree.provider.pid, identity,
                                                  expected_birth=tree.provider.start_ticks)
                observer.read(deadline)
                return state
            await_condition(read_resumed,
                            lambda state: resumed_conversation_complete(
                                original, tree.provider, state, turn_completed=took_up(journal)),
                            seconds=deadline.remaining,
                            boundary="the retained provider session's exact Continue input and durable reply")
        return journal
