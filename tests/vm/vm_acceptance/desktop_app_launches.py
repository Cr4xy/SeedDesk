from __future__ import annotations

from . import account_locations as locations

from contextlib import nullcontext
import hashlib
import json
import re
import shlex
import subprocess
import time
from typing import TYPE_CHECKING
import uuid

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .operation import event_seconds, suspend_operation
from .core import require
from .journal import journal_event_count, wait_for_journal
from .reload_observation import wait_for_activation
from .keyboard import press_key, switch_display_vt
from .launch import (
    generation_application_arguments,
    launch_command,
    sibling_generation_artifact,
)
from .mutator_process import (
    application_started_pids,
)
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    click_left_until_window_menu_closes,
    click_right,
    steer_pointer,
)
from .visual import (
    focused_bar_button,
    ppm_color_count,
    ppm_image,
    settle_frame,
    window_menu_panel,
    window_menu_row_center,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    DESKTOP_ACTION_MARKER,
    DESKTOP_ACTION_ROW,
    GENERATION_RELOAD_TIMEOUT,
    MENU_BAR_COLOR,
    MENU_SIZE_ENTRY_PATH,
    TRUSTED_CONTROLLER_PATH,
    X_GEOMETRY_HEIGHT,
    X_GEOMETRY_PROGRAM,
    X_GEOMETRY_WIDTH,
)
from .configuration import copy_installed_executable


def verify_a_background_half_measures_before_anything_is_opened(
    guest: Guest,
) -> None:
    """
    Verify background=true apps (Task Manager) start measuring at session boot before any window
    opens (CPU load needs prior samples).
    Uses an isolated untouched session, diffs against pre-session journal lines from earlier layer
    sessions, and checks journal+state together to distinguish launch failure from missing output.
    """
    state = "/home/seedtest/.local/state/seeddesk-task-manager"
    # These names are Task Manager's private, versioned interface between its
    # background half and its window.  This check proves the desktop starts
    # the half, not one particular version of the app's measurement schema.
    # The newest reading stands in the account's own runtime directory, in
    # memory; only the history is on the disk.
    live = "/run/user/$(id -u seedtest)/seeddesk-task-manager"
    measurement = f"{live}/measurement-v*.json"
    history = f"{state}/history-v*.log"
    # What an earlier session's half left there is the previous session's, and
    # a stale document would answer every question below without this one ever
    # starting a half.
    guest.ssh(f"sudo rm -f {measurement} {history}")
    before = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    half_started = (
        r'"event":"background_half_started"[^\n]*"application_id":"task-manager"'
    )
    window_started = (
        r'"event":"application_process_started"[^\n]*"application_id":"task-manager"'
    )
    halves = len(re.findall(half_started, before))
    windows = len(re.findall(window_started, before))

    guest.ssh(launch_command("/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk", "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
    switch_display_vt(guest, "ctrl-alt-f9")
    _, running = wait_for_journal(
        guest,
        before,
        lambda log: len(re.findall(half_started, log)) > halves,
        30.0,
    )
    if not running:
        # The wait may have spent what was left of the operation; stopping
        # the session is this miss's own cleanup, so it runs outside it.
        with suspend_operation():
            guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
    require(
        running,
        "the session started no background half for an app whose manifest declares one",
        "start one process of every registry entry that declares a background"
        " half as the session starts",
        "journalctl -t seeddesk -o cat | grep background_half_",
    )

    def reading() -> dict[str, object]:
        shown = guest.ssh(f"sudo cat {measurement} 2>/dev/null || true").stdout.strip()
        try:
            return json.loads(shown) if shown else {}
        except json.JSONDecodeError:
            # The document is replaced by a rename, so no reader can see a
            # half-written one; an unparsable one is a file something else left
            # there, and is worth waiting past rather than failing on.
            return {}

    first: dict[str, object] = {}
    with bounded_wait(MarginKind.GUEST_FILE, event_seconds(30.0, "the background half's first reading")) as wait:
        while not wait.expired:
            first = reading()
            if first.get("taken"):
                wait.matched = True
                break
            time.sleep(0.5)
    if not first.get("taken"):
        with suspend_operation():
            guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
    require(
        bool(first.get("taken")),
        "the background half published no reading of the machine",
        "measure and publish from the half rather than from the window",
        f"sudo cat {measurement}; journalctl -t seeddesk -o cat | grep background_half_",
    )

    later: dict[str, object] = first
    with bounded_wait(MarginKind.GUEST_FILE, event_seconds(30.0, "the background half's next reading")) as wait:
        while not wait.expired:
            time.sleep(1.0)
            later = reading()
            if later.get("taken", 0) > first.get("taken", 0):
                wait.matched = True
                break
    # A miss may have spent what was left of the operation: the readings
    # below are then evidence and the stop cleanup, so they run outside it.
    with nullcontext() if wait.matched else suspend_operation():
        samples = int(
            guest.ssh(f"sudo cat {history} 2>/dev/null | wc -l").stdout.strip() or 0
        )
        journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
        opened = len(re.findall(window_started, journal)) - windows
        guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
    require(
        later.get("taken", 0) > first.get("taken", 0),
        "the background half published one reading and then stopped measuring",
        "keep reading the machine on the half's own interval for the session's life",
        f"sudo cat {measurement}",
    )
    require(
        samples > 1,
        f"the half kept {samples} readings, which is not a past to draw",
        "append every reading the half takes to its own history",
        f"sudo wc -l {history}",
    )
    require(
        opened == 0,
        "a Task Manager window was launched, so this proves nothing about the"
        " half that measures without one",
        "measure from the background half alone while nothing is opened",
        "journalctl -t seeddesk -o cat | grep application_process_started",
    )


def verify_a_repository_app_starts_from_the_start_menu(guest: Guest) -> None:
    """
    Verify the broker launches a repository app from the Start menu (complementing
    return_starts_the_standing_program_and_escape_starts_nothing).
    Uses an isolated session because the launched window retains keyboard focus with no close
    shortcut, which would hijack input in a shared session.
    """
    guest.ssh(launch_command("/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk", "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
    switch_display_vt(guest, "ctrl-alt-f9")
    # The bar is what says the shell is up and listening; a Super tap sent
    # before it maps nothing and explains nothing.
    up = settle_frame(
        guest,
        "repository-app-session",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
        interval=0.4,
        deadline_seconds=30.0,
    )
    require(
        ppm_color_count(up, MENU_BAR_COLOR, tolerance=2) > 5000,
        "the session this check starts drew no bar to open a menu from",
        "bring the desktop generation up before its menu is asked for anything",
        f"open {up}; journalctl -t seeddesk -o cat",
    )
    # A bare Super tap opens the menu on the screen the pointer is on, and this
    # desktop spans two. Clamped into the primary display's own corner, the tap
    # has one answer.
    clamp_pointer_into_the_primary_corner(guest)
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    # The repository catalog gives Calculator its own immutable application
    # identity and the size its manifest asks for.
    mapped_pattern = (
        r'"event":"application_mapped"[^\n]*"application_id":"calculator"'
        r'[^\n]*"width":780,"height":680'
    )
    from .interactive import observe_new_launch_from_menu
    prior_failed = journal.count('"event":"application_process_failed"')
    def calculator_ready(instance, before, after):
        from .application_operations import new_journal_lines
        observed_pid = instance.process.pid if instance.process is not None else None
        if (not instance.has_new_client_record(before, after) or observed_pid not in application_started_pids(new_journal_lines(before, after), "calculator")
                or instance.rectangle is None or instance.rectangle[2:] != (780, 680)
                or len(re.findall(mapped_pattern, after)) <= len(re.findall(mapped_pattern, before))):
            return False
        return True
    journal, started = observe_new_launch_from_menu(guest, "calc", "calculator", seconds=30,
        complete=calculator_ready)
    # Taken whichever way it went: what a failure here needs is the screen the
    # query was typed at, which is gone the moment the session below is.
    pressed = guest.work / "repository-app-pressed.ppm"
    guest.hmp(f"screendump {pressed}")
    # Check application_process_failed before the missing window so a launch crash reports the
    # broker journal's root cause rather than just the absent window.
    failed = journal.count('"event":"application_process_failed"') != prior_failed
    if failed or not started:
        guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
    require(
        not failed,
        "the repository app's own process failed on its way to a window",
        "launch the exact first-class artifact named by the repository catalog",
        "journalctl -t seeddesk -o cat | grep application_process_failed",
    )
    require(
        started,
        "starting Calculator from the menu mapped no window",
        "start the app the catalog entry names and map the window it opens",
        f"open {pressed}; journalctl -t seeddesk -o cat"
        " | grep -e application_process -e application_mapped",
    )

    assert started.process is not None
    assert started.client_process is not None
    old_instance = started
    old_app_pid = started.process.pid
    old_client_pid = started.client_process.pid
    require(
        old_client_pid is not None,
        "the first Calculator launch has no broker-associated Wayland client process",
        "associate each accepted client with the broker-owned launch that started it",
        "journalctl -t seeddesk -o cat | grep wayland_client_connected",
    )
    broker_pid = int(
        guest.ssh("/opt/seeddesk/account-session show -p MainPID --value").stdout.strip()
    )
    initial_desktop_pid = int(
        guest.ssh(
            (f"for pid in $(cat /proc/{broker_pid}/task/{broker_pid}/children); do "
            'test "$(sudo readlink /proc/$pid/exe)" = '
            f"{locations.resolve('DESKTOP_WORKER_PATH')} && echo $pid; "
            "done; true")
        ).stdout.strip()
    )
    # Stage a managed generation snapshot first so app-only activation must retain that older
    # snapshot for the standing worker's executable path; testing only the launch-time artifact path
    # would miss this lifetime boundary.
    desktop_base = "/tmp/seeddesk-desktop-repository-base"
    guest.ssh(
        copy_installed_executable("/opt/seeddesk/seeddesk-desktop", desktop_base) + "; "
        f"printf repository-desktop-base >> {desktop_base}"  # atomic-write: exempt staged by a later ssh command, after this one returned
    )
    normal_applications = generation_application_arguments(
        "/opt/seeddesk/seeddesk-desktop", guest.application_ids
    )
    guest.ssh(
        f"/opt/seeddesk/seeddeskctl stage --desktop {desktop_base} "
        f"--renderer /opt/seeddesk/seeddesk-renderer "
        f"{normal_applications}"
    )
    desktop_base_candidate = guest.ssh(
        locations.expand("cat @CANONICAL_GENERATION_PATH@")
    ).stdout.strip()
    press_key(guest, "meta_l-w")
    journal, activated = wait_for_activation(
        guest, journal, GENERATION_RELOAD_TIMEOUT,
        candidate=desktop_base_candidate,
    )
    require(
        activated,
        "the repository-app lifetime check could not establish a snapshotted Desktop worker",
        "activate the distinct but valid Desktop generation before its app-only successor",
        "journalctl -t seeddesk -o cat",
    )
    desktop_pid_command = (
        (f"for pid in $(cat /proc/{broker_pid}/task/{broker_pid}/children); do "
        "exe=$(sudo readlink /proc/$pid/exe); "
        f"case \"$exe\" in {locations.resolve('GENERATION_SNAPSHOTS_DIRECTORY')}/{desktop_base_candidate}-*/seeddesk-desktop) echo $pid;; esac; "
        "done; true")
    )
    desktop_pid = int(guest.ssh(desktop_pid_command).stdout.strip())
    with old_instance.process_scope(guest):
        require(
            desktop_pid != initial_desktop_pid
            and guest.ssh(f"test -e /proc/{old_app_pid}", check=False).returncode == 0,
            "the setup reload did not replace only Desktop while preserving the running app",
            "keep application processes broker-owned across a full Desktop reload",
            f"cat /proc/{broker_pid}/task/{broker_pid}/children",
        )

    # The broker opens these files itself, and its /tmp is the session's
    # private one; /var/tmp is the same in every view.
    updated_app = "/var/tmp/seeddesk-app-calculator-future"
    # A replacement artifact carries the build identity inside it, as the
    # build stamped it into the installed app; the broker probes the copy.
    guest.ssh(
        copy_installed_executable("/opt/seeddesk/seeddesk-app-calculator", updated_app) + "; "
        f"printf future-launch-bytes >> {updated_app}"  # atomic-write: exempt read by later activations, after this command returned
    )
    catalog = sibling_generation_artifact(
        "/opt/seeddesk/seeddesk-desktop", "app-catalog"
    )
    delta_catalog = "/var/tmp/seeddesk-app-catalog-delta.json"
    guest.ssh(
        f"{catalog} --seeddesk-app-catalog > /tmp/seeddesk-app-catalog-full.json; "  # atomic-write: exempt read by the python3 that runs after it in this command
        "python3 -c 'import json, os; "
        "source=json.load(open(\"/tmp/seeddesk-app-catalog-full.json\")); "
        "source[\"applications\"]=[app for app in source[\"applications\"] "
        "if app[\"id\"] == \"calculator\"]; "
        f"staged=\"{delta_catalog}.partial\"; "
        "output=open(staged,\"w\"); "
        "json.dump(source,output,separators=(\",\",\":\"),sort_keys=True); "
        "output.close(); "
        f"os.replace(staged,\"{delta_catalog}\")'"
    )
    direct_preview_id = hashlib.sha256(b"seeddesk-vm-direct-app-preview").hexdigest()
    direct_build_id = guest.ssh(f"{catalog} --seeddesk-build-id").stdout.strip()
    direct_activation = json.loads(
        guest.ssh(
            "/opt/seeddesk/seeddeskctl activate-apps "
            f"--preview-id {direct_preview_id} "
            f"--expected-build-id {direct_build_id} "
            f"--catalog {delta_catalog} "
            f"--application calculator={updated_app}"
        ).stdout
    )
    direct_activation_token = direct_activation.get("activation_token")
    require(
        direct_activation.get("status") == "activated"
        and direct_activation.get("version") == 7
        and direct_activation.get("candidate_id") == direct_preview_id
        and direct_activation.get("build_id") == direct_build_id
        and isinstance(direct_activation_token, str)
        and str(uuid.UUID(direct_activation_token)) == direct_activation_token,
        "direct app activation did not identify the exact preview and build",
        "commit the affected app registry without publishing a generation bundle",
        "/opt/seeddesk/seeddeskctl activate-apps --help",
    )
    direct_confirmation = json.loads(
        guest.ssh(
            "/opt/seeddesk/seeddeskctl confirm-active "
            f"--candidate-id {direct_preview_id} "
            f"--activation-token {direct_activation_token}"
        ).stdout
    )
    require(
        direct_confirmation.get("status") == "confirmed"
        and direct_confirmation.get("version") == 7
        and direct_confirmation.get("candidate_id") == direct_preview_id
        and direct_confirmation.get("build_id") == direct_build_id
        and direct_confirmation.get("activation_token") == direct_activation_token,
        "the broker did not retain the direct app preview's activation identity",
        "bind app-only approval to the exact atomic registry activation",
        "/opt/seeddesk/seeddeskctl confirm-active --help",
    )
    journal, activated = wait_for_activation(
        guest, journal, 15, candidate=direct_preview_id,
        token=direct_activation_token, repository_only=True,
    )
    require(
        activated and '"repository_only":true' in journal,
        "changed repository app bytes did not take the direct app activation path",
        "apply changed app metadata and bytes over the active registry without a generation bundle",
        "journalctl -t seeddesk -o cat",
    )
    with old_instance.process_scope(guest):
        require(
            guest.ssh(f"test -e /proc/{old_app_pid}", check=False).returncode == 0,
            "app-only activation stopped the already-running old app process",
            "lease superseded app artifacts until their existing processes exit",
            f"test -e /proc/{old_app_pid}",
        )

    require(
        int(guest.ssh(desktop_pid_command).stdout.strip()) == desktop_pid,
        "app-only activation replaced the Desktop process",
        "restore the new catalog through the standing Desktop worker",
        f"cat /proc/{broker_pid}/task/{broker_pid}/children",
    )

    journal, started = observe_new_launch_from_menu(guest, "calc", "calculator", seconds=30,
        complete=calculator_ready)
    require(
        started,
        "the updated catalog did not launch a second Calculator process",
        "route future launches through the newly committed app registry",
        "journalctl -t seeddesk -o cat",
    )
    app_pids = application_started_pids(journal, "calculator")
    new_app_pids = [pid for pid in app_pids if pid != old_app_pid]
    require(
        bool(new_app_pids),
        "the updated Calculator window has no distinct broker-owned process",
        "start the newly selected app artifact as a new process",
        "journalctl -t seeddesk -o cat | grep application_process_started",
    )
    assert started.process is not None
    assert started.client_process is not None
    new_instance = started
    new_app_pid = started.process.pid
    new_client_pid = started.client_process.pid
    require(
        new_client_pid is not None,
        "the updated Calculator launch has no broker-associated Wayland client process",
        "associate each accepted client with the broker-owned launch that started it",
        "journalctl -t seeddesk -o cat | grep wayland_client_connected",
    )
    old_hash = guest.ssh(
        "/usr/bin/sha256sum /opt/seeddesk/seeddesk-app-calculator"
    ).stdout.split()[0]
    updated_hash = guest.ssh(f"/usr/bin/sha256sum {updated_app}").stdout.split()[0]
    with old_instance.client_scope(guest), new_instance.client_scope(guest):
        old_process_hash = guest.ssh(
            f"/usr/bin/sha256sum /proc/{old_client_pid}/exe"
        ).stdout.split()[0]
        new_process_hash = guest.ssh(
            f"/usr/bin/sha256sum /proc/{new_client_pid}/exe"
        ).stdout.split()[0]
        require(
            old_process_hash == old_hash
            and new_process_hash == updated_hash
            and old_hash != updated_hash,
            "future launches did not switch to the new app bytes while the old process retained its bytes",
            "atomically replace only the future-launch registry and retain old inode leases",
            f"sha256sum /proc/{old_client_pid}/exe /proc/{new_client_pid}/exe",
        )

    # Exercise the broker's raw replace-bundled-applications primitive (no catalog/metadata, updates
    # standing app bytes in place) to cover the root-privileged transaction on the broker's live
    # in-memory registry.
    generic_app = "/var/tmp/seeddesk-app-calculator-generic"
    guest.ssh(
        copy_installed_executable(updated_app, generic_app) + "; "
        f"printf generic-primitive-bytes >> {generic_app}"  # atomic-write: exempt read by the later replace-bundled-applications, after this command returned
    )
    replacement_id = hashlib.sha256(
        b"seeddesk-vm-bundled-executable-replacement"
    ).hexdigest()

    def replace_bundled(arguments: str) -> subprocess.CompletedProcess[str]:
        return guest.ssh(
            "/opt/seeddesk/seeddeskctl replace-bundled-applications "
            f"--request-id {replacement_id} {arguments}",
            check=False,
        )

    # `recorder` is the standing alias case: two launch recipes in the desktop's
    # own registry share one artifact, so naming one of them alone would leave
    # the other resolving to bytes it does not have.
    refused = {
        "an ID the active registry does not carry": (
            f"--expected-build-id {direct_build_id} --application absent-app={generic_app}"
        ),
        "a launch that runs a system executable": (
            f"--expected-build-id {direct_build_id} --application terminal={generic_app}"
        ),
        "part of the recipes sharing one artifact": (
            f"--expected-build-id {direct_build_id} --application recorder={generic_app}"
        ),
        "bytes that report a different build": (
            f"--expected-build-id {direct_build_id}-other"
            f" --application calculator={generic_app}"
        ),
    }
    accepted_anyway = [
        name
        for name, arguments in refused.items()
        if replace_bundled(arguments).returncode == 0
    ]
    require(
        not accepted_anyway,
        "the broker accepted a bundled replacement it must refuse: "
        + ", ".join(accepted_anyway),
        "refuse unknown, system-sourced, partly-aliased, and build-mismatched replacements",
        "/opt/seeddesk/seeddeskctl replace-bundled-applications --help",
    )

    replacement = replace_bundled(
        f"--expected-build-id {direct_build_id} --application calculator={generic_app}"
    )
    replaced = json.loads(replacement.stdout) if replacement.returncode == 0 else {}
    replacement_token = replaced.get("activation_token")
    require(
        replaced.get("status") == "applications_replaced"
        and replaced.get("version") == 7
        and replaced.get("request_id") == replacement_id
        and replaced.get("build_id") == direct_build_id
        and replaced.get("applications") == ["calculator"]
        and isinstance(replacement_token, str)
        and str(uuid.UUID(replacement_token)) == replacement_token,
        "the broker did not commit the generic bundled executable replacement",
        "answer the exact request identity, build, applications replaced, and the"
        " opaque token that replacement is confirmable by",
        "/opt/seeddesk/seeddeskctl replace-bundled-applications --help",
    )
    with new_instance.process_scope(guest), new_instance.client_scope(guest):
        require(
            guest.ssh(f"test -e /proc/{new_app_pid}", check=False).returncode == 0
            and guest.ssh(f"/usr/bin/sha256sum /proc/{new_client_pid}/exe").stdout.split()[0]
            == updated_hash
            and int(guest.ssh(desktop_pid_command).stdout.strip()) == desktop_pid,
            "replacing bundled executables disturbed a running application or the Desktop worker",
            "leave every running process its own executable lease and replace no worker",
            f"sha256sum /proc/{new_client_pid}/exe",
        )

    journal, started = observe_new_launch_from_menu(guest, "calc", "calculator", seconds=30,
        complete=calculator_ready)
    require(
        started,
        "no Calculator window came up after the generic bundled replacement",
        "route future launches through the atomically switched registry",
        "journalctl -t seeddesk -o cat",
    )
    replaced_pids = [
        pid
        for pid in application_started_pids(journal, "calculator")
        if pid not in (old_app_pid, new_app_pid)
    ]
    replaced_client_pid = (
        started.client_process.pid
        if started.client_process is not None and started.process is not None and started.process.pid in replaced_pids
        else None
    )
    require(
        replaced_client_pid is not None,
        "the launch after the generic replacement has no broker-owned client process",
        "start the replaced artifact as a new process of its own",
        "journalctl -t seeddesk -o cat | grep wayland_client_connected",
    )
    generic_hash = guest.ssh(f"/usr/bin/sha256sum {generic_app}").stdout.split()[0]
    with started.client_scope(guest), new_instance.client_scope(guest):
        replaced_process_hash = guest.ssh(
            f"/usr/bin/sha256sum /proc/{replaced_client_pid}/exe"
        ).stdout.split()[0]
        require(
            replaced_process_hash == generic_hash
            and generic_hash != updated_hash
            and guest.ssh(f"/usr/bin/sha256sum /proc/{new_client_pid}/exe").stdout.split()[0]
            == updated_hash,
            "the generic replacement did not reach future launches, or disturbed an old one",
            "switch one registry pointer so only later launches see the replacement bytes",
            f"sha256sum /proc/{new_client_pid}/exe /proc/{replaced_client_pid}/exe",
        )

    # Confirm committed replacements against the live broker: replacement identity lives solely in
    # the broker's process memory with nothing recorded on disk.
    def confirmation_arguments(
        request_id: str,
        token: str,
        build_id: str = direct_build_id,
        applications: tuple[str, ...] = ("calculator",),
    ) -> str:
        named = " ".join(f"--application {identifier}" for identifier in applications)
        return (
            f"--request-id {request_id} --expected-build-id {build_id} "
            f"{named} --activation-token {token}"
        )

    def confirm_bundled(arguments: str) -> subprocess.CompletedProcess[str]:
        return guest.ssh(
            "/opt/seeddesk/seeddeskctl confirm-bundled-applications " + arguments,
            check=False,
        )

    confirmation_output = confirm_bundled(
        confirmation_arguments(replacement_id, replacement_token)
    )
    confirmation = (
        json.loads(confirmation_output.stdout)
        if confirmation_output.returncode == 0
        else {}
    )
    require(
        confirmation.get("status") == "bundled_applications_confirmed"
        and confirmation.get("version") == 7
        and confirmation.get("request_id") == replacement_id
        and confirmation.get("build_id") == direct_build_id
        and confirmation.get("applications") == ["calculator"]
        and confirmation.get("activation_token") == replacement_token,
        "the broker did not confirm the replacement it had just committed",
        "correlate the confirmation with the exact request, build, application"
        " set, token, and protocol version of the committed replacement",
        "/opt/seeddesk/seeddeskctl confirm-bundled-applications --help",
    )
    # Replacing an executable activates no desktop generation, so the
    # generation identity this session was already running must still be the
    # one it answers by.
    still_the_same_generation = json.loads(
        guest.ssh(
            "/opt/seeddesk/seeddeskctl confirm-active "
            f"--candidate-id {direct_preview_id} "
            f"--activation-token {direct_activation_token}"
        ).stdout
    )
    require(
        still_the_same_generation.get("status") == "confirmed"
        and still_the_same_generation.get("candidate_id") == direct_preview_id
        and still_the_same_generation.get("activation_token")
        == direct_activation_token,
        "a bundled replacement moved the active desktop generation identity",
        "keep the replacement identity separate from the generation's own",
        "/opt/seeddesk/seeddeskctl confirm-active --help",
    )

    # The token proves one whole identity, not merely itself. A caller holding
    # it but naming another request, build, or application set is asking about
    # a replacement that never happened.
    other_request_id = hashlib.sha256(
        b"seeddesk-vm-other-bundled-replacement-request"
    ).hexdigest()
    mismatched = {
        "another request identity": confirmation_arguments(
            other_request_id, replacement_token
        ),
        "another activation token": confirmation_arguments(
            replacement_id, str(uuid.UUID(int=0))
        ),
        "another build identity": confirmation_arguments(
            replacement_id, replacement_token, build_id=f"{direct_build_id}-other"
        ),
        "another application set": confirmation_arguments(
            replacement_id, replacement_token, applications=("calculator", "recorder")
        ),
    }
    confirmed_anyway = [
        name
        for name, arguments in mismatched.items()
        if confirm_bundled(arguments).returncode == 0
    ]
    require(
        not confirmed_anyway,
        "the broker confirmed a bundled replacement identity it must refuse: "
        + ", ".join(confirmed_anyway),
        "compare the whole committed identity rather than the token alone",
        "/opt/seeddesk/seeddeskctl confirm-bundled-applications --help",
    )

    # A replacement that fails commits no registry at all, so the registry the
    # previous one committed is still the active one and still answers.
    refused_attempt = guest.ssh(
        "/opt/seeddesk/seeddeskctl replace-bundled-applications "
        f"--request-id {other_request_id} --expected-build-id {direct_build_id} "
        f"--application absent-app={generic_app}",
        check=False,
    )
    require(
        refused_attempt.returncode != 0
        and confirm_bundled(
            confirmation_arguments(replacement_id, replacement_token)
        ).returncode
        == 0,
        "a failed replacement attempt cost the previous replacement its confirmation",
        "leave the active registry and the identity it was committed by untouched"
        " by a refusal",
        "/opt/seeddesk/seeddeskctl confirm-bundled-applications --help",
    )

    # Every later committed registry takes the confirmable identity away from
    # the replacement before it, whichever transaction committed it. First
    # another replacement.
    second_app = "/var/tmp/seeddesk-app-calculator-second"
    guest.ssh(
        copy_installed_executable(generic_app, second_app)
        + f"; printf second-replacement-bytes >> {second_app}"  # atomic-write: exempt read by the later replace-bundled-applications, after this command returned
    )
    second_id = hashlib.sha256(
        b"seeddesk-vm-second-bundled-replacement"
    ).hexdigest()
    second_replaced = json.loads(
        guest.ssh(
            "/opt/seeddesk/seeddeskctl replace-bundled-applications "
            f"--request-id {second_id} --expected-build-id {direct_build_id} "
            f"--application calculator={second_app}"
        ).stdout
    )
    second_token = second_replaced.get("activation_token")
    require(
        isinstance(second_token, str)
        and second_token != replacement_token
        and confirm_bundled(confirmation_arguments(second_id, second_token)).returncode
        == 0
        and confirm_bundled(
            confirmation_arguments(replacement_id, replacement_token)
        ).returncode
        != 0,
        "a second committed replacement did not take over the confirmable identity",
        "mint one token per committed replacement and confirm only the one behind"
        " the registry that is active now",
        "/opt/seeddesk/seeddeskctl confirm-bundled-applications --help",
    )

    # Then a repository-app activation, which commits a registry of its own
    # through an entirely different transaction.
    post_replacement_preview_id = hashlib.sha256(
        b"seeddesk-vm-post-replacement-app-preview"
    ).hexdigest()
    guest.ssh(
        "/opt/seeddesk/seeddeskctl activate-apps "
        f"--preview-id {post_replacement_preview_id} "
        f"--expected-build-id {direct_build_id} "
        f"--catalog {delta_catalog} "
        f"--application calculator={updated_app}"
    )
    require(
        confirm_bundled(confirmation_arguments(second_id, second_token)).returncode != 0,
        "a repository-app activation left an older bundled replacement confirmable",
        "drop the replacement identity wherever the active registry pointer moves",
        "/opt/seeddesk/seeddeskctl confirm-bundled-applications --help",
    )

    # Then a full generation activation, which replaces the Desktop worker and
    # the whole registry with the ones its own bundle names.
    third_app = "/var/tmp/seeddesk-app-calculator-third"
    guest.ssh(
        copy_installed_executable(updated_app, third_app) + "; "
        f"printf third-replacement-bytes >> {third_app}"  # atomic-write: exempt read by the later replace-bundled-applications, after this command returned
    )
    third_id = hashlib.sha256(b"seeddesk-vm-third-bundled-replacement").hexdigest()
    third_replaced = json.loads(
        guest.ssh(
            "/opt/seeddesk/seeddeskctl replace-bundled-applications "
            f"--request-id {third_id} --expected-build-id {direct_build_id} "
            f"--application calculator={third_app}"
        ).stdout
    )
    third_token = third_replaced.get("activation_token")
    require(
        isinstance(third_token, str)
        and confirm_bundled(confirmation_arguments(third_id, third_token)).returncode
        == 0,
        "the replacement after a repository-app activation was not confirmable",
        "mint a fresh confirmable identity for every committed replacement",
        "/opt/seeddesk/seeddeskctl confirm-bundled-applications --help",
    )
    post_replacement_desktop = "/tmp/seeddesk-desktop-after-replacement"
    guest.ssh(
        copy_installed_executable(desktop_base, post_replacement_desktop) + "; "
        f"printf post-replacement-desktop >> {post_replacement_desktop}"  # atomic-write: exempt read by the later publish-preview, after this command returned
    )
    post_replacement_candidate_id = json.loads(
        guest.ssh(
            "/opt/seeddesk/seeddeskctl publish-preview "
            f"--desktop {post_replacement_desktop} --renderer /opt/seeddesk/seeddesk-renderer {normal_applications} "
            f"--expected-build-id {direct_build_id}"
        ).stdout
    )["candidate_id"]
    generation_activation = json.loads(
        guest.ssh(
            "/opt/seeddesk/seeddeskctl activate-bundle "
            f"--candidate-id {post_replacement_candidate_id}"
        ).stdout
    )
    require(
        generation_activation.get("status") == "activated"
        and generation_activation.get("candidate_id") == post_replacement_candidate_id
        and confirm_bundled(confirmation_arguments(third_id, third_token)).returncode
        != 0,
        "a full generation activation left an older bundled replacement confirmable",
        "drop the replacement identity wherever the active registry pointer moves",
        "/opt/seeddesk/seeddeskctl confirm-bundled-applications --help",
    )
    guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")


def verify_an_installed_desktop_action_runs(guest: Guest) -> None:
    """Verify installed desktop entry action execution (catalog launch, bar menu, marker file);
    client geometry and WM_CLASS action policy are covered separately by the headless X test.
    """
    # This fixture predates `type_text`'s explicit y/z translation and happens
    # to use only letters that occupy the same place on both layouts.
    entry = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=Boxcheck\n"
        f"Exec={X_GEOMETRY_PROGRAM} -geometry {X_GEOMETRY_WIDTH}x{X_GEOMETRY_HEIGHT}\n"
        "Terminal=false\n"
        "Categories=Utility;\n"
        "StartupWMClass=XLogo\n"
        "Actions=mark-action;\n"
        "[Desktop Action mark-action]\n"
        "Name=Mark Action\n"
        f"Exec=/usr/bin/touch {DESKTOP_ACTION_MARKER}\n"
    )
    guest.ssh(
        f"printf %s {shlex.quote(entry)} | sudo tee {MENU_SIZE_ENTRY_PATH}"
        " > /dev/null"
    )
    guest.ssh(launch_command("/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk", "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
    switch_display_vt(guest, "ctrl-alt-f9")
    up = settle_frame(
        guest,
        "menu-sized-program-session",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
        interval=0.4,
        deadline_seconds=30.0,
    )
    require(
        ppm_color_count(up, MENU_BAR_COLOR, tolerance=2) > 5000,
        "the session this check starts drew no bar to open a menu from",
        "bring the desktop generation up before its menu is asked for anything",
        f"open {up}; journalctl -t seeddesk -o cat",
    )
    # The same corner the repository app is started from: a bare Super tap
    # opens the menu on the screen the pointer is on, and this desktop spans
    # two.
    clamp_pointer_into_the_primary_corner(guest)
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    mapped_pattern = (
        r'"event":"application_mapped"[^\n]*"application_id":"desktop-entry"'
    )
    from .interactive import observe_new_launch_from_menu
    from .application_operations import new_journal_lines
    server = None
    def server_ready(instance, before, after):
        nonlocal server
        delta = new_journal_lines(before, after)
        # This legacy X-server event has application identity but no launch
        # serial. Retain exactly one new event as additional evidence; it does
        # not attribute concurrent same-application work to the menu input.
        if journal_event_count(delta, "xwayland_started", application_id="desktop-entry") != 1:
            return False
        server = recorded_x_server(delta, "desktop-entry")
        return server is not None and len(re.findall(mapped_pattern, after)) > len(re.findall(mapped_pattern, before))
    journal, started = observe_new_launch_from_menu(guest, "boxcheck", "desktop-entry", seconds=30,
        complete=server_ready)
    pressed = guest.work / "menu-sized-program.ppm"
    guest.hmp(f"screendump {pressed}")
    require(
        started,
        "starting an installed program from the menu mapped no window",
        "start the program the desktop entry names and map the window it opens",
        f"open {pressed}; journalctl -t seeddesk -o cat"
        " | grep -e application_process -e application_mapped",
    )
    # The X11 class connects the new window back to this desktop entry. Its
    # standard action must therefore stand at the top of the right-click menu,
    # ahead of the shell's own controls.
    action_menu_frame = guest.work / "menu-sized-program-action-menu.ppm"
    button = None
    with bounded_wait(MarginKind.FRAME_UPDATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the focused program's bar button")) as wait:
        while not wait.expired:
            guest.hmp(f"screendump {action_menu_frame}")
            button = focused_bar_button(action_menu_frame)
            if button:
                wait.matched = True
                break
            time.sleep(0.2)
    require(
        button is not None,
        "the installed program holding the keyboard had no focused bar button",
        "draw the focused installed program's bar button before its menu is opened",
        f"open {action_menu_frame}",
    )
    assert button is not None
    width, height, _ = ppm_image(action_menu_frame)
    steer_pointer(
        guest,
        "desktop-action-button",
        (0, 0, width - 1, height - 1),
        ((button[0] + button[2]) // 2, button[1] + 3),
        tolerance=4,
    )
    click_right(guest)
    panel = None
    with bounded_wait(MarginKind.FRAME_UPDATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the program's window menu")) as wait:
        while not wait.expired:
            guest.hmp(f"screendump {action_menu_frame}")
            panel = window_menu_panel(action_menu_frame)
            if panel:
                wait.matched = True
                break
            time.sleep(0.2)
    require(
        panel is not None,
        "right-clicking the installed program's bar button opened no menu",
        "open the pressed program's window menu on its bar",
        f"open {action_menu_frame}",
    )
    assert panel is not None
    guest.ssh(f"rm -f {DESKTOP_ACTION_MARKER}")
    steer_pointer(
        guest,
        "desktop-action-row",
        (0, 0, width - 1, height - 1),
        ((panel[0] + panel[2]) // 2, window_menu_row_center(panel, DESKTOP_ACTION_ROW)),
        tolerance=6,
    )
    click_left_until_window_menu_closes(
        guest, panel, "desktop-action-picked"
    )
    with bounded_wait(MarginKind.GUEST_PATH,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the desktop action's marker")) as wait:
        while not wait.expired:
            if guest.ssh(
                f"test -e {DESKTOP_ACTION_MARKER}", check=False
            ).returncode == 0:
                wait.matched = True
                break
            time.sleep(0.1)
    # A miss may have spent what was left of the operation: the last look and
    # the frame are then its evidence and the rest its cleanup, outside it.
    with nullcontext() if wait.matched else suspend_operation():
        action_started = (
            guest.ssh(f"test -e {DESKTOP_ACTION_MARKER}", check=False).returncode == 0
        )
        action_frame = guest.work / "menu-sized-program-action.ppm"
        guest.hmp(f"screendump {action_frame}")
        guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
        guest.ssh("pkill -x xlogo", check=False)
        guest.ssh(f"sudo rm -f {MENU_SIZE_ENTRY_PATH}")
        guest.ssh(f"rm -f {DESKTOP_ACTION_MARKER}")
    require(
        action_started,
        "the desktop entry's standard action did not run its declared command",
        "launch the selected action's own Exec through the installed-program registry",
        f"open {action_frame}; journalctl -t seeddesk -o cat"
        " | grep application_process",
    )


def recorded_x_server(journal: str, application_id: str) -> tuple[int, int] | None:
    """Return the host X display number and scale from the broker's journal rather than the client's
    DISPLAY: each launch sees :0 inside its private socket namespace, whereas external callers must
    address it by the broker-assigned host display number.
    """
    started = re.findall(
        r'"event":"xwayland_started"[^\n]*"application_id":"'
        + re.escape(application_id)
        + r'"[^\n]*"display_number":(\d+)[^\n]*?"device_scale":(\d+)',
        journal,
    )
    if not started:
        return None
    display_number, device_scale = started[-1]
    return int(display_number), int(device_scale)
