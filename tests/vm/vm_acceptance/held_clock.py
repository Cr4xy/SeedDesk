"""
Root test clock in /run/seeddesk-test-clock/clock (cleared each boot), honored only with
provisioning.DirectBoot's KERNEL_WORD.
Holding a name freezes SeedDesk's timeout on starved guests so caller deadlines govern hangs
instead; held waits log start/end in the journal.
"""
from __future__ import annotations

import json
import re
import shlex
from contextlib import contextmanager

from .configuration import SYSTEM_CLOCK, Clock
from .operation import suspend_operation

KERNEL_WORD = "seeddesk.test_clock=allowed"
CLOCK_DIRECTORY = "/run/seeddesk-test-clock"
CLOCK_FILE = CLOCK_DIRECTORY + "/clock"
#: What a stage's login holds: the account supervisor's readiness and
#: watchdog limits, and every named wait of the root spawner's login.
LOGIN_HOLDS = ("account_broker.supervision", "login.*")
CONTROLLER = "/opt/seeddesk/seeddeskctl"

_NAME = re.compile(r"[a-z0-9._-]+|[a-z0-9._-]*\.\*")
_HELD_WAIT = re.compile(r"seeddesk: test clock: held wait (\S+) (\d+\.\d+) (started|ended)$")


def rules(holds, advances) -> str:
    lines = []
    for name in holds:
        if not _NAME.fullmatch(name):
            raise ValueError(f"not a test clock name: {name!r}")
        lines.append(f"hold {name}")
    for name, milliseconds in advances.items():
        if not _NAME.fullmatch(name) or not isinstance(milliseconds, int) or milliseconds < 0:
            raise ValueError(f"not a test clock move: {name!r} {milliseconds!r}")
        lines.append(f"advance {name} {milliseconds}")
    return "".join(line + "\n" for line in lines)


#: The VM cases that log in on SeedDesk's real limits, by case, with why. Every other VM login
#: holds `LOGIN_HOLDS`: the guest's account helper switches the clock on before its `launch`.
REAL_LIMIT_CASES = {
    "display-manager-account": (
        "its LightDM greeter login proves the display-manager route's own limits (login bounds' "
        "free-time waits), which a held clock would stand still"
    ),
}

#: Root guest helper switch before VM login: requires clock on with login holds if booted with
#: KERNEL_WORD (leaves interactive labs without it alone).
#: Duplicates module constants for remote execution; test_held_clock asserts parity.
GUEST_SOURCE = r'''
KERNEL_WORD = 'seeddesk.test_clock=allowed'
CLOCK_DIRECTORY = '/run/seeddesk-test-clock'
CONTROLLER = '/opt/seeddesk/seeddeskctl'
RULES = 'hold account_broker.supervision\nhold login.*\n'
ANSWER = ('Test clock on: SeedDesk will not end a login or desktop that hangs. '
          'Held: account_broker.supervision, login.*.')


def switch_test_clock(command_line='/proc/cmdline', directory=CLOCK_DIRECTORY,
                      controller=CONTROLLER):
    import time
    started = time.monotonic()
    directory = Path(directory)
    if KERNEL_WORD not in Path(command_line).read_text().split():
        print('test clock off: this guest booted without its kernel word', file=sys.stderr)
        return
    directory.mkdir(mode=0o755, exist_ok=True)
    os.chmod(directory, 0o755)
    clock = directory / 'clock'
    try:
        current = clock.read_text()
    except (FileNotFoundError, UnicodeDecodeError):
        current = None
    if current != RULES:
        staged = directory / '.clock.new'
        descriptor = os.open(staged, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o644)
        with os.fdopen(descriptor, 'w') as stream:
            os.fchmod(stream.fileno(), 0o644)
            stream.write(RULES)
        staged.replace(clock)
    written = time.monotonic()
    answer = subprocess.run([controller, 'test-clock'], capture_output=True, text=True,
                            cwd='/', env={'PATH': '/usr/bin:/bin'}).stdout.strip()
    answered = time.monotonic()
    if answer != ANSWER:
        raise RuntimeError('this login would run on its real limits: root wrote the test clock, '
                           'but SeedDesk answers: ' + (answer or 'nothing'))
    print(answer, file=sys.stderr)
    # Measurement only: what the clock adds to this login.
    print('test clock helper seconds: write %.3f, answer %.3f' % (written - started, answered - written),
          file=sys.stderr)
'''


def real_limits(guest, case: str) -> None:
    """Switch the clock off before the login of `case`, one of `REAL_LIMIT_CASES`, from that
    case alone."""
    from .causal_trace import active_identity

    if case not in REAL_LIMIT_CASES:
        raise ValueError(f"{case} is not a case that logs in on real limits; name it in REAL_LIMIT_CASES with why")
    running = active_identity().case_id.split(".", 1)[-1]
    if running != case:
        raise ValueError(f"only the case {case} logs in on real limits, and this is {running}")
    guest.ssh(f"sudo rm -f {CLOCK_FILE}")


def write_command(text: str) -> str:
    """Atomically replaces CLOCK_FILE via rename with root ownership and explicit 0755/0644 modes
    applied after mkdir so caller umask cannot restrict access.
    """
    staged = CLOCK_DIRECTORY + "/.clock.new"
    return ("set -eu; "
            f"sudo mkdir -p {CLOCK_DIRECTORY}; sudo chown root:root {CLOCK_DIRECTORY}; "
            f"sudo chmod 0755 {CLOCK_DIRECTORY}; "
            f"printf %s {shlex.quote(text)} | sudo tee {staged} > /dev/null; "
            f"sudo chown root:root {staged}; sudo chmod 0644 {staged}; "
            f"sudo mv -f {staged} {CLOCK_FILE}")


def held_waits_in(lines) -> list[str]:
    """The held waits the journal lines show started and never ended, in the order they started."""
    open_waits = {}
    for line in lines:
        match = _HELD_WAIT.search(line.rstrip("\n"))
        if match is None:
            continue
        name, number, edge = match.groups()
        if edge == "started":
            open_waits[number] = name
        else:
            open_waits.pop(number, None)
    return list(open_waits.values())


class TestClock:

    __test__ = False

    def __init__(self, guest, *, controller: str = CONTROLLER, clock: Clock = SYSTEM_CLOCK):
        self.guest = guest
        self.controller = controller
        #: The clock the steps below are measured on: the caller's, so a test's manual clock is read, never the real one.
        self.clock = clock
        self.holds: tuple[str, ...] = ()
        self.advances: dict[str, int] = {}
        #: What each of the clock's own steps cost on the host, in order: the
        #: standing record of what the clock adds to a login and a case.
        self.steps: list[dict[str, object]] = []

    @contextmanager
    def _timed(self, step: str):
        # Measurement only: the seconds are recorded, and decide nothing.
        started = self.clock.monotonic()
        try:
            yield
        finally:
            self.steps.append({"step": step, "seconds": round(self.clock.monotonic() - started, 3)})

    def _write(self) -> None:
        self.guest.ssh(write_command(rules(self.holds, self.advances)))

    def enable(self, holds=LOGIN_HOLDS) -> str:
        """Holds holds after verifying KERNEL_WORD in /proc/cmdline and confirming via seeddeskctl
        test-clock so a login never silently runs on real limits.
        """
        with self._timed("enable"):
            command_line = self.guest.ssh("cat /proc/cmdline").stdout.split()
            if KERNEL_WORD not in command_line:
                raise RuntimeError(f"the guest booted without the test clock's kernel word {KERNEL_WORD}; "
                                   "boot it through provisioning.DirectBoot")
            self.holds, self.advances = tuple(holds), {}
            self._write()
        state = self.state()
        if not state.startswith("Test clock on"):
            raise RuntimeError(f"the test clock is not on after root wrote {CLOCK_FILE}: {state}")
        return state

    def state(self) -> str:
        with self._timed("on answer"):
            return self.guest.ssh(shlex.quote(self.controller) + " test-clock").stdout.strip()

    def advance(self, name: str, seconds: float) -> None:
        if not any(_matches(hold, name) for hold in self.holds):
            raise ValueError(f"{name} is not held, so moving it moves nothing")
        self.advances[name] = self.advances.get(name, 0) + round(seconds * 1000)
        with self._timed("advance"):
            self._write()

    def disable(self) -> None:
        """Root deletes the file: every held clock resumes from where it stood."""
        with self._timed("disable"):
            self.guest.ssh(f"sudo rm -f {CLOCK_FILE}")
        self.holds, self.advances = (), {}

    def journal_cursor(self) -> str | None:
        with self._timed("journal_cursor"):
            lines = self.guest.ssh("sudo journalctl -b -n 1 --no-pager -o cat --show-cursor | tail -n 1").stdout.splitlines()
        return lines[-1].removeprefix("-- cursor: ") if lines and lines[-1].startswith("-- cursor: ") else None

    def await_journal(self, pattern: str, *, after: str | None) -> str:
        """Blocks on journalctl --follow without cadence polling for the first line after cursor
        matching pattern; bounded by the caller's operation deadline.
        """
        program = ("import re, subprocess, sys\n"
                   "command = ['journalctl', '-b', '--no-pager', '-o', 'cat', '--follow']"
                   + (f" + ['--after-cursor', {after!r}]" if after else "") + "\n"
                   "follower = subprocess.Popen(command, stdout=subprocess.PIPE, text=True)\n"
                   f"pattern = re.compile({pattern!r})\n"
                   "for line in follower.stdout:\n"
                   "    if pattern.search(line):\n"
                   "        print(line.rstrip())\n"
                   "        break\n"
                   "follower.kill()\n"
                   "follower.wait()\n")
        with self._timed("await_journal"):
            return self.guest.ssh("sudo python3 -c " + shlex.quote(program)).stdout.strip()

    def held_waits(self) -> list[str]:
        """Returns unended held waits from this boot's journal; uses suspend_operation() because it
        collects failure evidence after the caller's deadline expired, bounded by guest command's
        stall bound.
        """
        with suspend_operation():
            result = self.guest.ssh("sudo journalctl -b --no-pager -o cat | grep -F "
                                    + shlex.quote("test clock: held wait"), check=False)
        return held_waits_in(result.stdout.splitlines())

    def record(self) -> str:
        return json.dumps({"holds": list(self.holds), "advances_ms": self.advances, "steps": self.steps})


def _matches(hold: str, name: str) -> bool:
    if hold.endswith("*"):
        stem = hold[:-1]
        return name.startswith(stem) if not name.endswith("*") else name[:-1].startswith(stem)
    return hold == name


ANSWER = ("Test clock on: SeedDesk will not end a login or desktop that hangs. "
          "Held: account_broker.supervision, login.*.")
