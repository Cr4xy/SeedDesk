"""
Manual upgrade diagnostic (adds no acceptance case or restart protocol change): creates
Settings/Notepad via real input and a dormant Mutator chat via CLI + synthetic message without
starting a provider.
Runs sudo make run-fast before Restart SeedDesk when candidate root/scripts/root_work_status.py
reports root work due, then re-reads all state with candidate readers.
"""

from contextlib import suppress
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import time

import atomic_file
import guest_harness

MARKER = "SeedDeskUpgradeSurvival"
APPEARANCE = ".config/seeddesk/appearance/preferences.json"
NOTES = ".local/share/seeddesk-notepad/content"


def commit(root, value):
    result = subprocess.check_output(["git", "-C", str(root), "rev-parse", "--verify",
                                      value + "^{commit}"], text=True).strip()
    if not re.fullmatch(r"[a-f0-9]{40}", result):
        raise ValueError("The upgrade needs an exact committed revision.")
    return result


def transfer_checkout(f, guest, baseline, candidate):
    """Preserve commit identities and history; an archive re-commit cannot do that."""
    guest_harness.transfer_git_revisions(
        f, guest, (baseline, candidate),
        error_message="The exact upgrade commits could not be copied into the guest.")
    guest.run("checkout-baseline", f"cd SeedDesk && git reset --hard {baseline} && test $(git rev-parse HEAD) = {baseline}")


def inventory(f, guest, name):
    controller = f.installed_probe_controller(guest)
    if controller is None:
        raise f.Failure("The installed controller is absent.")
    value = json.loads(guest.output(shlex.join(f.runtime_probe.command(controller, "ui-inventory"))))
    atomic_file.write_text(guest.machine.artifacts / (name + ".json"), json.dumps(value, indent=2) + "\n")
    return value


def matching_nodes(value, application, *, control=None, label=None, role=None, checked=None):
    """A partial or foreign provider never supplies a control to click."""
    if value.get("sources_complete") is not True:
        return []
    return [node for source in value.get("sources", [])
            if source.get("application_id") == application and source.get("status") == "complete"
            and source.get("nodes_complete") is True
            for node in source.get("nodes", [])
            if (control is None or node.get("control_id") == control)
            and (label is None or node.get("label") == label)
            and (role is None or node.get("role") == role)
            and (checked is None or node.get("interaction", {}).get("checked") is checked)]


def wait_node(f, guest, application, **selector):
    found = []

    def observe():
        found[:] = matching_nodes(inventory(f, guest, "ui-latest"), application, **selector)
        return None if len(found) == 1 else f"Expected one {application} control, observed {len(found)}."

    f.wait_until(guest.machine, "The upgrade fixture could not find its control", observe,
                 f.ACTION_SECONDS, "ui-missing")
    return found[0]


def click_node(f, guest, application, **selector):
    # Re-query immediately before input; coordinates are translated scene units.
    node = wait_node(f, guest, application, **selector)
    if node.get("interaction", {}).get("enabled") is not True:
        raise f.Failure("The upgrade fixture's control is disabled.")
    spans = node.get("region", {}).get("spans", [])
    if not spans:
        raise f.Failure("The upgrade fixture's control has no visible region.")
    rect = spans[0]["rectangle"]
    width = guest.machine.screen_width
    height = guest.machine.screen_height
    x = (rect["x"] + rect["width"] / 2) / 1024
    y = (rect["y"] + rect["height"] / 2) / 1024
    if not (0 <= x < width and 0 <= y < height):
        raise f.Failure("The upgrade fixture's control is outside the display.")
    guest_harness.click_tablet_point(guest.machine, x, y, use_round=True)


def type_letters(f, guest, text):
    guest.machine.send_keys(*f.desktop_checks.key_chords(text))


def launch_app(f, guest, search, application):
    guest.machine.send_keys(["meta_l"])
    type_letters(f, guest, search)
    # The real Start menu supplies a positive search result before Enter.
    f.wait_until(guest.machine, "The Start menu did not find the upgrade application",
                 lambda: None if any(search.lower() in node.get("label", "").lower()
                     for source in inventory(f, guest, "start-menu").get("sources", [])
                     if source.get("application_id") == "seeddesk-desktop"
                     for node in source.get("nodes", [])) else "No matching Start menu result.",
                 f.ACTION_SECONDS, "start-missing")
    guest.machine.send_keys(["ret"])
    f.wait_until(guest.machine, "The upgrade application did not open",
                 lambda: None if f.desktop_checks.mapped_windows(f.observe_desktop(guest), application)
                 else "The application has no mapped window.", f.ACTION_SECONDS, "app-missing")
    guest.machine.screenshot(application)


def appearance(guest):
    return json.loads(guest.output("cat " + shlex.quote(APPEARANCE)))


def open_background(f, guest):
    """Settings opens on its Appearance page, whose tabs have not always opened on the same one."""
    launch_app(f, guest, "Settings", "settings")
    click_node(f, guest, "settings", role="tab", label="Background")


def seed_settings(f, guest):
    open_background(f, guest)
    click_node(f, guest, "settings", control="appearance-all-screens")
    wait_node(f, guest, "settings", control="appearance-all-screens", checked=True)
    click_node(f, guest, "settings", control="appearance-background-solid")
    wait_node(f, guest, "settings", control="appearance-background-solid", checked=True)
    click_node(f, guest, "settings", control="appearance-apply")

    def saved():
        try:
            return None if appearance(guest).get("preferences", {}).get("background", {}).get("kind") == "solid" else "The new background has not been saved."
        except (f.Failure, ValueError):
            return "The appearance file is not available yet."

    f.wait_until(guest.machine, "Settings did not save its change", saved, f.ACTION_SECONDS, "settings-unsaved")
    result = appearance(guest)
    atomic_file.write_text(guest.machine.artifacts / "settings-before.json", json.dumps(result, indent=2) + "\n")
    guest.machine.send_keys(["alt", "f4"])
    return result


def note_contents(guest):
    script = "from pathlib import Path; import json; p=Path.home()/" + repr(NOTES) + "; print(json.dumps({x.name:x.read_text() for x in p.glob('*.txt')}))"
    return json.loads(guest.output("python3 -c " + shlex.quote(script)))


def seed_note(f, guest):
    launch_app(f, guest, "Notepad", "notepad")
    click_node(f, guest, "notepad", role="text-area")
    type_letters(f, guest, MARKER)
    guest.machine.send_keys(["ctrl", "s"])
    f.wait_until(guest.machine, "Notepad did not store the upgrade text",
                 lambda: None if MARKER in note_contents(guest).values() else "The note is not stored yet.",
                 f.ACTION_SECONDS, "note-unsaved")
    guest.machine.screenshot("note-before")
    guest.machine.send_keys(["alt", "f4"])
    return {name: text for name, text in note_contents(guest).items() if text == MARKER}


def seed_chat(f, guest):
    # CLI creates the real chat identity/header. Only fixture data is added;
    # no provider or external message is started by this diagnostic.
    script = r'''
import json, re, subprocess, time
from pathlib import Path
root = Path.home()/"SeedDesk"
common = Path(subprocess.check_output(["git", "-C", str(root), "rev-parse", "--path-format=absolute", "--git-common-dir"], text=True).strip())
output = subprocess.check_output([str(root/"target/release/seeddesk-mutator"), "--seeddesk-mutator-prepare-chat-cli"], cwd=root, input=MARKER, text=True)
identity = output.strip().splitlines()[-1]
if not re.fullmatch(r"[a-f0-9]{32}", identity):
    raise RuntimeError("The chat CLI did not finish with a valid identity: " + output[-1000:])
transcript = common/"seeddesk/mutator-chats"/(identity+".jsonl")
if not transcript.is_file():
    raise RuntimeError("The created chat has no durable transcript at " + str(transcript) + "; CLI output: " + output[-1000:])
with transcript.open("a") as stream:
    stream.write(json.dumps({"kind":"user", "text":MARKER, "at_unix_ms":int(time.time()*1000)})+"\n")
prepared = transcript.with_suffix(".prepared")
temporary = prepared.with_name(prepared.name + ".new")
temporary.write_text("[]\n")
temporary.replace(prepared)
print(identity)
'''
    script = "MARKER=" + repr(MARKER) + "\n" + script
    identity = guest.output("python3 -c " + shlex.quote(script)).strip()
    if not re.fullmatch(r"[0-9a-f]{32}", identity):
        raise f.Failure("The upgrade fixture did not create a Mutator chat.")
    read_chat(f, guest, identity, "chat-before")
    return identity


def read_chat(f, guest, identity, name):
    text = guest.output(f"cd SeedDesk && python3 scripts/chat_transcript.py {identity}")
    atomic_file.write_text(guest.machine.artifacts / (name + ".txt"), text)
    if MARKER not in text:
        raise f.Failure("The Mutator reader did not recover the upgrade message.")


def identity(f, guest, expected, name):
    observed = inventory(f, guest, name)
    if observed.get("broker_build_id") != expected or observed.get("desktop_build_id") != expected:
        raise f.Failure("The running broker or desktop is not the expected upgrade commit.")
    if not observed.get("session_id"):
        raise f.Failure("The running session has no observed identity.")
    return observed["session_id"]


def verify_state(f, guest, settings, note, chat):
    open_background(f, guest)
    chosen = wait_node(f, guest, "settings", control="appearance-background-solid", checked=True)
    if chosen.get("interaction", {}).get("checked") is not True:
        raise f.Failure("Candidate Settings did not load the chosen background.")
    loaded = appearance(guest)
    atomic_file.write_text(guest.machine.artifacts / "settings-after.json", json.dumps(loaded, indent=2) + "\n")
    if loaded.get("preferences", {}).get("background") != settings.get("preferences", {}).get("background"):
        raise f.Failure("The Settings change did not survive the upgrade.")
    guest.machine.send_keys(["alt", "f4"])
    read_chat(f, guest, chat, "chat-after")
    # Reopen through the new app before reading its persisted text: this catches
    # a candidate that loses recovery state while opening it.
    launch_app(f, guest, "Notepad", "notepad")
    actual = note_contents(guest)
    atomic_file.write_text(guest.machine.artifacts / "notes-after.json", json.dumps(actual, indent=2) + "\n")
    if not note or any(actual.get(name) != text for name, text in note.items()):
        raise f.Failure("The Notepad text did not survive the upgrade.")
    # Document text is intentionally opaque to inventory. Find gives positive
    # evidence from the candidate's loaded document instead of an absent line.
    guest.machine.send_keys(["ctrl", "f"])
    wait_node(f, guest, "notepad", role="text-field", label="Find: nothing typed yet")
    type_letters(f, guest, MARKER)
    wait_node(f, guest, "notepad", role="text-field", label="Find: " + MARKER)
    guest.machine.send_keys(["ret"])
    wait_node(f, guest, "notepad", role="text", label="1 of 1")
    inventory(f, guest, "note-after-search")
    guest.machine.screenshot("note-after")


ROOT_WORK_STATUS_COMMAND = (
    "/usr/bin/python3 -I -B /home/seedtest/SeedDesk/root/scripts/root_work_status.py"
    " --root /home/seedtest/SeedDesk --tier development --json --fresh"
)


def root_work_status(f, guest):
    completed = subprocess.run(guest.argv(ROOT_WORK_STATUS_COMMAND),
                               capture_output=True, text=True, timeout=120)
    raw = {"exit_status": completed.returncode, "stdout": completed.stdout, "stderr": completed.stderr}
    atomic_file.write_text(guest.machine.artifacts / "root-work-status.json", json.dumps(raw, indent=2) + "\n")
    if completed.returncode not in (0, 3):
        detail = (completed.stderr or completed.stdout).strip()[-2000:]
        raise f.Failure(f"Candidate root_work_status.py failed with status {completed.returncode}: {detail}")
    lines = [line for line in completed.stdout.splitlines() if line.strip()]
    if not lines:
        raise f.Failure("Candidate root_work_status.py produced no JSON status.")
    try:
        document = json.loads(lines[-1])
    except ValueError as error:
        raise f.Failure(f"Candidate root_work_status.py returned invalid JSON: {error}") from error
    if not isinstance(document, dict) or not isinstance(document.get("due"), bool) or document.get("error") is True:
        raise f.Failure(f"Candidate root_work_status.py returned an invalid status: {document!r}")
    if (completed.returncode == 3) != document["due"]:
        raise f.Failure(
            f"Candidate root_work_status.py exit status {completed.returncode} disagrees with due={document['due']!r}."
        )
    return document


def update_root(f, guest, profile, report):
    command = profile.launch_command.format(launch="run-fast")
    try:
        if not profile.dependency_confirmations:
            guest.run("root-update", command, sudo=True)
        else:
            marker = "SeedDesk fresh-install sudo password: "
            guest.answer("root-update", f"sudo -kS -p {shlex.quote(marker)} sh -c {shlex.quote(command)}",
                         [(marker.encode(), f.PASSWORD.encode() + b"\n")],
                         confirmations=profile.dependency_confirmations)
        report["root_update_status"] = 0
    except f.CommandFailure as error:
        report["root_update_status"] = error.exit_status
        raise f.Failure(f"Root update (sudo make run-fast) failed with status {error.exit_status}: {error}") from error


def apply_update(f, guest, profile, report, candidate, step):
    status = step("check root work", "privileged_controller", lambda: root_work_status(f, guest))
    report["root_work_status"] = status
    report["root_work_due"] = status["due"]
    if status["due"]:
        report["update_route"] = "sudo make run-fast then account-restart"
        step("sudo make run-fast", "install_uninstall", lambda: update_root(f, guest, profile, report))
    else:
        report["update_route"] = "account-restart"
    step("restart SeedDesk", "privileged_controller", lambda: restart(f, guest, report, candidate))


def restart(f, guest, report, candidate):
    mode = guest.output(f.runtime_probe.ROOT_MODE_QUERY).strip()
    report["restart_mode"] = mode
    if mode != "account-v1":
        raise f.Failure(f"The installed spawner reported an unknown launch mode: {mode}.")
    controller = f.installed_probe_controller(guest)
    if controller is None or controller.get("account_controller") is not True:
        raise f.Failure("The installed account controller is absent.")
    command = shlex.join([controller["path"], "account-restart", "--project-root",
                          "/home/seedtest/SeedDesk", "--expected-head", candidate])
    journal_command = "journalctl -b --no-pager -o cat _SYSTEMD_USER_UNIT=seeddesk-account-restart.service"
    try:
        guest.run("restart", command, sudo=False, timeout=f.READY_SECONDS)
        report["restart_status"] = 0
    except f.CommandFailure as error:
        report["restart_status"] = error.exit_status
        detail = str(error)
        with suppress(OSError):
            with (guest.machine.artifacts / "restart.log").open("rb") as log:
                log.seek(0, os.SEEK_END)
                log.seek(max(0, log.tell() - 4096))
                tail = "\n".join(log.read(4096).decode("utf-8", errors="replace").splitlines()[-20:])
            if tail:
                detail += "\n" + tail
        raise f.Failure(f"Account restart failed with status {error.exit_status}: {detail}") from error
    finally:
        with suppress(f.Failure, subprocess.TimeoutExpired):
            journal = guest.privileged_output(journal_command)
            atomic_file.write_text(guest.machine.artifacts / "restart-journal.txt", journal)


def run(arguments):
    # Imported here so the parser can load the command without a circular import.
    import fresh_install as f

    profile = f.guest_profiles.selected(arguments)
    candidate = commit(f.ROOT, arguments.revision)
    baseline = commit(f.ROOT, arguments.baseline_revision or candidate + "^1")
    artifacts = arguments.artifact_directory
    working = arguments.working_directory
    image = arguments.cache / profile.base_name
    f.require_host(arguments.cache, 1, profile)
    if not image.is_file():
        raise f.Failure("There is no installed base image; run the fresh-install base command first.")
    with f.execution.cache_lock(arguments.cache, "iso-and-key"):
        key = f.ensure_key(arguments.cache)
    overlay = working / "guest.qcow2"
    firmware = guest_harness.create_overlay(f, image, overlay, profile)
    machine = f.Machine(overlay, artifacts, arguments.memory_mib, arguments.cpus, arguments.display, firmware=firmware)
    guest = f.Guest(machine, key)
    report = {"revision": candidate, "baseline_revision": baseline,
              "baseline_reason": arguments.baseline_reason or (
                  "The explicitly requested baseline commit was used." if arguments.baseline_revision else
                  "The candidate's first-parent predecessor was used because no baseline run was selected."),
              "steps": [], "root_work_due": None, "root_work_status": None, "update_route": None,
              "root_update_status": None, "restart_status": None, "before_session": None, "after_session": None}
    verdict = "failed"

    def step(name, component, action):
        record = {"name": name, "component": component, "outcome": "failed"}
        report["steps"].append(record)
        f.log("Step: " + name)
        began = time.monotonic()
        try:
            result = action()
            record["outcome"] = "passed"
            return result
        finally:
            record["seconds"] = round(time.monotonic() - began)

    try:
        machine.start()
        step("boot", "vm_harness", lambda: (guest.wait_for_ssh(f.BOOT_SECONDS), guest.wait_for_desktop(f.BOOT_SECONDS)))
        machine.screenshot("before")
        f.prepare_stock(guest, lambda name, action: step(name, "vm_harness", action),
                        lambda label: f.reboot_guest(guest, label), profile)
        step("checkout baseline", "vm_harness", lambda: transfer_checkout(f, guest, baseline, candidate))
        step("install baseline dependencies", "install_uninstall", lambda: f.install_dependencies(guest, profile))
        if f.dependencies_request_reboot(artifacts / "install-host-dependencies.log"):
            step("reboot after dependencies", "install_uninstall", lambda: f.reboot_guest(guest, "dependencies-reboot"))
        step("install baseline", "install_uninstall", lambda: guest.run("baseline-launch", profile.launch_command.format(launch="run-fast"), sudo=True))
        step("baseline ready", "privileged_controller", lambda: f.seeddesk_ready_on_vt9(guest))
        report["before_session"] = step("baseline identity", "privileged_controller", lambda: identity(f, guest, baseline, "baseline-identity"))
        settings = step("change Settings", "app:settings", lambda: seed_settings(f, guest))
        note = step("create Notepad text", "app:notepad", lambda: seed_note(f, guest))
        chat = step("create Mutator message", "mutator", lambda: seed_chat(f, guest))
        report["state"] = {"settings": settings, "note": note, "chat": chat}
        step("checkout candidate", "vm_harness", lambda: guest.run("checkout-candidate", f"cd SeedDesk && git reset --hard {candidate} && test $(git rev-parse HEAD) = {candidate}"))
        step("build candidate", "install_uninstall", lambda: guest.run("candidate-build", "cd SeedDesk && make build"))
        apply_update(f, guest, profile, report, candidate, step)
        step("candidate ready", "privileged_controller", lambda: f.seeddesk_ready_on_vt9(guest))
        report["after_session"] = step("candidate identity", "privileged_controller", lambda: identity(f, guest, candidate, "candidate-identity"))
        def survived():
            if report["before_session"] == report["after_session"]:
                raise f.Failure("Restart left the baseline session running.")
            verify_state(f, guest, settings, note, chat)
        step("state survived", "install_uninstall", survived)
        verdict = "passed"
    except f.Failure as error:
        report["error"] = str(error)
        machine.screenshot("failure")
        f.capture_desktop_failure(guest)
    finally:
        machine.stop()
        report.update(commands=guest.command_results)
        previous = json.loads((artifacts / "summary.json").read_text())
        previous.update(report)
        atomic_file.write_text(artifacts / "summary.json", json.dumps(previous, indent=2) + "\n")
        arguments.measurement_verdict = verdict
    return 0 if verdict == "passed" else 1
