"""Hold a stock guest's own scheduled jobs while SeedDesk is measured, and prove the holds.

Runs as root in the disposable guest, from standard input: `python3 -B - apply|verify PLAN`. The plan is the
profile's `StockHolds` as JSON (guest_profiles.py), which names every job with its reason.
"""

import json
import pwd
import subprocess
import sys

ACCOUNT = "seedtest"


def account_command(argv):
    runtime = f"/run/user/{pwd.getpwnam(ACCOUNT).pw_uid}"
    return ["runuser", "--user", ACCOUNT, "--", "env", "XDG_RUNTIME_DIR=" + runtime,
            "DBUS_SESSION_BUS_ADDRESS=unix:path=" + runtime + "/bus", "HOME=/home/" + ACCOUNT, *argv]


def execute(argv, *, account=False):
    return subprocess.run(account_command(argv) if account else argv, capture_output=True, text=True,
                          stdin=subprocess.DEVNULL, timeout=600)


def require(argv, *, account=False, run=execute):
    result = run(argv, account=account)
    if result.returncode != 0:
        raise RuntimeError(f"{' '.join(argv)} failed with status {result.returncode}: {(result.stderr or result.stdout).strip()}")
    return result.stdout


def unit_command(hold, *words):
    return ["systemctl", *(["--global"] if hold["manager"] == "user" else []), *words, hold["name"]]


def apply(plan, *, run=execute):
    for hold in plan["held"]:
        if hold["manager"] == "setting":
            require(hold["apply"], account=hold["account"], run=run)
            continue
        # A name the stock system no longer ships means the profile's list is out of date.
        state = run(unit_command(hold, "is-enabled")).stdout.strip()
        if state in ("", "not-found"):
            raise RuntimeError(f"the stock system has no {hold['manager']} unit {hold['name']}; correct the profile's list")
        require(unit_command(hold, "mask"), run=run)


def active_timers(*, run=execute):
    listing = ["list-units", "--type=timer", "--state=active", "--plain", "--no-legend", "--no-pager", "--full"]
    return {manager: sorted(line.split()[0] for line in require(
                ["systemctl", *(["--user"] if manager == "user" else []), *listing], account=manager == "user", run=run).splitlines() if line.strip())
            for manager in ("system", "user")}


def verify(plan, *, run=execute):
    problems = []
    for hold in plan["held"]:
        if hold["manager"] == "setting":
            result = run(hold["check"], account=hold["account"])
            if result.returncode != 0 or result.stdout.strip() in hold["refused"]:
                problems.append(f"the setting {hold['name']} is not in effect: {(result.stdout + result.stderr).strip()!r}")
        else:
            state = run(unit_command(hold, "is-enabled")).stdout.strip()
            if state != "masked":
                problems.append(f"{hold['manager']} unit {hold['name']} is {state or 'unknown'}")
    active = active_timers(run=run)
    for manager, names in active.items():
        known = {job["name"] for job in plan["left_alone"] if job["manager"] == manager}
        problems.extend(f"the {manager} timer {name} is active, but the profile neither holds it nor says why it may run"
                        for name in names if name not in known)
    if problems:
        raise RuntimeError("The stock system does not stand still: " + "; ".join(problems))
    return active


if __name__ == "__main__":
    action, document = sys.argv[1], json.loads(sys.argv[2])
    if action == "apply":
        apply(document)
    elif action == "verify":
        print(json.dumps({"active_timers": verify(document)}))
    else:
        raise SystemExit("unknown action: " + action)
