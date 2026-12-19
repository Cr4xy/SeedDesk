from __future__ import annotations

from dataclasses import dataclass
import json
import shlex
import time
import uuid
import atomic_file
import private_directories

from .application_operations import ApplicationObserver, ProcessIdentity
from .causal_wait import await_condition
from .core import require
from .journal import (
    journal_event_count,
    journal_events,
    wait_for_guest_path,
    wait_for_journal,
)
from .keyboard import open_start_menu, press_key, type_text, walk_switcher_to
from .margins import MarginKind, bounded_wait
from .operation import event_seconds
from .mutator_process import mapped_window_rectangle
from .pointer import (
    aim_pointer_at,
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
)
from .visual_constants import ACTION_OUTCOME_TIMEOUT, SEEDTERM_APPLICATION_ID
from .terminal import type_terminal_command
from .visual import color_bounds, ppm_color_count, settle_frame
from .visual_constants import MENU_ROW_SELECTED_COLOR, MENU_ROW_SELECTED_PIXELS


ACTIVATION_STATE = "/home/seedtest/.seeddesk-activation-probe"
ACTIVATION_SOURCE_ENTRY = (
    "/usr/share/applications/org.seeddesk.ActivationSource.desktop"
)
ACTIVATION_TARGET_ENTRY = (
    "/usr/share/applications/org.seeddesk.ActivationTarget.desktop"
)
ACTIVATION_TARGET_SERVICE = (
    "/usr/share/dbus-1/services/org.seeddesk.ActivationTarget.service"
)
ACTIVATION_MIMEAPPS = "/home/seedtest/.config/seeddesk-mimeapps.list"
ACTIVATION_SOURCE_APP_ID = "org.seeddesk.ActivationSource"
ACTIVATION_BACKGROUND_APP_ID = "org.seeddesk.ActivationBackground"
ACTIVATION_NEW_APP_ID = "org.seeddesk.ActivationNew"
ACTIVATION_TARGET_APP_ID = "org.seeddesk.ActivationTarget"
# Undilated retry pace for re-clicking the terminal if an earlier click landed at the old pointer
# position; longer than any double-click interval so retries stay distinct clicks.
KEYBOARD_RETURN_RETRY_SECONDS = 5.0


@dataclass(frozen=True)
class ActivationServiceIdentity:
    process: ProcessIdentity
    address: str
    owner: str

    def require_current(self, guest):
        with self.process.checked(guest):
            current = _activation_bus_owner(guest, self.address)
            if current != (self.owner, self.process.pid):
                raise RuntimeError("the original activation service lost its private bus name")


def _activation_bus_owner(guest, address):
    prefix = f"sudo -u seedtest busctl --address={shlex.quote(address)} call "
    endpoint = "org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus "
    result = guest.ssh(prefix + endpoint + "GetNameOwner s " + ACTIVATION_TARGET_APP_ID)
    fields = shlex.split(result.stdout)
    if len(fields) != 2 or fields[0] != "s" or not fields[1].startswith(":"):
        raise RuntimeError("the activation bus returned no exact unique owner")
    owner = fields[1]
    result = guest.ssh(prefix + endpoint + "GetConnectionUnixProcessID s " + shlex.quote(owner))
    fields = result.stdout.split()
    if len(fields) != 2 or fields[0] != "u" or not fields[1].isdecimal():
        raise RuntimeError("the activation bus returned no owner process")
    return owner, int(fields[1])


def activation_service_identity(guest, pid):
    if type(pid) is not int or pid <= 0:
        raise ValueError("activation identity needs a positive process id")
    script = ("from pathlib import Path; import json; "
              f"root=Path('/proc/{pid}'); "
              "before=root.joinpath('stat').read_text().rsplit(')',1)[1].split(); "
              "environment=root.joinpath('environ').read_bytes().decode().split('\\0'); "
              "after=root.joinpath('stat').read_text().rsplit(')',1)[1].split(); "
              "assert before[19] == after[19] and after[0] not in ('Z','X','x'); "
              "values=dict(item.split('=',1) for item in environment if '=' in item); "
              "print(json.dumps([int(after[19]), values.get('DBUS_SESSION_BUS_ADDRESS')]))")
    birth, address = json.loads(guest.ssh("python3 -c " + shlex.quote(script)).stdout)
    process = ProcessIdentity(pid, birth)
    if not isinstance(address, str) or not address.startswith("unix:path=/run/user/"):
        raise RuntimeError("the activation service has no private session bus")
    with process.checked(guest):
        owner, owner_pid = _activation_bus_owner(guest, address)
        if owner_pid != pid:
            raise RuntimeError("the activation bus name belongs to another process")
    return ActivationServiceIdentity(process, address, owner)


def return_keyboard_to_retained_terminal(guest, terminal, bridge, *, deadline):
    """Dispatch at most one focus click, then require the original shell's receipt."""
    observer = ApplicationObserver(guest)

    def current():
        value = observer.refresh(terminal.instance, deadline)
        if value is None or value.client_process != terminal.instance.client_process:
            raise RuntimeError("the original terminal disappeared during activation")
        return value

    with terminal.instance.client_scope(guest):
        original = current()
        if not original.focused:
            if original.rectangle is None:
                raise RuntimeError("the original terminal has no current window geometry")
            x, y, width, height = original.rectangle
            _, bounds = guest_pointer_space(guest)
            aim_pointer_at(guest, (x + width // 2, y + height - 20), bounds)
            click_left_after_guest_acknowledges(guest)
            await_condition(current, lambda value: value.focused,
                boundary="the original terminal receiving the keyboard after activation",
                seconds=deadline.remaining)
        marker = "/home/seedtest/.activation-return-" + uuid.uuid4().hex
        bridge.submit_terminal(terminal, ": > " + shlex.quote(marker), marker, deadline=deadline)


def stop_activation_probes(guest, state: str, pids: tuple[int, ...]) -> None:
    guest.ssh(f"touch {state}/all-stop")
    with bounded_wait(MarginKind.PROCESS_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the activation probes leaving")) as wait:
        while not wait.expired:
            alive = guest.ssh(
                "test "
                + " -o ".join(f"-e /proc/{pid}" for pid in pids),
                check=False,
            )
            if alive.returncode != 0:
                wait.matched = True
                break
            time.sleep(0.1)
    require(
        all(
            guest.ssh(f"test ! -e /proc/{pid}", check=False).returncode == 0
            for pid in pids
        ),
        "the activation probes did not leave after their bounded VM scenario",
        "let every probe release its Wayland and private-D-Bus connections on the stop marker",
        "ps -U seedtest -o pid,ppid,args; journalctl -t seeddesk -o cat",
    )
    guest.ssh(
        "sudo rm -f "
        f"{ACTIVATION_SOURCE_ENTRY} {ACTIVATION_TARGET_ENTRY} "
        f"{ACTIVATION_TARGET_SERVICE}; "
        f"rm -f {ACTIVATION_MIMEAPPS}; "
        f"rm -rf {state}"
    )


def return_keyboard_to_terminal(guest, state: str) -> None:
    """Click the mapped terminal and prove typed keys reach its shell. Because the desktop reads
    pointer position and button presses from separate devices, a press can land at the old position;
    skip clicking if already focused, else retry until observed focused.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    terminal = mapped_window_rectangle(journal, SEEDTERM_APPLICATION_ID)
    require(
        terminal is not None,
        "the activation checks found no mapped terminal to return the keyboard to",
        "keep the mapped-window geometry in the broker's application_mapped record",
        "journalctl -t seeddesk -o cat | grep application_mapped",
    )
    assert terminal is not None
    terminal_x, terminal_y, terminal_width, terminal_height = terminal
    _, pointer_bounds = guest_pointer_space(guest)
    point = (terminal_x + terminal_width // 2, terminal_y + terminal_height - 20)

    def terminal_holds_keyboard() -> bool:
        return any(
            window.get("application_id") == SEEDTERM_APPLICATION_ID
            and window.get("mapped")
            and window.get("focused")
            for window in guest.observe_desktop().get("windows", [])
        )

    with bounded_wait(MarginKind.FOCUS_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the terminal taking the keyboard back")) as wait:
        due = None
        while True:
            if terminal_holds_keyboard():
                wait.matched = True
                break
            if wait.expired:
                break
            if due is None or time.monotonic() >= due:
                aim_pointer_at(guest, point, pointer_bounds)
                click_left_after_guest_acknowledges(guest)
                due = time.monotonic() + KEYBOARD_RETURN_RETRY_SECONDS
            time.sleep(0.1)
    returned = "/home/seedtest/seeddesk-activation-keyboard-returned"
    guest.ssh(f"rm -f {returned}")
    type_terminal_command(guest, f"touch {returned}")
    require(
        wait_for_guest_path(guest, returned, present=True, seconds=ACTION_OUTCOME_TIMEOUT),
        "the keyboard did not return to the terminal after the activation checks",
        "leave the keyboard where the surrounding scenario expects it, so a later "
        "typed command reaches the shell rather than a window this check raised",
        f"ls -l {state}; journalctl -t seeddesk -o cat",
    )


def verify_xdg_activation_and_focus_policy(guest, *, terminal=None, bridge=None, deadline=None) -> None:
    """Prove installed-process token handover, scrubbing and D-Bus reuse.

    Token refusal and transient focus policy run in the headless session.
    """

    state = ACTIVATION_STATE
    markers = ("source", "background", "new", "dbus")

    def path(name: str) -> str:
        return f"{state}/{name}"

    def text(name: str) -> str:
        return guest.ssh(f"cat {path(name)} 2>/dev/null || true").stdout.strip()

    def count(name: str) -> int:
        value = text(name)
        return int(value) if value.isdigit() else 0

    def wait_for(name: str, expected: str | None = None, seconds: float = 20.0) -> bool:
        with bounded_wait(MarginKind.GUEST_FILE, seconds) as wait:
            while not wait.expired:
                value = text(name)
                if (expected is None and value != "") or value == expected:
                    wait.matched = True
                    return True
                time.sleep(0.1)
        return False

    def wait_count(name: str, minimum: int, seconds: float = 10.0) -> bool:
        with bounded_wait(MarginKind.GUEST_FILE, seconds) as wait:
            while not wait.expired:
                if count(name) >= minimum:
                    wait.matched = True
                    return True
                time.sleep(0.1)
        return False

    def write(name: str, value: str) -> None:
        # Write to a .partial sibling and rename atomically because the probe polls every 20 ms and
        # deletes consumed files; a plain redirect truncates first, causing a mid-write poll to read
        # an empty command and fail permanently.
        target = shlex.quote(path(name))
        guest.ssh(
            f"printf %s {shlex.quote(value)} > {target}.partial && "
            f"mv -- {target}.partial {target}"
        )

    def assert_keyboard(marker: str, counter: str = "main-key-count") -> None:
        before = {candidate: count(f"{candidate}-{counter}") for candidate in markers}
        press_key(guest, "x")
        require(
            wait_count(f"{marker}-{counter}", before[marker] + 1, ACTION_OUTCOME_TIMEOUT),
            f"keyboard input did not reach the expected {marker} activation window",
            "apply only validated activation and preserve the current keyboard target otherwise",
            f"ls -l {state}; journalctl -t seeddesk -o cat",
        )
        after = {candidate: count(f"{candidate}-{counter}") for candidate in markers}
        require(
            all(
                candidate == marker or after[candidate] == before[candidate]
                for candidate in markers
            ),
            "one physical key reached more than the focused activation window",
            "route keyboard input only to the generation's canonical focus",
            f"ls -l {state}; journalctl -t seeddesk -o cat",
        )

    token_number = 0

    def request_token(app_id: str) -> str:
        nonlocal token_number
        token_number += 1
        write("source-request-target", f"{app_id}\n")
        press_key(guest, "t")
        name = f"source-token-{token_number}"
        require(
            wait_for(name, seconds=ACTION_OUTCOME_TIMEOUT),
            f"the focused activation source received no token for {app_id}",
            "advertise xdg_activation_v1 and validate the recent input serial, seat, surface, and client",
            f"cat {state}/source-token-error; journalctl -t seeddesk -o cat",
        )
        token = text(name)
        require(
            0 < len(token) <= 512 and not any(character.isspace() for character in token),
            "the compositor returned a malformed activation token",
            "issue one bounded opaque activation capability",
            f"wc -c {state}/{name}; journalctl -t seeddesk -o cat",
        )
        return token

    source_window: int | None = None

    def source_holds_keyboard() -> bool:
        """Queries desktop observation rather than the client's source-focused-surface marker, which
        lags by a round trip after handover and would make the Alt+Tab walk overshoot the target
        window and break parent-dialog foregrounding.
        """
        return any(
            window.get("id") == source_window and bool(window.get("focused"))
            for window in guest.observe_desktop().get("windows", [])
        )

    def focus_source() -> None:
        require(
            walk_switcher_to(guest, source_holds_keyboard, attempts=10),
            "the activation source could not be selected from the canonical window switcher",
            "keep opened clients in the generation-owned focus order",
            f"cat {state}/source-focused-surface; "
            "/opt/seeddesk/seeddeskctl observe-desktop; journalctl -t seeddesk -o cat",
        )

    def click_menu_result(query: str, name: str) -> None:
        open_start_menu(guest)
        type_text(guest, query)
        selected = settle_frame(
            guest,
            f"activation-menu-{name}",
            lambda frame: ppm_color_count(
                frame, MENU_ROW_SELECTED_COLOR, tolerance=2
            )
            > MENU_ROW_SELECTED_PIXELS,
            interval=0.1,
            deadline_seconds=ACTION_OUTCOME_TIMEOUT,
        )
        bounds = color_bounds(selected, MENU_ROW_SELECTED_COLOR)
        require(
            bounds is not None
            and bounds[2] - bounds[0] > 100
            and bounds[3] - bounds[1] > 20,
            f"the Start search did not visibly select {query!r}",
            "show the matching installed desktop entry as a clickable selected row",
            f"open {selected}; journalctl -t seeddesk -o cat",
        )
        assert bounds is not None
        outputs, pointer_bounds = guest_pointer_space(guest)
        center = ((bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2)
        aim_pointer_at(guest, desktop_point(outputs, 0, center), pointer_bounds)
        click_left_after_guest_acknowledges(guest)

    source_entry = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=Activation Source\n"
        f"Exec=/opt/seeddesk/seeddesk-wayland-probe --activation-source --state-directory {state}\n"
        "Terminal=false\n"
        "Categories=Utility;\n"
        "OnlyShowIn=SeedDesk;\n"
        f"StartupWMClass={ACTIVATION_SOURCE_APP_ID}\n"
    )
    target_entry = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=Activation Target\n"
        "DBusActivatable=true\n"
        "Terminal=false\n"
        "Categories=Utility;\n"
        "OnlyShowIn=SeedDesk;\n"
        "MimeType=text/plain;x-scheme-handler/seeddesk-vm;\n"
    )
    service = (
        "[D-BUS Service]\n"
        f"Name={ACTIVATION_TARGET_APP_ID}\n"
        f"Exec=/opt/seeddesk/seeddesk-wayland-probe --activation-dbus-service --state-directory {state}\n"
    )
    mimeapps = (
        "[Default Applications]\n"
        f"text/plain={ACTIVATION_TARGET_APP_ID}.desktop;\n"
        f"x-scheme-handler/seeddesk-vm={ACTIVATION_TARGET_APP_ID}.desktop;\n"
    )
    guest.ssh(
        f"rm -rf {state}; {private_directories.private_directory_command(state)}; "
        f"printf %s {shlex.quote(source_entry)} | sudo tee {ACTIVATION_SOURCE_ENTRY} >/dev/null; "
        f"printf %s {shlex.quote(target_entry)} | sudo tee {ACTIVATION_TARGET_ENTRY} >/dev/null; "
        f"printf %s {shlex.quote(service)} | sudo tee {ACTIVATION_TARGET_SERVICE} >/dev/null; "
        f"printf %s {shlex.quote(mimeapps)} > {ACTIVATION_MIMEAPPS}; "  # atomic-write: exempt read only by activations clicked after this setup command returned
        "printf 'activation file\n' > /home/seedtest/seeddesk-activation.txt"  # atomic-write: exempt opened only by the file activation clicked after this setup command returned
    )

    journal_before = guest.ssh(
        "sudo journalctl -t seeddesk --no-pager -o cat"
    ).stdout
    mapped_before = journal_event_count(
        journal_before, "application_mapped", application_id="desktop-entry"
    )
    click_menu_result("activation source", "source")
    require(
        wait_for("source-ready")
        and wait_for("source-focused-surface", "main")
        and text("source-startup-token") == "present"
        and text("source-startup-id-matches") == "yes"
        and text("source-environment-scrubbed") == "yes"
        and wait_for("source-startup-activation-sent", "yes"),
        "the clicked desktop entry did not receive, consume, and redeem its launch token",
        "carry the broker-issued token through the installed-program launch and unset both environment spellings",
        f"ls -l {state}; journalctl -t seeddesk -o cat",
    )
    # Client ready/focus markers and the broker's mapping record cross separate publication
    # boundaries; wait for the journal record from the pre-launch baseline because client readiness
    # is not a journal delivery fence.
    journal, source_mapped = wait_for_journal(
        guest,
        journal_before,
        lambda value: journal_event_count(
            value, "application_mapped", application_id="desktop-entry"
        ) > mapped_before,
        20.0,
    )
    require(
        source_mapped,
        "the clicked activation source never became a canonical window",
        "adopt the installed program before applying generation focus policy",
        "journalctl -t seeddesk -o cat",
    )
    # Reads application_mapped in reverse to get the newly arrived source window because
    # wait_for_journal stops as soon as the event count exceeds the pre-launch baseline.
    source_window = next(
        (
            int(record["window"])
            for record in reversed(journal_events(journal, "application_mapped"))
            if record.get("application_id") == "desktop-entry"
            and record.get("window", "").isdigit()
        ),
        None,
    )
    require(
        source_window is not None,
        "the activation source's mapping named no canonical window",
        "publish the adopted window identity with the mapping record",
        "journalctl -t seeddesk -o cat",
    )
    assert_keyboard("source")

    write(
        "source-spawn-background",
        f"background\n{ACTIVATION_BACKGROUND_APP_ID}\n",
    )
    require(
        wait_for("background-ready")
        and text("background-startup-token") == "absent"
        and text("background-environment-scrubbed") == "yes",
        "the source's background child did not map with launch proof scrubbed",
        "remove launch tokens before descendants are created",
        f"ls -l {state}; journalctl -t seeddesk -o cat",
    )
    child_token = request_token(ACTIVATION_NEW_APP_ID)
    write(
        "source-launch-1",
        f"{child_token}\nnew\n{ACTIVATION_NEW_APP_ID}\n",
    )
    require(
        wait_for("source-launch-1-sent", "sent")
        and wait_for("new-ready")
        and text("new-startup-token") == "present"
        and text("new-startup-id-matches") == "yes"
        and text("new-environment-scrubbed") == "yes"
        and wait_for("new-startup-activation-sent", "yes")
        and wait_for("new-focused-surface", "main"),
        "a new app-to-app process did not consume its standard activation environment",
        "pass one token explicitly to the child and let its first mapped surface redeem it",
        f"ls -l {state}; journalctl -t seeddesk -o cat",
    )
    assert_keyboard("new")
    new_pid = int(text("new-pid"))
    press_key(guest, "alt-f4")
    with bounded_wait(MarginKind.PROCESS_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the activated child closing")) as wait:
        while not wait.expired:
            if guest.ssh(f"test ! -e /proc/{new_pid}", check=False).returncode == 0:
                wait.matched = True
                break
            time.sleep(0.1)
    require(
        guest.ssh(f"test ! -e /proc/{new_pid}", check=False).returncode == 0,
        "the activated child did not close through its ordinary toplevel request",
        "release the one client after its launch-environment proof",
        f"test -e /proc/{new_pid}; journalctl -t seeddesk -o cat",
    )

    focus_source()
    file_token = request_token(ACTIVATION_TARGET_APP_ID)
    write(
        "source-open-1",
        f"{file_token}\n/home/seedtest/seeddesk-activation.txt",
    )
    opened = (
        wait_for("source-open-1-sent", "sent")
        and wait_for("dbus-name-owned")
        and wait_count("dbus-open-count", 1, 20.0)
        and wait_for("dbus-ready")
        and wait_for("dbus-focused-surface", "main")
        and text("dbus-platform-token") == "present"
        and text("dbus-startup-token") == "absent"
        and text("dbus-environment-scrubbed") == "yes"
    )
    if not opened:
        # Keep the fixed, non-secret outcome markers before guest teardown;
        # the compound failure alone does not identify which promise failed.
        names = (
            "source-open-1-sent", "dbus-name-owned", "dbus-open-count", "dbus-ready",
            "dbus-focused-surface", "dbus-platform-token", "dbus-startup-token",
            "dbus-environment-scrubbed",
        )
        script = (
            "import json\nfrom pathlib import Path\n"
            f"root=Path({state!r})\nnames={names!r}\n"
            "def read(name):\n"
            "    if not (root/name).is_file(): return None\n"
            "    with (root/name).open('rb') as stream:\n"
            "        return stream.read(128).decode('utf-8','replace')\n"
            "print(json.dumps({name:read(name) for name in names}))\n"
        )
        receipt = guest.ssh("python3 -c " + shlex.quote(script)).stdout
        atomic_file.write_text(guest.work / "activation-open-failure.json", receipt)
    require(
        opened,
        "opening a file did not activate the selected D-Bus application with platform data",
        "honor seeddesk-mimeapps.list, auto-start the service, and carry the input token in Open's a{sv}",
        f"ls -l {state}; cat {ACTIVATION_MIMEAPPS}; journalctl -t seeddesk -o cat",
    )
    assert_keyboard("dbus")
    dbus_pid = int(text("dbus-pid"))
    dbus_identity = activation_service_identity(guest, dbus_pid)
    mapped_after_file = journal_event_count(
        guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout,
        "application_mapped",
        application_id="desktop-entry",
    )

    focus_source()
    uri_token = request_token(ACTIVATION_TARGET_APP_ID)
    write("source-open-2", f"{uri_token}\nseeddesk-vm://activation-link")
    require(
        wait_for("source-open-2-sent", "sent")
        and wait_count("dbus-open-count", 2, 20.0)
        and int(text("dbus-pid")) == dbus_pid
        and wait_for("dbus-focused-surface", "main"),
        "opening a URI did not reactivate the already-running D-Bus window",
        "route the desktop-specific scheme association to the existing standard application service",
        f"ls -l {state}; cat {ACTIVATION_MIMEAPPS}; journalctl -t seeddesk -o cat",
    )
    assert_keyboard("dbus")
    dbus_identity.require_current(guest)
    require(
        journal_event_count(
            guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout,
            "application_mapped",
            application_id="desktop-entry",
        )
        == mapped_after_file,
        "reactivating the D-Bus application mapped a second target window",
        "deliver Open to the service already owning its well-known name",
        "journalctl -t seeddesk -o cat; ps -U seedtest -o pid,ppid,args",
    )

    focus_source()
    click_menu_result("activation target", "existing-dbus-target")
    require(
        wait_count("dbus-activate-count", 1, 20.0)
        and int(text("dbus-pid")) == dbus_pid
        and wait_for("dbus-focused-surface", "main")
        and text("dbus-platform-token") == "present",
        "the Start menu did not activate the existing single-instance D-Bus application",
        "find its earlier private bus, send standard Activate platform data, and preserve its process",
        f"ls -l {state}; journalctl -t seeddesk -o cat; ps -U seedtest -o pid,ppid,args",
    )
    assert_keyboard("dbus")
    dbus_identity.require_current(guest)

    # The launcher boundary has completed. Portable focus and attention
    # continuity across a replacement are exercised by the headless session.
    pids = tuple(int(text(f"{marker}-pid")) for marker in ("source", "background", "dbus"))
    stop_activation_probes(guest, state, pids)
    if terminal is None:
        return_keyboard_to_terminal(guest, state)
    else:
        return_keyboard_to_retained_terminal(guest, terminal, bridge, deadline=deadline)
