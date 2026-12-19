"""Non-input `MutatorShellFixtures` backend (FIXTURE transport only); registers disposable launches
in runner custody before dispatch for failure cleanup, and leaves Mutator, merge-manager, and the
session running for downstream cases (guest teardown owns the session).
"""
from __future__ import annotations

from . import account_locations as locations

import json
import re
import shlex

from .application_focus import await_keyboard_on_arrival
from .application_operations import ApplicationObserver, new_journal_lines
from .causal_wait import ConditionExpired, await_condition
from .core import require
from .fixture_backend import GuestFixtureBackend, capture_failure_notes
from .journal import (
    completed_application_crash_origin,
    journal_events,
    journal_snapshot,
    wait_for_journal,
)
from .mutator_chat import (
    prepared_messages,
    prepared_sidecar_path,
)
from .mutator_process import capture_mutator_guardian
from .operation import operation_scope
from .visual import ppm_color_count, settle_frame
from .visual_constants import MUTATOR_NEW_CHAT_BUTTON_BOX, USAGE_SPENT_COLOR
from .mutator_shell_fixtures import CrashInvestigation
import atomic_file


CRASH_STORE = "/home/seedtest/SeedDesk/.git/seeddesk/mutator-chats"
CRASH_ORIGIN_SUFFIX = ".prepared-from-application-crash"
# MERGE_MANAGER_PROTOCOL_VERSION. The bundled manager and the Mutator that
# speaks to it ship together, so the exact version this build serves is part of
# what the acceptance layer pins.
MERGE_MANAGER_PROTOCOL_VERSION = 28
REPOSITORY_ROOT = "/home/seedtest/SeedDesk"


def new_crash_incidents(baseline, journal):
    old = {row.get("incident") for row in journal_events(
        baseline, "application_crash_capsule_started")}
    incidents = []
    for row in journal_events(new_journal_lines(baseline, journal),
                              "application_crash_capsule_started"):
        incident = row.get("incident", "")
        if (row.get("application_id") == "mutator" and incident not in old
                and re.fullmatch(r"[0-9a-f]{32}", incident) and incident not in incidents):
            incidents.append(incident)
    return incidents


def capsule_matches_launch(summary, incident, instance):
    process = instance.process
    return (process is not None and type(summary) is dict
            and summary.get("incident_id") == incident
            and summary.get("application_id") == "mutator"
            and summary.get("run_id") == instance.session
            and type(summary.get("pid")) is int and summary["pid"] == process.pid
            and type(summary.get("start_ticks")) is int
            and summary["start_ticks"] == process.start_ticks)


RETAINED_BIRTHS = r'''
import json, sys
from pathlib import Path
remaining = []
for pid, ticks in json.loads(sys.argv[1]):
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    except (FileNotFoundError, ProcessLookupError):
        continue
    if int(fields[19]) == ticks:
        remaining.append([pid, ticks])
print(json.dumps(remaining))
'''


def mutator_shell_fixtures(
    crash_incident_id, mutator_empty, guardian_pid, mutator_initial, mutator_log, mutator_pid
):
    require(
        type(guardian_pid) is str and re.fullmatch(r"[1-9][0-9]*", guardian_pid) is not None,
        "the Mutator guardian did not have a positive process identity",
        "retain the guardian PID returned by process discovery",
        "ps -U seedtest -o pid=,ppid=,comm=,args=",
    )
    return (
        crash_incident_id,
        mutator_empty,
        int(guardian_pid),
        mutator_initial,
        mutator_log,
        mutator_pid,
    )


class GuestMutatorShellFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge, observations, executor, receivers):
        self._init_backend(guest, bridge, observations, executor, receivers)
        self._applications = ApplicationObserver(guest)
        self._survivor = None
        self._survivor_guardian = None
        self._disposable_guardians = {}
        self._crash_target = None
        self._crash_baseline = None

    def launch_baseline(self, *, deadline):
        self._token.check()
        return self._applications.read(deadline)

    def retain_survivor(self, baseline, launch, *, deadline):
        excluded = frozenset(row["serial"] for row in baseline["launches"])

        def ready(snapshot):
            found = self._applications.candidates(snapshot, "mutator", excluding=excluded)
            return (len(found) == 1
                    and found[0].process is not None and found[0].client_process is not None)

        # Super+A (mutator_ui.open_the_mutator_window) is the desktop's own
        # launch: its window alone is awaited, then the desktop's hand-over of
        # the keyboard to it.
        snapshot = await_condition(
            lambda: self._applications.read(deadline), ready,
            boundary="the new installed Mutator's canonical launch and native peer",
            seconds=deadline.remaining, interval=0.1)
        found, = self._applications.candidates(snapshot, "mutator", excluding=excluded)
        instance = self.await_keyboard_on_arrival(found, deadline=deadline)
        guardian = capture_mutator_guardian(
            self._guest, instance, observer=self._applications, deadline=deadline)
        require(
            str(guardian.pid) == launch.guardian_pid
            and instance.client_process.pid == launch.frontend_pid,
            "the discovered Mutator processes do not belong to the new canonical window",
            "retain this launch's guardian and Wayland peer births",
            "seeddeskctl observe-desktop; pgrep -af mutator",
        )
        instance.process.require_current(self._guest)
        instance.client_process.require_current(self._guest)
        self._survivor = instance
        self._survivor_guardian = guardian

    def reserve_disposable(self, *, deadline):
        """Register custody before the physical launch can become uncertain."""
        self._token.check()
        return self._bridge.native_launch("mutator", deadline)

    def require_survivor(self, *, deadline, focused=False):
        if self._survivor is None:
            raise RuntimeError("the original Mutator launch was not retained")
        current = self._applications.refresh(self._survivor, deadline)
        return (current is not None
                and current.process == self._survivor.process
                and current.client_process == self._survivor.client_process
                and (not focused or current.focused)
                and capture_mutator_guardian(self._guest, self._survivor,
                    observer=self._applications, deadline=deadline) == self._survivor_guardian)

    def await_keyboard_on_arrival(self, instance, *, deadline):
        """Awaits the desktop's keyboard hand-over for its Meta+A launch (`handle_window_arrival` in
        `crates/seeddesk-desktop/src/desktop/migration.rs`), which can arrive after the window is
        already mapped.
        """
        self._token.check()
        return await_keyboard_on_arrival(self._guest, instance, deadline=deadline)

    def require_disposable(self, instance, *, deadline):
        self._bridge.require_native(instance, deadline)
        current = self._applications.refresh(instance, deadline)
        require(
            current is not None and current.focused
            and current.process == instance.process and current.process is not None
            and current.client_process == instance.client_process and current.client_process is not None,
            "the disposable Mutator is no longer the focused launch and native peer",
            "wait for the exact new window before sending its one action",
            "seeddeskctl observe-desktop",
        )
        current.process.require_current(self._guest)
        current.client_process.require_current(self._guest)
        guardian = capture_mutator_guardian(
            self._guest, instance, observer=self._applications, deadline=deadline)
        key = (instance.session, instance.launch_serial, instance.window)
        retained = self._disposable_guardians.get(key)
        if retained is not None and retained != guardian:
            raise RuntimeError("the disposable Mutator's original guardian changed")
        self._disposable_guardians[key] = guardian
        return guardian

    def await_disposable_retired(self, instance, *, deadline):
        self._bridge.await_native_exit(instance, deadline)
        # The generic lease separately proves exit. Require reaping as well:
        # a zombie still has its original birth and is not absent evidence.
        guardian = self._disposable_guardians.get(
            (instance.session, instance.launch_serial, instance.window))
        births = tuple(dict.fromkeys((instance.process, guardian, instance.client_process)))
        if None in births:
            raise RuntimeError("the disposable launch supplied no complete process births")
        expected = [[birth.pid, birth.start_ticks] for birth in births]
        request = json.dumps(expected)

        def remaining():
            result = self._guest.ssh("python3 -c " + shlex.quote(RETAINED_BIRTHS)
                                     + " " + shlex.quote(request))
            rows = json.loads(result.stdout)
            if (type(rows) is not list or any(
                    type(row) is not list or len(row) != 2
                    or any(type(value) is not int for value in row) or row not in expected
                    for row in rows) or len({tuple(row) for row in rows}) != len(rows)):
                raise RuntimeError("retirement returned an invalid retained birth inventory")
            return rows

        await_condition(remaining, lambda rows: not rows,
                        boundary="both disposable Mutator births disappearing after exit",
                        seconds=deadline.remaining, interval=0.1)

    def prepare_crash(self, instance, *, deadline):
        self.require_disposable(instance, deadline=deadline)
        self._crash_target = instance
        self._crash_baseline = journal_snapshot(self._guest)
        return self._crash_baseline

    def assert_usage_reading_published(self, launch, *, deadline):
        """Captures `mutator-empty` only after the usage meter renders (provider-reading logic is
        covered by `the_window_reading_usage_publishes_the_codex_reading_every_window_draws`); an
        earlier frame would let the panel's late arrival look like a subsequent view change.
        """
        self._token.check()
        # Codex week meter spans half the padded sidebar (matching
        # `MUTATOR_NEW_CHAT_BUTTON_BOX[2]//2`); at 38% fill and 4px height, subtracting 4px for
        # rounded caps leaves >=2 opaque rows.
        column_width = MUTATOR_NEW_CHAT_BUTTON_BOX[2] // 2
        minimum_usage_pixels = (column_width * 38 // 100 - 4) * 2
        with operation_scope(deadline, guest=self._guest):
            # 62% of the binding window spent leaves 38%, drawn in the colour a
            # limit outrunning its reset is drawn in. Nothing else in the window
            # carries that exact colour.
            mutator_empty = settle_frame(
                self._guest,
                "mutator-empty",
                lambda frame: ppm_color_count(frame, USAGE_SPENT_COLOR) >= minimum_usage_pixels,
            )
        usage_meter_pixels = ppm_color_count(mutator_empty, USAGE_SPENT_COLOR)
        require(
            usage_meter_pixels >= minimum_usage_pixels,
            f"the usage panel drew {usage_meter_pixels} pixels of the share still available",
            "draw the share left of each backend's binding limit in the sidebar's usage panel",
            f"open {mutator_empty}",
        )
        return mutator_empty

    def _crash_state(self):
        if self._crash_target is None or self._crash_baseline is None:
            raise RuntimeError("no exact disposable crash launch was retained")
        crash_log = journal_snapshot(self._guest, synchronized=False)
        crash_incidents = []
        for incident in new_crash_incidents(self._crash_baseline, crash_log):
            completed = journal_events(crash_log, "application_crash_capsule_completed")
            if not any(row.get("incident") == incident for row in completed):
                continue
            summary = json.loads(self._guest.ssh(
                (f"cat {locations.resolve('APPLICATION_CRASH_DIRECTORY')}/{incident}/summary.json")
            ).stdout)
            if capsule_matches_launch(summary, incident, self._crash_target):
                crash_incidents.append(incident)
        possible_crash_origins = [
            name
            for name in self._guest.ssh(
                f"find {CRASH_STORE} "
                "-maxdepth 1 -type f -name '*.prepared-from-application-crash' "
                "-printf '%f\\n'"
            ).stdout.splitlines()
            if re.fullmatch(r"[0-9a-f]{32}\.prepared-from-application-crash", name)
        ]
        crash_origin_names: list[str] = []
        completed_crash_origin = None
        crash_chat_published = False
        if len(crash_incidents) == 1:
            incident = crash_incidents[0]
            crash_origin_names = [
                name
                for name in possible_crash_origins
                if self._guest.ssh(f"/bin/cat {CRASH_STORE}/{name}").stdout.strip() == incident
            ]
            if len(crash_origin_names) == 1:
                # Provenance is fenced before the transcript's final name by
                # design, so the sidecar alone is not publication evidence.
                crash_identity = crash_origin_names[0].removesuffix(CRASH_ORIGIN_SUFFIX)
                crash_chat_published = (
                    self._guest.ssh(
                        f"/usr/bin/test -f {CRASH_STORE}/{crash_identity}.jsonl",
                        check=False,
                    ).returncode
                    == 0
                )
            completed_crash_origin = completed_application_crash_origin(
                crash_log,
                incident,
                crash_origin_names,
                chat_published=crash_chat_published,
            )
        return {
            "log": crash_log,
            "incidents": crash_incidents,
            "origins": crash_origin_names,
            "completed": completed_crash_origin,
            "published": crash_chat_published,
        }

    def _crash_settled(self, state):
        if (
            len(state["incidents"]) != 1
            or len(state["origins"]) != 1
            or state["completed"] is None
        ):
            return False
        origin_path = f"{CRASH_STORE}/{state['completed']}"
        return (
            self._guest.ssh(f"/bin/cat {origin_path}").stdout.strip() == state["incidents"][0]
        )

    def assert_crash_investigation(self, *, deadline):
        self._token.check()
        # The account broker's recorder and the desktop's Mutator helper are
        # separate asynchronous processes, so assert their durable outcomes on
        # one bounded deadline.
        with operation_scope(deadline, guest=self._guest) as bound:
            try:
                state = await_condition(
                    self._crash_state,
                    self._crash_settled,
                    boundary="the failed Mutator's completed automatic investigation",
                    seconds=bound.remaining,
                    interval=0.1,
                )
            except ConditionExpired as expired:
                state = expired.last
            crash_log = state["log"]
            crash_incidents = state["incidents"]
            crash_origin_names = state["origins"]
            completed_crash_origin = state["completed"]
            crash_chat_published = state["published"]
            require(
                len(crash_incidents) == 1
                and len(crash_origin_names) == 1
                and completed_crash_origin is not None
                and crash_chat_published
                and re.search(
                    rf'"event":"application_crash_capsule_completed"[^\n]*'
                    rf'"incident":"{crash_incidents[0] if crash_incidents else ""}"',
                    crash_log,
                )
                is not None,
                "the failed Mutator prepared no single completed automatic investigation",
                "freeze the failed app's evidence and create one dormant Mutator chat from its closed metadata",
                locations.expand("journalctl -t seeddesk -o cat; "
                "find @APPLICATION_CRASH_DIRECTORY@ -maxdepth 2 -ls"),
            )
            crash_incident_id = crash_incidents[0]
            crash_chat_identity = crash_origin_names[0].removesuffix(CRASH_ORIGIN_SUFFIX)
            crash_origin = f"{CRASH_STORE}/{crash_chat_identity}{CRASH_ORIGIN_SUFFIX}"
            crash_header = json.loads(
                self._guest.ssh(f"head -n 1 {CRASH_STORE}/{crash_chat_identity}.jsonl").stdout
            )
            crash_chat_number = int(crash_header["chat"])
            crash_worktree = str(crash_header["worktree"])
            crash_branch = str(crash_header["branch"])
            crash_branch_ref = f"refs/heads/{crash_branch}"
            crash_opening = prepared_messages(self._guest, crash_chat_identity)
            mutator_build_id = self._guest.ssh(
                "/opt/seeddesk/seeddesk-mutator --seeddesk-build-id"
            ).stdout.strip()
            require(
                crash_opening is not None
                and len(crash_opening) == 1
                and crash_incident_id in crash_opening[0]
                and mutator_build_id in crash_opening[0]
                and f"capsule {crash_incident_id}" in crash_opening[0]
                and self._guest.ssh(f"cat {crash_origin}").stdout.strip() == crash_incident_id
                and crash_header.get("workspace_deferred") is True
                and self._guest.ssh(
                    f"test ! -e {shlex.quote(crash_worktree)}",
                    check=False,
                ).returncode
                == 0
                and self._guest.ssh(
                    "git -C /home/seedtest/SeedDesk show-ref --verify --quiet "
                    f"{shlex.quote(crash_branch_ref)}",
                    check=False,
                ).returncode
                == 1
                and self._guest.ssh(
                    f"test ! -e {CRASH_STORE}/{crash_chat_identity}.owner -a "
                    f"! -e {CRASH_STORE}/{crash_chat_identity}.session",
                    check=False,
                ).returncode
                == 0,
                "the automatic investigation is not one dormant exact-build chat",
                "store the incident opening and origin without creating an owner, session, provider, branch, or worktree",
                f"ls -la {CRASH_STORE}; cat {prepared_sidecar_path(crash_chat_identity)}",
            )

            crash_capsule = (f"{locations.resolve('APPLICATION_CRASH_DIRECTORY')}/{crash_incident_id}")
            capsule_stats = self._guest.ssh(
                ("sudo stat -c '%U %G %a %s %F' "
                f"{locations.resolve('APPLICATION_CRASH_DIRECTORY')} {crash_capsule} "
                f"{crash_capsule}/summary.json {crash_capsule}/evidence.txt")
            ).stdout.splitlines()
            crash_summary = json.loads(
                self._guest.ssh(f"sudo cat {crash_capsule}/summary.json").stdout
            )
            capsule_shapes = [line.split(maxsplit=4) for line in capsule_stats]
            require(
                len(capsule_shapes) == 4
                and all(
                    len(fields) == 5 and fields[0] == "seedtest" and fields[1] == "seedtest"
                    for fields in capsule_shapes
                )
                and [fields[2] for fields in capsule_shapes] == ["750", "750", "640", "640"]
                and [fields[4] for fields in capsule_shapes]
                == ["directory", "directory", "regular file", "regular file"]
                and 0 < int(capsule_shapes[2][3]) <= 16 * 1024
                and 0 < int(capsule_shapes[3][3]) <= 256 * 1024
                and crash_summary.get("incident_id") == crash_incident_id
                and crash_summary.get("application_id") == "mutator"
                and crash_summary.get("build_id") == mutator_build_id
                and crash_summary.get("process_role") == "window"
                and crash_summary.get("outcome") == {"kind": "signal", "signal": 9},
                "the automatic investigation capsule lost its bounded account provenance",
                "publish account-owned directories, bounded summary/evidence files, and the exact failed executable identity",
                f"sudo find {crash_capsule} -maxdepth 1 -printf '%M %u %g %s %p\n'; "
                f"sudo cat {crash_capsule}/summary.json",
            )
            require(
                capsule_matches_launch(crash_summary, crash_incident_id, self._crash_target),
                "the completed crash capsule belongs to another launch or process birth",
                "retain the failed application's canonical launch-root session, PID and birth through completion",
                f"sudo cat {crash_capsule}/summary.json",
            )
        return CrashInvestigation(
            incident_id=crash_incident_id,
            chat_identity=crash_chat_identity,
            chat_number=crash_chat_number,
            worktree=crash_worktree,
            branch=crash_branch,
        )

    def retire_crash_investigation(self, investigation, *, deadline):
        self._token.check()
        # Keep this one-purpose fixture from changing the numbering and archive
        # rows exercised by the rest of the full scenario. It has never been
        # opened, so archiving its deferred identity must not materialize either
        # Git resource merely to retire it. Remove the exact disposable chat
        # records afterwards and wait for the open Mutator to observe that
        # deletion. The crash capsule itself remains for the later consent check.
        crash_chat_identity = investigation.chat_identity
        crash_worktree = investigation.worktree
        crash_branch_ref = f"refs/heads/{investigation.branch}"
        crash_origin = f"{CRASH_STORE}/{crash_chat_identity}{CRASH_ORIGIN_SUFFIX}"
        crash_archived = f"{CRASH_STORE}/{crash_chat_identity}.archived"
        with operation_scope(deadline, guest=self._guest) as bound:
            seed = journal_snapshot(self._guest)
            self._guest.ssh(f"install -m 600 /dev/null {crash_archived}")
            require(
                self._guest.ssh(
                    f"test ! -e {shlex.quote(crash_worktree)}",
                    check=False,
                ).returncode
                == 0
                and self._guest.ssh(
                    "git -C /home/seedtest/SeedDesk show-ref --verify --quiet "
                    f"{shlex.quote(crash_branch_ref)}",
                    check=False,
                ).returncode
                == 1,
                "archiving the unopened automatic crash chat materialized its deferred workspace",
                "keep an archived unopened chat as only its small durable record",
                f"ls -la {CRASH_STORE}; git -C /home/seedtest/SeedDesk worktree list; "
                f"git -C /home/seedtest/SeedDesk branch --list {shlex.quote(investigation.branch)}",
            )
            self._guest.ssh(
                f"rm -f {CRASH_STORE}/{crash_chat_identity}.jsonl "
                f"{CRASH_STORE}/{crash_chat_identity}.prepared "
                f"{crash_origin} {crash_archived}"
            )
            self._guest.ssh(
                "git -C /home/seedtest/SeedDesk update-ref -d "
                f"refs/heads/mutator/{crash_chat_identity}/chat-{investigation.chat_number}"
            )
            _, crash_chat_removed = wait_for_journal(
                self._guest,
                seed,
                lambda log: f"mutator_chat_deleted_elsewhere chat={crash_chat_identity}" in log,
                bound.remaining,
            )
        require(
            crash_chat_removed,
            "the VM fixture's retired automatic crash chat stayed in the Mutator roster",
            "drop a shared chat row after its exact durable transcript disappears",
            f"ls -la {CRASH_STORE}; journalctl -t seeddesk -o cat",
        )

    def assert_merge_manager_online(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest) as bound:
            def observe():
                result = self._guest.ssh(
                    "/opt/seeddesk/seeddesk-merge-manager "
                    "--repo /home/seedtest/SeedDesk status",
                    check=False,
                )
                if result.returncode != 0:
                    return None
                try:
                    return json.loads(result.stdout)
                except json.JSONDecodeError:
                    return None

            try:
                manager_status = await_condition(
                    observe,
                    lambda status: status is not None,
                    boundary="the merge manager's online status snapshot",
                    seconds=bound.remaining,
                    interval=0.2,
                )
            except ConditionExpired:
                manager_status = None
            require(
                manager_status is not None
                and manager_status.get("response") == "snapshot"
                and manager_status.get("snapshot", {}).get("protocol_version")
                == MERGE_MANAGER_PROTOCOL_VERSION
                and manager_status.get("snapshot", {}).get("repository_root")
                == REPOSITORY_ROOT,
                "the Mutator did not bring its durable merge-manager service online",
                "inspect the bundled manager launch, singleton socket, and status protocol",
                "/opt/seeddesk/seeddesk-merge-manager --repo /home/seedtest/SeedDesk status",
            )
            require(
                self._guest.ssh(
                    "test -s /home/seedtest/SeedDesk/.git/seeddesk/merge-manager/events.jsonl",
                    check=False,
                ).returncode
                == 0,
                "the merge manager produced no durable activity log",
                "persist manager events beneath the Git common directory",
                "cat /home/seedtest/SeedDesk/.git/seeddesk/merge-manager/events.jsonl",
            )

    def publish(self, investigation, empty, launch, initial, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            mutator_log = journal_snapshot(self._guest)
        return mutator_shell_fixtures(
            investigation.incident_id,
            empty,
            launch.guardian_pid,
            initial,
            mutator_log,
            launch.frontend_pid,
        )

    def capture_failure(self, error, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            capture_failure_notes(error, (
                ("mutator-shell failure frame unavailable", lambda: settle_frame(
                    self._guest, "mutator-shell-failure-before-cleanup", lambda _: True,
                    deadline_seconds=min(2.0, deadline.remaining))),
                ("mutator-shell failure journal unavailable", lambda: atomic_file.write_text(
                    self._guest.work / "mutator-shell-failure-journal.txt",
                    journal_snapshot(self._guest, synchronized=False))),
            ))

    def retire_dependents(self, *, deadline):
        self._token.check()
        deadline.check("retiring mutator-shell dependent resources")
        # Intentional no-op for the surviving Mutator, merge-manager, and session (kept for
        # dependent cases); runner native custody retires disposable launches next, even after
        # readiness/experiment failures.

    def restore_resources(self, *, deadline):
        self._token.check()
        deadline.check("restoring mutator-shell resources")
        # Nothing is restored: the case deliberately leaves the running Mutator
        # in place for the cases that require its fixtures, and Guest teardown
        # owns the final session.
