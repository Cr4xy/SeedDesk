import json
from pathlib import Path
import shlex

import atomic_file
import guest_harness

DIRECTORY = "/var/tmp/seeddesk-recovery-scenarios"
HELPER = DIRECTORY + "/recovery_guest.py"


def command(action):
    return 'cd SeedDesk && python3 -B ' + HELPER + ' --root "$PWD" ' + action


def prepare(f, guest):
    guest_harness.upload_guest_helper(
        guest, Path(__file__).with_name("recovery_guest.py"), HELPER, "recovery-helper", create_directory=True)
    guest.run("recovery-other-package-manager", "pacman --color never -Syu --needed --noconfirm dpkg", sudo=True)
    guest.run("recovery-prepare", command("prepare"), sudo=True)


def observation(f, guest, name):
    raw = f.observe_desktop(guest)
    atomic_file.write_text(guest.machine.artifacts / (name + ".json"), raw)
    data = json.loads(raw)
    if not data.get("session_id") or not data.get("broker_build_id") or not data.get("desktop_build_id"):
        raise f.Failure("Recovery observation has no complete broker and desktop identity.")
    return data


def same_identity(f, before, after, *, replaced):
    if any(after.get(key) != before.get(key) for key in ("broker_build_id", "desktop_build_id")):
        raise f.Failure("Recovery started an unexpected build.")
    if (after["session_id"] != before["session_id"]) != replaced:
        raise f.Failure("Recovery did not preserve or replace the broker as requested.")


def account_command(f, guest):
    installed = f.installed_probe_controller(guest)
    if installed is None or not installed["account_controller"]:
        raise f.Failure("Installed recovery requires the account launch capability.")
    project = "/home/" + f.ACCOUNT + "/SeedDesk"
    head = guest.output("cd SeedDesk && git rev-parse HEAD").strip()
    return shlex.join([installed["path"], "account-restart", "--project-root", project, "--expected-head", head])


def restart(f, guest, name, *, refused=False, detail=None):
    before = observation(f, guest, name + "-before")
    f.seeddesk_journal(guest)
    source = json.loads((guest.machine.artifacts / "broker-event-source.json").read_text()).get("source")
    try:
        # This is exactly the command constructed by Mutator's account Restart
        # button. It has no sudo/password or root restart-worker invocation.
        guest.run(name, account_command(f, guest), timeout=f.READY_SECONDS)
    except f.CommandFailure:
        if source:
            from inspect_guest import capture
            capture(f, guest, source, name)
        if not refused:
            raise
        raw = (guest.machine.artifacts / (name + ".log")).read_text()
        if detail is not None and detail not in raw:
            raise f.Failure("The requested refusal did not name its cause.")
    else:
        if refused:
            raise f.Failure("The damaged candidate or due root work was accepted.")
    f.wait_until(guest.machine, "Recovery left no ready installed desktop",
                 lambda: f.seeddesk_readiness(guest, None), f.READY_SECONDS, name + "-not-ready")
    after = observation(f, guest, name + "-after")
    same_identity(f, before, after, replaced=not refused)
    f.require_drawn(guest.machine, name + "-ready", "the recovery broker is ready")


def lock(f, guest):
    guest.machine.send_keys(["meta_l", "l"])
    f.wait_until(guest.machine, "Recovery lock did not appear",
                 lambda: None if (f.seeddesk_login(guest) or {}).get("LockedHint") == "yes" else "login is not locked",
                 f.ACTION_SECONDS, "recovery-not-locked")


def wake_key_pair(before, after):
    """Two new key receipts in this broker/device lifetime, never old input."""
    if any(not before.get(key) or after.get(key) != before[key]
           for key in ("session_id", "broker_build_id", "desktop_build_id")):
        return []
    previous, current = before.get("input") or {}, after.get("input") or {}
    watermark = previous.get("settled") or {}
    epoch, serial = previous.get("source_epoch"), watermark.get("serial")
    if (previous.get("ordered") is not True or current.get("ordered") is not True
            or not isinstance(epoch, int) or not isinstance(serial, int)
            or watermark.get("source_epoch") != epoch or current.get("source_epoch") != epoch):
        return []
    keys = [entry for entry in current.get("events", [])
            if entry.get("event", {}).get("kind") == "key"
            and entry["event"].get("source_epoch") == epoch
            and isinstance(entry["event"].get("serial"), int)
            and entry["event"]["serial"] > serial][-2:]
    if (len(keys) != 2 or keys[0]["event"].get("device_incarnation") is None
            or keys[0]["event"].get("device_incarnation") != keys[1]["event"].get("device_incarnation")
            or not isinstance(keys[0]["event"].get("device_serial"), int)
            or keys[1]["event"].get("device_serial") != keys[0]["event"]["device_serial"] + 1):
        return []
    return keys


def unlock(f, guest):
    pending = {}
    def awake():
        if "before" not in pending:
            pending["before"] = observation(f, guest, "recovery-wake-before")
            # Wake input is intentionally consumed, including events arriving
            # in its quarantine. Probe with a harmless modifier, not a secret.
            guest.machine.send_keys(["shift"])
        after = observation(f, guest, "recovery-wake-after")
        keys = wake_key_pair(pending["before"], after)
        if len(keys) == 2 and all(entry.get("broker_routed") is True
                                  and entry.get("generation") == "applied" for entry in keys):
            guest.machine.screenshot("recovery-wake")
            if guest.machine.screen_state is not None and guest.machine.screen_state.drawn:
                return None
            return "the woken lock screen is not drawn"
        if len(keys) == 2 and all(entry.get("generation") in ("applied", "not_required", "failed")
                                  for entry in keys):
            pending.clear()  # Only completed harmless probes may be repeated.
        return "the wake key pair has not reached the generation"
    f.wait_until(guest.machine, "Recovery lock screen did not accept input", awake,
                 f.ACTION_SECONDS, "recovery-wake-not-ready")
    guest.machine.send_keys(*f.desktop_checks.key_chords(f.PASSWORD), ["ret"])
    f.wait_until(guest.machine, "Recovery password did not unlock",
                 lambda: None if (f.seeddesk_login(guest) or {}).get("LockedHint") == "no" else "login is still locked",
                 f.ACTION_SECONDS, "recovery-not-unlocked")
    f.require_drawn(guest.machine, "recovery-unlocked", "the recovery password unlocked")


def locked_restart(f, guest):
    lock(f, guest)
    restart(f, guest, "recovery-locked-restart")
    if (f.seeddesk_login(guest) or {}).get("LockedHint") != "yes":
        raise f.Failure("Account Restart lost the locked state.")
    unlock(f, guest)


def refused(f, guest, name, program, detail, *, sudo=False):
    try:
        guest.run(name, program, sudo=sudo, timeout=f.READY_SECONDS)
    except f.CommandFailure:
        raw = (guest.machine.artifacts / (name + ".log")).read_text()
        if detail not in raw:
            raise f.Failure("Recovery refusal has no expected diagnostic: " + detail)
    else:
        raise f.Failure("Recovery operation unexpectedly accepted unavailable inputs.")


def damaged_restart(f, guest):
    guest.run("recovery-candidate-damage", command("candidate-damage"), sudo=True)
    try:
        restart(f, guest, "recovery-candidate-refusal", refused=True)
    finally:
        guest.run("recovery-candidate-restore", command("candidate-restore"), sudo=True)


def root_due(f, guest):
    guest.run("recovery-policy-stale", command("policy-stale"), sudo=True)
    restart(f, guest, "recovery-root-work-refusal", refused=True)
    guest.run("recovery-policy-refresh", "cd SeedDesk && make run-fast", sudo=True, timeout=f.READY_SECONDS)
    guest.run("recovery-policy-restored", command("policy-restored"), sudo=True)


def unknown_checks(f, guest):
    refused(f, guest, "recovery-unknown-installer", "cd SeedDesk && ./scripts/install-host-dependencies.sh", "host distribution", sudo=True)
    refused(f, guest, "recovery-unknown-gate", command("unknown-gate"), "host distribution")
    controller = f.installed_probe_controller(guest)
    refused(f, guest, "recovery-unknown-preflight",
            shlex.join([controller["path"], "preflight", "run-fast", "--project-root", "/home/" + f.ACCOUNT + "/SeedDesk"]),
            "Keeping the validated installed private policy")
    guest.run("recovery-policy-unknown", command("policy-unknown"), sudo=True)


def uninstall(f, guest):
    controller = f.installed_root_controller(guest)
    guest.run("recovery-stop", controller + " stop", sudo=True)
    guest.run("recovery-other-inventory-unusable", command("other-manager"), sudo=True)
    guest.run("recovery-all-inventories-unavailable", command("inventories-unavailable"), sudo=True)
    try:
        try:
            guest.run("recovery-uninstall-discovery-refusal", controller + " uninstall --dry-run", sudo=True)
        except f.CommandFailure:
            text = (guest.machine.artifacts / "recovery-uninstall-discovery-refusal.log").read_text()
            if "--keep-packages" not in text or "could not locate its claims safely" not in text:
                raise f.Failure("Uninstall refusal did not explain package retention.")
        else:
            raise f.Failure("Uninstall accepted unavailable package inventories.")
    finally:
        guest.run("recovery-native-inventory-restore", command("config-restore"), sudo=True)
    guest.run("recovery-uninstall-plan", controller + " uninstall --dry-run", sudo=True)
    plan = (guest.machine.artifacts / "recovery-uninstall-plan.log").read_text()
    if "seeddesk-host-install" not in plan or "pacman" not in plan:
        raise f.Failure("Uninstall did not locate the native claim despite the other failed inventory.")
    guest.run("recovery-uninstall", controller + " uninstall --purge --yes", sudo=True)
    names = guest.output("pacman --color never -Qq").splitlines()
    if any(name.startswith("seeddesk-host-") for name in names):
        raise f.Failure("The installed unknown-identity uninstaller left SeedDesk claims.")


def run(f, guest, step, profile):
    step("account Restart without authorization", lambda: restart(f, guest, "recovery-account-restart"))
    step("account Restart preserves lock and password recovery", lambda: locked_restart(f, guest))
    step("account Restart refuses an invalid kept candidate", lambda: damaged_restart(f, guest))
    step("root work blocks Restart and explicit setup refreshes policy", lambda: root_due(f, guest))
    step("set an unrecognised installed distribution identity", lambda: guest.run("recovery-unknown-identity", command("unknown"), sudo=True))
    step("unknown identity refuses installation and gate but retains PAM", lambda: unknown_checks(f, guest))
    step("password login with an unrecognised identity", lambda: f.log_in_at_login_screen(guest, profile))
    step("password unlock with an unrecognised identity", lambda: f.lock_and_unlock(guest))
    step("account Restart with an unrecognised identity", lambda: restart(f, guest, "recovery-unknown-restart"))
    step("restore matched identity", lambda: guest.run("recovery-matched-identity", command("identity-restore"), sudo=True))
    step("matched identity refreshes its private PAM policy", lambda: root_due(f, guest))
    step("unrecognised identity before uninstall", lambda: guest.run("recovery-uninstall-identity", command("unknown"), sudo=True))
    step("uninstall discovers claims despite another broken manager", lambda: uninstall(f, guest))


def finish(f, guest):
    try:
        guest.run("recovery-cleanup", command("cleanup"), sudo=True)
    finally:
        raw = guest.privileged_output("python3 -c " + shlex.quote(
            f"import json; from pathlib import Path; p=Path({DIRECTORY!r}); "
            "print(json.dumps({x.name:x.read_text() for x in p.iterdir() if x.suffix == '.json' and x.is_file()}))"))
        atomic_file.write_text(guest.machine.artifacts / "recovery-evidence.json", json.dumps(json.loads(raw), indent=2) + "\n")
