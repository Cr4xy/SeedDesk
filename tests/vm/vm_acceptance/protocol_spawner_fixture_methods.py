from __future__ import annotations
import shlex
import time
import uuid
from .core import require
from .operation import event_seconds, operation_scope, suspend_operation
from .margins import MarginKind, bounded_wait
from .visual_constants import ACTION_OUTCOME_TIMEOUT

# A foreign program holding the abstract X0 address, as another desktop of the
# same account would: it records its readiness and whether anything reached it.
FOREIGN_X0_LISTENER = r'''
import os, pathlib, socket, sys, time
pid, ready, accepted = (pathlib.Path(arg) for arg in sys.argv[1:4])
server = socket.socket(socket.AF_UNIX)
server.bind(chr(0) + '/tmp/.X11-unix/X0')
server.listen(1)
staged = pid.with_name(pid.name + '.partial')
staged.write_text(str(os.getpid()))
staged.replace(pid)
ready.touch()
connection, _ = server.accept()
accepted.touch()
time.sleep(60)
'''

class ProtocolSpawnerFixtureBackend:

    def verify_spawner(self, *, deadline):
        from .guest_probe_process import GuestProbeProcess
        from .spawner_launch import SOURCE
        if self._spawn_probe is not None:
            raise RuntimeError("spawner witness was already dispatched")
        with operation_scope(deadline, guest=self._guest) as bound:
            terminal = self.original_terminal(deadline=bound)
            process = terminal.instance.process
            if process is None:
                raise RuntimeError("terminal fixture has no native process")
            session = self.initial_observation()["session_id"]
            self._spawn_probe = GuestProbeProcess(
                self._guest, session, SOURCE,
                (str(bound.remaining*0.8), str(bound.remaining*0.2),
                 str(process.pid), str(process.start_ticks)), lifetime=bound)
            probe = self._spawn_probe
            with process.checked(self._guest):
                probe.start(deadline=bound)
                proof = probe.read(deadline=bound)
            require(isinstance(proof,dict) and proof.get("stage")=="verified"
                    and isinstance(proof.get("credentials"),dict),
                    "the terminal's launch did not keep the login's credentials and"
                    " capabilities in a launch group of its own",
                    "start each launch as the account with the login's groups and bounding set,"
                    " without no-new-privileges, in its own delegated launch group",
                    "cat /proc/$(pgrep -u seedtest -f app-seedterm | head -1)/status;"
                    " cat /proc/$(pgrep -u seedtest -f app-seedterm | head -1)/cgroup")
            probe.acknowledge(deadline=bound)
            require(probe.read(deadline=bound) is None,
                    "the spawner witness did not finish successfully",
                    "retire the exact owned witness", "journalctl -t seeddesk -o cat")
            probe.acknowledge(deadline=bound)
            probe.finish(deadline=bound)
            # Launch metadata alone does not prove `sudo` works in practice: execute `sudo -n`
            # inside the terminal shell so it runs under the broker's launch group, X11 filter, and
            # guest NOPASSWD rules.
            from .terminal import submit_terminal_command
            status = f"/home/seedtest/.seeddesk-launch-sudo-{uuid.uuid4().hex}"
            submit_terminal_command(
                self._guest, f"sudo -n /usr/bin/true; echo $? > {status}.new && mv -- {status}.new {status}",
                status,
                seconds=bound.remaining)
            exit_status = self._guest.ssh(f"head -c 16 -- {status}", check=False).stdout.strip()
            require(exit_status == "0",
                    f"sudo inside the terminal's launch exited with status {exit_status!r}",
                    "keep sudo usable in every launch: no no-new-privileges, the full bounding"
                    " set and a session filter sudo passes",
                    f"cat {status}; sudo -n -l")
            self._guest.ssh(f"rm -f -- {status} {status}.new", check=False)

    def verify_sudo_x11_and_guard(self, *, deadline):
        """
        Verifies a `sudo` root X client inside a launch still hits that launch's Xwayland rather
        than a foreign abstract `X0` listener: `seeddesk-x11-guard` (separate user,
        no-new-privileges, seccomp, memory-read only) blocks abstract `:0` and the dispatcher routes
        to the launch's server.
        Because Xwayland only admits its own user unless `xhost +si:localuser:root` is granted,
        receiving Xwayland's authorization refusal proves routing hit the right server.
        """
        from .journal import journal_events, wait_for_journal
        from .terminal import submit_terminal_command
        guest = self._guest
        nonce = uuid.uuid4().hex
        home = "/home/seedtest"
        ready, accepted = f"{home}/.sudo-x11-{nonce}.ready", f"{home}/.sudo-x11-{nonce}.accepted"
        pid_file, result = f"{home}/.sudo-x11-{nonce}.pid", f"{home}/.sudo-x11-{nonce}.result"
        with operation_scope(deadline, guest=guest) as bound:
            process = self.original_terminal(deadline=bound).instance.process
            if process is None:
                raise RuntimeError("terminal fixture has no native process")
            journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            # journal_events hands every field over as text.
            displays = [event.get("x_display") for event in journal_events(journal, "application_process_started")
                        if event.get("pid") == str(process.pid)]
            require(len(displays) == 1 and str(displays[0]).isdigit(),
                    f"the terminal's launch names no X server: {displays!r}",
                    "give every X-declaring launch its own X server",
                    "journalctl -t seeddesk -o cat | grep application_process_started")
            routed_before = len(journal_events(journal, "x_dispatch_client_routed"))
            try:
                guest.ssh(f"setsid -f python3 -c {shlex.quote(FOREIGN_X0_LISTENER)} {pid_file} {ready} {accepted}"
                          " </dev/null >/dev/null 2>&1")
                with bounded_wait(MarginKind.GUEST_PATH,
                                  event_seconds(ACTION_OUTCOME_TIMEOUT, "the foreign X0 listener's readiness")) as wait:
                    while not wait.expired:
                        if guest.ssh(f"test -e {ready}", check=False).returncode == 0:
                            wait.matched = True
                            break
                        time.sleep(0.1)
                require(guest.ssh(f"test -e {ready}", check=False).returncode == 0,
                        "the foreign abstract X0 listener never became ready",
                        "start a host-namespace abstract X listener before running the sudo client",
                        "ps -U seedtest -o pid,args")
                submit_terminal_command(
                    guest, f"sudo -n env DISPLAY=:0 xprop -root > {result}.new 2>&1; mv {result}.new {result}",
                    result, seconds=bound.remaining)
                answer = guest.ssh(f"head -c 4096 {result}", check=False).stdout
                foreign = guest.ssh(f"test -e {accepted}", check=False).returncode == 0
                # The broker records the handoff before the server answers, so
                # it is due by now; the wait only covers the journal's own lag.
                def routed_since(log):
                    return [event.get("display_number") for event in
                            journal_events(log, "x_dispatch_client_routed")][routed_before:]
                journal, _ = wait_for_journal(guest, journal, lambda log: displays[0] in routed_since(log), 5.0)
                routed = routed_since(journal)
                require("authoriz" in answer.lower() and displays[0] in routed and not foreign,
                        f"a sudo'd client naming :0 was answered {answer!r} after routing to {routed!r};"
                        f" the foreign X0 accepted it: {foreign}",
                        "keep the session's X11 filter on root descendants of a launch and route their"
                        " :0 to the launch's own server",
                        "journalctl -t seeddesk -o cat | grep -e application_x11_abstract_fallback"
                        " -e x_dispatch_client_routed")
            finally:
                # Cleanup, outside the operation a missed wait above may have spent.
                with suspend_operation():
                    guest.ssh(f"if test -s {pid_file}; then kill $(cat {pid_file}) 2>/dev/null || true; fi; "
                              f"rm -f {pid_file} {ready} {accepted} {result} {result}.new", check=False)
            guards = guest.ssh("pgrep -u seeddesk-x11-guard", check=False).stdout.split()
            account = guest.ssh("id -u seeddesk-x11-guard; id -g seeddesk-x11-guard").stdout.split()
            require(len(guards) >= 1 and len(account) == 2,
                    f"no session guard runs as its own system account: {guards!r} {account!r}",
                    "start one session guard per login as seeddesk-x11-guard",
                    "ps -eo pid,user,args | grep -i guard")
            for pid in guards:
                status = dict(line.split(":", 1) for line in guest.ssh(
                    f"sudo cat /proc/{pid}/status").stdout.splitlines() if ":" in line)
                values = {key: status.get(key, "").split() for key in
                          ("Uid", "Gid", "CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb", "NoNewPrivs", "Seccomp")}
                ptrace = "0000000000080000"
                require(values["Uid"] == [account[0]] * 4 and values["Gid"] == [account[1]] * 4
                        and values["CapPrm"] == [ptrace] and values["CapEff"] == [ptrace]
                        and values["CapBnd"] == [ptrace] and values["CapInh"] == ["0000000000000000"]
                        and values["CapAmb"] == ["0000000000000000"] and values["NoNewPrivs"] == ["1"]
                        and values["Seccomp"] == ["2"],
                        f"the session guard {pid} is not confined: {values!r}",
                        "drop the guard to its system account with CAP_SYS_PTRACE alone, no-new-privileges"
                        " and its seccomp filter before it serves",
                        f"sudo cat /proc/{pid}/status")
