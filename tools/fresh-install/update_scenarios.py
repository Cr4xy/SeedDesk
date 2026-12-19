import json
from pathlib import Path
import re
import shlex
import time

import atomic_file
import guest_harness
import recovery_scenarios
import runtime_probe

HELPER = "/var/tmp/seeddesk-fresh-update-helper.py"
SCENE_UNITS_PER_PIXEL = 1024  # The public SceneRect coordinate contract.
FRESH_SOURCE = "package lists checked within the last hour"


def command(action, value=None):
    result = 'cd SeedDesk && python3 -B ' + HELPER + ' --root "$PWD" ' + shlex.quote(action)
    return result + (" " + shlex.quote(value) if value is not None else "")


def upload(guest):
    guest_harness.upload_guest_helper(guest, Path(__file__).with_name("update_guest.py"), HELPER, "update-helper")


def prepare(f, guest, profile):
    upload(guest)
    guest.run("update-prepare", command("prepare", profile.update_mirror), sudo=True, timeout=f.READY_SECONDS)


def call(guest, action, value=None, *, name=None, timeout=None):
    kwargs = {"timeout": timeout} if timeout is not None else {}
    guest.run(name or "update-" + action, command(action, value), sudo=True, **kwargs)


def diagnose(guest):
    try:
        call(guest, "diagnose-refresh", name="native-refresh-diagnostics")
    finally:
        raw = guest.privileged_output(command("report"))
        atomic_file.write_text(guest.machine.artifacts / "native-refresh-evidence.json", raw)


def evidence(guest, name, *, full=False):
    raw = guest.privileged_output(command("snapshot" if full else "status"))
    value = json.loads(raw)
    atomic_file.write_text(guest.machine.artifacts / (name + ".json"), json.dumps(value, indent=2) + "\n")
    return value


def desktop_source(document):
    """A foreign or truncated provider cannot prove a warning or its absence."""
    sources = [source for source in document.get("sources", [])
               if source.get("application_id") == "seeddesk-desktop" and source.get("window") is None]
    if (document.get("schema") != 1 or not document.get("session_id")
            or not document.get("broker_build_id") or not document.get("desktop_build_id")
            or len(sources) != 1):
        raise ValueError("The warning inventory has no exact desktop source")
    source = sources[0]
    if (source.get("status") != "complete" or source.get("nodes_complete") is not True
            or source.get("nodes_total") != len(source.get("nodes", []))
            or source.get("build_id") != document["desktop_build_id"]):
        raise ValueError("The warning inventory's desktop source is incomplete")
    authentication = source.get("authentication")
    if authentication is not None and (not isinstance(authentication, dict)
                                       or authentication.get("phase") != "inactive"):
        raise ValueError("Authentication covers the warning inventory")
    return source["nodes"]


def warning_page(document):
    nodes = desktop_source(document)
    title = [node for node in nodes if node.get("control_id") == "warnings-title"]
    if len(title) != 1:
        raise ValueError("The warnings panel is not open")
    value = title[0].get("value") or {}
    matched = re.fullmatch(r"Warnings \(([0-9]+)\)", value.get("text", ""))
    if value.get("kind") != "text" or value.get("complete") is not True or not matched:
        raise ValueError("The panel has no complete warning count")
    result = {}
    for node in nodes:
        if node.get("role") != "warning":
            continue
        value = node.get("value") or {}
        control = node.get("control_id", "")
        if (not re.fullmatch(r"warning-[0-9a-f]{32}(?:\.[0-9a-f]{16})?", control) or value.get("kind") != "text"
                or value.get("complete") is not True
                or value.get("selection") is not None or "\n" not in value.get("text", "")):
            raise ValueError("A visible warning has no complete stable text")
        if control in result:
            raise ValueError("The warning inventory repeats a row identity")
        result[control] = value["text"]
    return int(matched[1]), result, title[0]


def inventory(f, guest):
    installed = f.installed_probe_controller(guest)
    if installed is None:
        raise f.Failure("No installed controller for update warning inspection")
    return json.loads(guest.output(shlex.join(runtime_probe.command(installed, "ui-inventory"))))


def point(node, machine):
    spans = node.get("region", {}).get("spans", [])
    if len(spans) != 1 or spans[0].get("coverage") != 255:
        raise ValueError("The selected warning control has no unambiguous rectangle")
    rectangle = spans[0]["rectangle"]
    x = (rectangle["x"] + rectangle["width"] // 2) // SCENE_UNITS_PER_PIXEL
    y = (rectangle["y"] + rectangle["height"] // 2) // SCENE_UNITS_PER_PIXEL
    if not (0 <= x < machine.screen_width and 0 <= y < machine.screen_height):
        raise ValueError("The warning control lies outside the observed display")
    return x, y


def input_at(guest, node, button):
    machine = guest.machine
    machine.screenshot("update-input")
    x, y = point(node, machine)
    guest_harness.click_tablet_point(machine, x, y, button=button)


def open_panel(f, guest, *, reset=False):
    document = inventory(f, guest)
    nodes = desktop_source(document)
    opened_before = any(node.get("control_id") == "warnings-title" for node in nodes)
    if opened_before and not reset:
        return
    badges = [node for node in nodes if re.fullmatch(r"Warnings \([0-9]+\)", node.get("label", ""))
              and node.get("interaction", {}).get("supports_press") is True]
    if not badges and not opened_before:
        return False  # Complete desktop inventory positively has no warning badge.
    if len(badges) != 1:
        raise f.Failure("No unique visible warning badge")
    if opened_before:
        input_at(guest, badges[0], "left")
        f.wait_until(guest.machine, "Warnings did not close",
                     lambda: "The panel remains open" if any(node.get("control_id") == "warnings-title"
                        for node in desktop_source(inventory(f, guest))) else None,
                     f.ACTION_SECONDS, "update-warnings-not-closed")
    input_at(guest, badges[0], "left")
    def opened():
        try:
            warning_page(inventory(f, guest))
            return None
        except ValueError as error:
            return str(error)
    f.wait_until(guest.machine, "Warnings did not open", opened, f.ACTION_SECONDS, "update-warnings-not-open")
    return True


def all_warnings(f, guest, name):
    # A real hourly refresh/backoff leaves the account idle long enough to
    # lock. Recover with ordinary password input before observing the panel;
    # a complete lock-screen inventory cannot prove warning absence.
    if (f.seeddesk_login(guest) or {}).get("LockedHint") == "yes":
        recovery_scenarios.unlock(f, guest)
    # Opening through the tray starts at row zero, including after a prior
    # traversal. Closing/opening is observed before reading the first page.
    if open_panel(f, guest, reset=True) is False:
        document = inventory(f, guest)
        nodes = desktop_source(document)
        if any(node.get("role") == "warning" or re.fullmatch(r"Warnings \([0-9]+\)", node.get("label", "")) for node in nodes):
            raise ValueError("Warnings changed while checking an empty panel")
        atomic_file.write_text(guest.machine.artifacts / (name + "-inventory.json"), json.dumps([document], indent=2) + "\n")
        return {}
    count, _, _ = warning_page(inventory(f, guest))
    pages, combined = [], {}
    for _ in range(count + 2):
        document = inventory(f, guest)
        current_count, page, title = warning_page(document)
        if current_count != count:
            raise ValueError("Warnings changed while traversing the panel")
        if any(control in combined and combined[control] != text for control, text in page.items()):
            raise ValueError("A warning changed while traversing the panel")
        pages.append(document)
        combined.update(page)
        if len(combined) == count:
            atomic_file.write_text(guest.machine.artifacts / (name + "-inventory.json"), json.dumps(pages, indent=2) + "\n")
            return combined
        if len(combined) > count:
            raise ValueError("Warning traversal stopped before accounting for every row")
        if not page:
            raise ValueError("The counted warning list has no visible rows")
        input_at(guest, title, "wheel-down")
        f.wait_until(guest.machine, "Warning traversal did not advance",
                     lambda: "The old page is still visible" if warning_page(inventory(f, guest))[1] == page else None,
                     f.ACTION_SECONDS, name + "-scroll-did-not-advance")
    raise ValueError("The warning traversal exceeded the panel's row count")


def expected_text(package, update, source):
    return (package + "\n" + update["installed"] + " installed; " + update["available"] + " available"
            + ("; held by package configuration" if update["held"] else "") + "; " + source)


def notice_mismatch(rows, expected, source, absent=()):
    # Other providers may publish unrelated warnings. Native update rows have
    # this complete sentence contract; every such row must match the query,
    # including held state and the published source, with no stale extra row.
    wanted = {expected_text(package, update, source) for package, update in expected.items()}
    observed = [text for text in rows.values()
                if re.fullmatch(r"[^\n]+\n[^\n]+ installed; [^\n]+ available; [^\n]+", text)]
    if set(observed) != wanted or len(observed) != len(wanted):
        return "Native warnings differ: missing=" + repr(sorted(wanted - set(observed))) + "; extra=" + repr(sorted(set(observed) - wanted))
    for package in absent:
        if any(text.split("\n", 1)[0] == package for text in rows.values()):
            return "A removed or upgraded package still has a warning: " + package
    return None


def assert_notices(f, guest, snapshot, source, name, *, absent=()):
    expected = snapshot["updates"]
    def probe():
        try:
            rows = all_warnings(f, guest, name)
            return notice_mismatch(rows, expected, source, absent)
        except (ValueError, f.Failure) as error:
            return str(error)
    f.wait_until(guest.machine, "Update notices did not match native evidence", probe,
                 f.ACTION_SECONDS, name + "-notices-failed")


def assert_host(f, baseline, current):
    if baseline["host_sync"] != current["host_sync"]:
        raise f.Failure("A product update scan changed the host sync database")


def schedule_completed(value, usable, failures, previous):
    schedule = value["schedule"]
    return (schedule is not None and schedule["usable"] == usable and schedule["failures"] == failures
            and schedule["next_refresh"] > value["now"]
            and (previous is None or value["schedule_mtime_ns"] != previous))


def wait_schedule(f, guest, name, *, usable, failures, previous=None):
    result = {}
    def probe():
        value = evidence(guest, name)
        if not schedule_completed(value, usable, failures, previous):
            return "The update worker has not published the requested refresh outcome"
        result.update(value)
        return None
    f.wait_until(guest.machine, "Update refresh did not complete", probe, f.READY_SECONDS, name + "-not-refreshed")
    return result


def refresh(f, guest, name, *, clear=False, stale=False):
    before = evidence(guest, name + "-before")
    call(guest, "clear" if clear else "stale" if stale else "expire", name=name + "-expire", timeout=f.READY_SECONDS)
    wait_schedule(f, guest, name, usable=True, failures=0, previous=before["schedule_mtime_ns"])
    value = evidence(guest, name + "-after", full=True)
    if stale and value["private_lock"]:
        raise f.Failure("The stale private lock survived a successful refresh")
    return value


def hourly(f, guest, baseline):
    due = baseline["schedule"]["next_refresh"]
    began = baseline["now"]
    if not 3500 <= due - began <= 3600:
        raise f.Failure("The successful private cache did not schedule an hourly refresh")
    requests = len(baseline["requests"])
    result = {}
    deadline = time.monotonic() + 3600 + f.READY_SECONDS
    while time.monotonic() < deadline:
        current = evidence(guest, "update-hourly-progress")
        additions = current["requests"][requests:]
        if any(entry["started"] < due for entry in additions):
            raise f.Failure("The private cache downloaded again before its hourly deadline")
        schedule = current["schedule"]
        if schedule["next_refresh"] > due and schedule["usable"] and schedule["failures"] == 0:
            if not additions or current["now"] < due:
                raise f.Failure("The hourly refresh has no subsequent real mirror requests")
            result = evidence(guest, "update-hourly-after", full=True)
            break
        # The guest schedule and relay log have no host-side notification.
        time.sleep(30)  # sleep: exempt poll the real guest refresh schedule; do not advance its wall clock
    if not result:
        raise f.Failure("The real hourly refresh did not finish")
    assert_host(f, baseline, result)
    assert_notices(f, guest, result["private"], FRESH_SOURCE, "update-hourly")
    return result


def reused(f, guest, baseline):
    result = refresh(f, guest, "update-reuse")
    additions = [entry for entry in result["requests"][len(baseline["requests"]):]
                 if entry["event"] == "finished" and entry["path"].endswith(".db")]
    if not additions or not any(entry.get("status") == 304 for entry in additions):
        raise f.Failure("No unchanged live database was reused through a conditional download")
    for entry in additions:
        leaf = entry["path"].rsplit("/", 1)[1]
        before, after = baseline["private_sync"].get(leaf), result["private_sync"].get(leaf)
        if not entry["complete"] or not entry["if_modified_since"] or before is None or after is None:
            raise f.Failure("A live reuse request has incomplete cache or conditional evidence")
        if entry["status"] == 304:
            if entry["bytes"] != 0 or before != after:
                raise f.Failure("An unchanged live database was redownloaded or rewritten")
        elif entry["status"] != 200 or not entry["bytes"] or entry["sha256"] != after["sha256"] or before["sha256"] == after["sha256"]:
            raise f.Failure("A refreshed live database did not prove an actual upstream change")
    assert_host(f, baseline, result)


def fallback(f, guest, baseline, tool):
    call(guest, "remove", tool)
    before = evidence(guest, "update-without-" + tool + "-before")
    call(guest, "clear", name="update-without-" + tool + "-clear", timeout=f.READY_SECONDS)
    wait_schedule(f, guest, "update-without-" + tool, usable=False, failures=1,
                  previous=before["schedule_mtime_ns"])
    value = evidence(guest, "update-without-" + tool + "-after", full=True)
    source = ("downloaded system package lists; install pacman-contrib for current updates" if tool == "pacman-contrib"
              else "downloaded system package lists; install fakeroot for current updates")
    assert_host(f, baseline, value)
    if not value["host"]["updates"]:
        raise f.Failure("Real host indexes have no updates; fallback notices were not exercised")
    assert_notices(f, guest, value["host"], source, "update-without-" + tool)
    call(guest, "restore", tool)
    value = refresh(f, guest, "update-restored-" + tool)
    assert_notices(f, guest, value["private"], FRESH_SOURCE, "update-restored-" + tool)


def held(f, guest, baseline):
    package = next(iter(baseline["private"]["updates"]))
    call(guest, "hold", package)
    current = evidence(guest, "update-held", full=True)
    if not current["private"]["updates"].get(package, {}).get("held"):
        raise f.Failure("The real ignored-package fixture has no native held row")
    assert_notices(f, guest, current["private"], FRESH_SOURCE, "update-held")
    assert_host(f, baseline, current)
    call(guest, "hold", name="update-unheld")


def changed(f, guest, baseline):
    raw = guest.privileged_output(command("installed-remove"))
    atomic_file.write_text(guest.machine.artifacts / "update-installed-change.json", raw)
    package = json.loads(raw)["package"]
    current = evidence(guest, "update-installed-change-after", full=True)
    assert_notices(f, guest, current["private"], FRESH_SOURCE, "update-installed-change", absent=(package,))
    assert_host(f, baseline, current)
    if current["schedule"] != baseline["schedule"]:
        raise f.Failure("A local package change unnecessarily redownloaded fresh private indexes")
    call(guest, "installed-restore")
    restored = evidence(guest, "update-installed-restored", full=True)
    assert_notices(f, guest, restored["private"], FRESH_SOURCE, "update-installed-restored")


def backoff(f, guest, baseline):
    call(guest, "offline")
    call(guest, "expire", name="update-offline-expire", timeout=f.READY_SECONDS)
    first = wait_schedule(f, guest, "update-offline", usable=True, failures=1,
                          previous=baseline["schedule_mtime_ns"])
    delay = first["schedule"]["next_refresh"] - first["now"]
    if not 850 <= delay <= 900:
        raise f.Failure("A download failure did not schedule the first backoff interval")
    current = evidence(guest, "update-offline-after", full=True)
    assert_host(f, baseline, current)
    assert_notices(f, guest, current["private"], "saved package lists; may be out of date", "update-offline")
    recovery_scenarios.restart(f, guest, "update-backoff-restart")
    preserved = evidence(guest, "update-backoff-restart-after", full=True)
    if preserved["schedule"] != current["schedule"] or preserved["requests"] != current["requests"]:
        raise f.Failure("Restart lost the cache backoff or attempted an early download")
    call(guest, "expire", name="update-second-failure-expire", timeout=f.READY_SECONDS)
    second = wait_schedule(f, guest, "update-second-failure", usable=True, failures=2,
                           previous=preserved["schedule_mtime_ns"])
    if not 1750 <= second["schedule"]["next_refresh"] - second["now"] <= 1800:
        raise f.Failure("A consecutive download failure did not increase its backoff")
    call(guest, "online")
    restored = refresh(f, guest, "update-online-recovery")
    assert_host(f, baseline, restored)
    assert_notices(f, guest, restored["private"], FRESH_SOURCE, "update-online-recovery")


def marker_notice(f, guest, label, *, open_first_page=True):
    if open_first_page:
        open_panel(f, guest, reset=True)
    def probe():
        try:
            document = inventory(f, guest)
            _, rows, _ = warning_page(document)
            if any(text.split("\n", 1)[0] == "Update diagnostic marker " + label for text in rows.values()):
                # Positive evidence needs this complete visible page, not a
                # traversal of every unrelated update row after the stall ends.
                atomic_file.write_text(guest.machine.artifacts / ("update-marker-" + label + "-inventory.json"),
                                       json.dumps([document], indent=2) + "\n")
                return None
            return "The independent warning has not changed"
        except (ValueError, f.Failure) as error:
            return str(error)
    f.wait_until(guest.machine, "Other warning sources stopped updating", probe,
                 f.ACTION_SECONDS, "update-marker-not-updated")


def stalled(f, guest, baseline):
    call(guest, "marker", "A")
    marker_notice(f, guest, "A")
    call(guest, "mode", "stall")
    before = evidence(guest, "update-stall-before")
    call(guest, "expire", name="update-stall-expire", timeout=f.READY_SECONDS)
    def started():
        value = evidence(guest, "update-stall-progress")
        return None if any(entry["event"] == "stalled" for entry in value["requests"][len(before["requests"]):]) else "No real database stream has stalled yet"
    f.wait_until(guest.machine, "No stalled mirror stream", started, f.ACTION_SECONDS, "update-stream-not-stalled")
    call(guest, "marker", "B")
    marker_notice(f, guest, "B", open_first_page=False)
    during = evidence(guest, "update-stall-other-warning")
    if during["schedule"]["failures"] != 0:
        raise f.Failure("The other-warning evidence was collected after the download had already failed")
    failed = wait_schedule(f, guest, "update-stall-failed", usable=True, failures=1,
                           previous=before["schedule_mtime_ns"])
    call(guest, "mode", "normal")
    current = evidence(guest, "update-stall-after", full=True)
    if current["helpers"] != baseline["helpers"]:
        raise f.Failure("The stalled checkupdates run left live fakeroot or update helpers")
    assert_host(f, baseline, current)
    if failed["schedule"]["next_refresh"] <= failed["now"]:
        raise f.Failure("The stalled download did not enter backoff")
    restored = refresh(f, guest, "update-stall-recovery")
    assert_host(f, baseline, restored)
    assert_notices(f, guest, restored["private"], FRESH_SOURCE, "update-stall-recovery")
    call(guest, "marker", "absent")


def run(f, guest, step, profile):
    baseline = {}
    def initial():
        recovery_scenarios.restart(f, guest, "update-initial-restart")
        wait_schedule(f, guest, "update-initial", usable=True, failures=0)
        baseline.update(evidence(guest, "update-initial-after", full=True))
        if not baseline["private"]["updates"]:
            raise f.Failure("The live mirror has no pending updates; required update notices were not exercised")
        assert_notices(f, guest, baseline["private"], FRESH_SOURCE, "update-initial")
    step("fresh private updates from live rolling mirrors", initial)
    def restart_cache():
        recovery_scenarios.restart(f, guest, "update-cache-restart")
        current = evidence(guest, "update-cache-restart-after", full=True)
        if any(current[key] != baseline[key] for key in ("schedule", "private_sync", "requests")):
            raise f.Failure("Restart failed to retain or reuse the fresh private cache")
        assert_host(f, baseline, current)
        assert_notices(f, guest, current["private"], FRESH_SOURCE, "update-cache-restart")
    step("private update cache survives account Restart", restart_cache)
    hourly_result = {}
    step("private update cache refreshes after a real hour", lambda: hourly_result.update(hourly(f, guest, baseline)))
    step("unchanged live downloads are reused", lambda: reused(f, guest, hourly_result))
    step("held native updates remain visible", lambda: held(f, guest, evidence(guest, "update-before-held", full=True)))
    step("installed-package changes update notices without downloading", lambda: changed(f, guest, evidence(guest, "update-before-installed-change", full=True)))
    step("fallback without pacman-contrib names downloaded host indexes", lambda: fallback(f, guest, baseline, "pacman-contrib"))
    step("fallback without fakeroot names downloaded host indexes", lambda: fallback(f, guest, baseline, "fakeroot"))
    step("offline updates retain cache and back off across Restart", lambda: backoff(f, guest, evidence(guest, "update-before-offline", full=True)))
    step("stalled downloads keep other warnings live and recover", lambda: stalled(f, guest, evidence(guest, "update-before-stall", full=True)))
    step("stale private lock is reclaimed by the next refresh", lambda: assert_host(f, baseline, refresh(f, guest, "update-stale-lock", stale=True)))
    before_upgrade = evidence(guest, "update-before-upgrade", full=True)
    step("complete native upgrade from live mirrors", lambda: call(guest, "upgrade", name="update-full-upgrade", timeout=f.STEP_SECONDS))
    def cleared():
        current = refresh(f, guest, "update-after-upgrade")
        if current["private"]["updates"] or current["host"]["updates"]:
            raise f.Failure("The full native upgrade still has pending updates")
        assert_notices(f, guest, current["private"], FRESH_SOURCE, "update-after-upgrade",
                       absent=tuple(before_upgrade["private"]["updates"]))
    step("update notices clear after the complete upgrade", cleared)


def finish(f, guest):
    try:
        call(guest, "cleanup", name="update-fixture-cleanup", timeout=f.READY_SECONDS)
    finally:
        raw = guest.privileged_output(command("report"))
        atomic_file.write_text(guest.machine.artifacts / "update-evidence.json", json.dumps(json.loads(raw), indent=2) + "\n")
