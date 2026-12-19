"""Manual native package scenarios using the shared fresh-install guest.

These run no desktop or VM acceptance case and create no acceptance proof.
"""

import json
from pathlib import Path
import shlex

import atomic_file
import guest_harness

DIRECTORY = "/var/tmp/seeddesk-package-scenarios"
HELPER = DIRECTORY + "/package_guest.py"


def command(action, *, required_proxy=False):
    return ("cd SeedDesk && python3 -B " + HELPER + " --root \"$PWD\" "
            + ("--required-proxy " if required_proxy else "") + action)


def prepare(f, guest, arguments):
    guest_harness.upload_guest_helper(
        guest, Path(__file__).with_name("package_guest.py"), HELPER, "package-helper", create_directory=True)
    guest.run("package-fixtures", command("prepare", required_proxy=arguments.required_proxy), sudo=True)
    if arguments.required_proxy:
        def ready():
            try:
                guest.output("python3 -c 'import socket; socket.create_connection((\"127.0.0.1\",18081),timeout=1).close()'")
                return None
            except f.Failure:
                return "The required diagnostic proxy is not listening."
        f.wait_until(guest.machine, "Required proxy did not start", ready, f.ACTION_SECONDS, "proxy-not-ready")


def answered(f, guest, name, action, *, confirmations=()):
    marker = "SeedDesk package diagnostic sudo password: "
    guest.answer(name, "sudo -kS -p " + shlex.quote(marker) + " sh -c " + shlex.quote(command(action)),
                 [(marker.encode(), f.PASSWORD.encode() + b"\n")], confirmations=confirmations)


def unexpected(f, guest):
    name = "package-unexpected-conflict"
    try:
        answered(f, guest, name, "conflict")
    except f.Failure as error:
        if "unexpected question" not in str(error):
            raise
        receipt = guest.command_results[-1]
        answers = receipt.get("answers")
        if answers is None or len(answers) != 1 or "sudo password:" not in answers[0]["prompt"]:
            raise f.Failure("The unexpected native prompt consumed an answer, or answer evidence is absent.") from error
        atomic_file.write_text(guest.machine.artifacts / "package-conflict-refusal.json",
                               json.dumps({"refusal": str(error), "answers": answers}, indent=2) + "\n")
    else:
        raise f.Failure("The native conflict unexpectedly completed.")


def lock_absent(f, guest):
    def observe():
        return None if guest.output("if test -e /var/lib/pacman/db.lck; then echo locked; else echo clear; fi").strip() == "clear" else "pacman still holds db.lck"
    f.wait_until(guest.machine, "Native transaction did not release db.lck", observe, f.ACTION_SECONDS, "package-lock-stale")


def completed(f, guest):
    answered(f, guest, "package-completed-question", "completed",
             confirmations=((b":: Proceed with installation? [Y/n]", b"y\n", 1),))
    answers = guest.command_results[-1].get("answers")
    if answers is None or len(answers) != 1 or "sudo password:" not in answers[0]["prompt"]:
        raise f.Failure("Completed question-like output consumed a reply, or reply evidence is absent.")


def cancelled(f, guest):
    try:
        answered(f, guest, "package-cancel", "cancel",
                 confirmations=((b":: Proceed with installation? [Y/n]", b"\x03", 1),))
    except f.CommandFailure as error:
        answers = guest.command_results[-1].get("answers", [])
        if len(answers) != 2 or answers[1] != {"prompt": ":: Proceed with installation? [Y/n]", "bytes": 1}:
            raise f.Failure("Cancellation never reached the native transaction confirmation.") from error
    else:
        raise f.Failure("The interrupted native transaction returned success.")


def run(f, guest, step):
    step("native package metadata and integrity", lambda: guest.run("package-metadata", command("metadata"), sudo=True))
    step("unexpected native conflict receives no answer", lambda: unexpected(f, guest))
    step("native conflict releases its lock", lambda: lock_absent(f, guest))
    step("native conflict preserves package reasons", lambda: guest.run("package-verify-conflict", command("verify-conflict"), sudo=True))
    step("completed native question output receives no answer", lambda: completed(f, guest))
    step("cancel the native transaction at its confirmation", lambda: cancelled(f, guest))
    step("cancelled native transaction releases its lock", lambda: lock_absent(f, guest))
    step("cancelled transaction restores reasons", lambda: guest.run("package-verify-cancel", command("verify-cancel"), sudo=True))
    step("native holds and ignored packages refuse safely", lambda: guest.run("package-refusals", command("refusals"), sudo=True))
    step("complete native upgrade after refusals", lambda: answered(f, guest, "package-recovery-upgrade", "upgrade",
         confirmations=((b":: Proceed with installation? [Y/n]", b"y\n", 1),)))
    step("remove native claims", lambda: guest.run("package-remove-claims", "pacman --color never -R --noconfirm -- seeddesk-host-development seeddesk-host-install", sudo=True))
    step("native removal deletes private and preserves shared directories", lambda: guest.run("package-verify-removed", command("removed"), sudo=True))


def finish(f, guest, *, required_proxy=False):
    try:
        guest.run("package-fixture-cleanup", command("cleanup"), sudo=True)
    finally:
        data = guest.privileged_output("python3 -c " + shlex.quote(
            "import json; from pathlib import Path; p=Path(" + repr(DIRECTORY) + "); "
            "print(json.dumps({x.name:x.read_text() for x in p.iterdir() if x.suffix in ('.json','.log') and x.is_file()}))"))
        parsed = json.loads(data)
        atomic_file.write_text(guest.machine.artifacts / "package-evidence.json", json.dumps(parsed, indent=2) + "\n")
        if required_proxy:
            connections = [json.loads(line) for line in parsed.get("proxy.log", "").splitlines() if line.startswith("{")]
            boot = guest.output("cat /proc/sys/kernel/random/boot_id").strip()
            if not any(row.get("connect") == "archive.archlinux.org" and row.get("boot_id") == boot for row in connections):
                raise f.Failure("Required proxy mode retained no actual mirror CONNECT request from this boot.")
