from __future__ import annotations

from dataclasses import dataclass
import json
import re
import shlex
import uuid
import atomic_file

from .causal_wait import await_condition
from .application_operations import ProcessIdentity
from .focused_desktop_fixtures import POLKIT_TEST_ACTION
from .interactive import semantic_ui_inventory
from .keyboard import press_key, type_text
from .operation import Deadline, operation_scope, suspend_operation
from .owned_process import OwnedProcessSource, launch_source


_RESET_AUTHENTICATION_TALLY = r'''
import json
from pathlib import Path
import shutil
import subprocess

report = {"account": "seedtest", "policy": {}, "commands": []}
for name in ("/etc/security/faillock.conf", "/etc/pam.d/polkit-1",
             "/usr/lib/pam.d/polkit-1", "/etc/pam.d/system-auth",
             "/usr/lib/pam.d/system-auth"):
    path = Path(name)
    if path.is_file():
        report["policy"][name] = path.read_text()[:32768]
program = shutil.which("faillock")
report["available"] = program is not None
if program is not None:
    for arguments in (("--user", "seedtest"),
                      ("--user", "seedtest", "--reset"),
                      ("--user", "seedtest")):
        result = subprocess.run([program, *arguments], capture_output=True, text=True)
        report["commands"].append({"argv": result.args, "status": result.returncode,
            "stdout": result.stdout[:65536], "stderr": result.stderr[:65536]})
        if result.returncode != 0:
            print(json.dumps(report))
            raise SystemExit(1)
print(json.dumps(report))
'''


def reset_authentication_tally(guest, step):
    """Retire only the fixture account's history between independent checks."""
    # polkit's socket-activated agent helper turns a closed conversation into a
    # PAM conversation failure, which pam_faillock counts. A report upstream
    # would make sense: cancelling twice must not taint the next password test.
    # Upstream 127 closes the socket in polkitagentsession.c::kill_helper;
    # polkitagenthelper-pam.c::conversation_function returns PAM_CONV_ERR on EOF:
    # https://github.com/polkit-org/polkit/tree/127/src/polkitagent
    result = guest.ssh("sudo /usr/bin/python3 -c " + shlex.quote(_RESET_AUTHENTICATION_TALLY),
                       check=False)
    evidence = {"step": step, "status": result.returncode,
                "stdout": result.stdout, "stderr": result.stderr}
    atomic_file.write_text(guest.work / f"polkit-authentication-tally-{step}.json",
                          json.dumps(evidence, indent=2) + "\n", encoding="utf-8")
    if result.returncode != 0:
        raise RuntimeError(f"the fixture account's authentication tally could not be reset before {step}")


@dataclass(frozen=True)
class PolkitPrompt:
    identity: str
    build: str
    request: int
    conversation: int


def polkit_prompt(inventory, terminal, subject, *, require_idle=False):
    """Decode one complete actual modal/field pair; captions confer no authority."""
    if (inventory.get("session_id") != terminal.instance.session
            or inventory.get("sources_complete") is not True
            or type(inventory.get("sources_total")) is not int
            or inventory.get("sources_total") != len(inventory.get("sources", []))):
        raise RuntimeError("the PolicyKit inventory lost its complete original session")
    providers = [source for source in inventory["sources"]
                 if source.get("application_id") == "seeddesk-desktop" and source.get("window") is None]
    if len(providers) != 1:
        raise RuntimeError("the PolicyKit inventory has no unique desktop provider")
    source = providers[0]
    nodes = source.get("nodes")
    if (source.get("status") != "complete" or source.get("nodes_complete") is not True
            or type(nodes) is not list or type(source.get("nodes_total")) is not int
            or source.get("nodes_total") != len(nodes)
            or not isinstance(source.get("build_id"), str) or not source["build_id"]):
        raise RuntimeError("the PolicyKit provider did not return its complete current controls")
    modals = []
    for index, node in enumerate(nodes):
        scope = node.get("value")
        if not isinstance(scope, dict) or scope.get("kind") != "scope":
            continue
        modal = scope.get("modal")
        if isinstance(modal, dict) and str(modal.get("identity", "")).startswith("polkit:"):
            if scope.get("complete") is not True or node.get("parent") is not None or node.get("role") != "output":
                raise RuntimeError("the PolicyKit question has no complete modal owner")
            modals.append((index, modal["identity"]))
    if not modals:
        if require_idle:
            roots = [node for node in nodes if node.get("role") == "output"
                     and node.get("parent") is None]
            if not roots or any(
                    not isinstance(node.get("value"), dict)
                    or node["value"].get("kind") != "scope"
                    or node["value"].get("complete") is not True
                    or node["value"].get("modal") is not None for node in roots):
                raise RuntimeError("the desktop has not proved the preceding modal retired")
        return None
    if len(modals) != 1:
        raise RuntimeError("more than one PolicyKit modal could receive the credential")
    root, identity = modals[0]
    match = re.fullmatch(r"polkit:l:([1-9a-f][0-9a-f]*):([1-9a-f][0-9a-f]*):([1-9a-f][0-9a-f]*):([1-9a-f][0-9a-f]*):([1-9a-f][0-9a-f]*)", identity)
    if match is None or any(len(value) > 16 for value in match.groups()):
        raise RuntimeError("the PolicyKit prompt has no supported launch/subject identity")
    launch, pid, birth, request, conversation = (int(value, 16) for value in match.groups())
    if (launch, pid, birth) != (terminal.instance.launch_serial, subject.pid, subject.start_ticks):
        raise RuntimeError("the PolicyKit prompt belongs to another launch or subject birth")
    dialogs = [(index, node) for index, node in enumerate(nodes) if node.get("control_id") == identity]
    fields = [node for node in nodes if node.get("control_id") == identity + ":credential"]
    if (len(dialogs) != 1 or len(fields) != 1 or dialogs[0][1].get("role") != "dialog"
            or type(dialogs[0][1].get("parent")) is not int
            or dialogs[0][1].get("parent") != root or fields[0].get("role") != "text_field"
            or type(fields[0].get("parent")) is not int
            or fields[0].get("parent") != dialogs[0][0] or fields[0].get("value") is not None):
        raise RuntimeError("the PolicyKit credential field lost its original modal ancestry")
    if require_idle:
        raise RuntimeError("a preceding PolicyKit prompt still owns the keyboard")
    interaction = fields[0].get("interaction", {})
    if any(interaction.get(name) is not True for name in ("interactive", "enabled", "focused")):
        return None
    return PolkitPrompt(identity, source["build_id"], request, conversation)


class OwnedPolkitCheck:
    """Retain the held child before dispatch; a terminal receipt owns no process."""

    def __init__(self, guest, terminal, bridge):
        self.guest, self.terminal, self.bridge = guest, terminal, bridge
        self.shell = bridge.terminal_custody_record(terminal).receipt.shell
        self.subject = ProcessIdentity(self.shell.pid, self.shell.start_ticks)
        allocation = uuid.uuid4().hex
        self.owner_path = "/home/seedtest/.polkit-owner-" + allocation
        self.release_path = "/home/seedtest/.polkit-release-" + allocation
        self.source = OwnedProcessSource(guest, terminal.instance, allocation,
                                        self.owner_path, self.release_path,
                                        foreground_shell=self.shell)
        self.dispatched = False
        self.submission = None
        self.result = None
        self.finish_attempted = False

    def __enter__(self):
        return self

    def __exit__(self, kind, failure, traceback):
        completed = self.result is not None
        try:
            with suspend_operation(), operation_scope(Deadline.after(15), guest=self.guest) as cleanup:
                if self.dispatched:
                    # Leave time for the already-issued shell result and file
                    # retirement within this same original cleanup allowance.
                    self.source.retire_foreground(cleanup.cap(cleanup.remaining / 2, dilate=False))
                    completion_failure = None
                    if self.submission is not None and not self.finish_attempted:
                        try:
                            self.finish(deadline=cleanup.cap(cleanup.remaining * .75, dilate=False))
                        except BaseException as error:
                            completion_failure = error
                    try:
                        self.guest.ssh("rm -f -- " + shlex.quote(self.owner_path) + " " + shlex.quote(self.release_path))
                    except BaseException as error:
                        if completion_failure is None:
                            raise
                        completion_failure.add_note("PolicyKit owner file retirement also failed: " + str(error))
                    if completion_failure is not None:
                        raise completion_failure
            if failure is None and not completed:
                raise RuntimeError("the PolicyKit call ended without its original shell result")
        except BaseException as error:
            if failure is None:
                raise
            failure.add_note("PolicyKit caller retirement also failed: " + str(error))

    def current_prompt(self, deadline, *, require_idle=False):
        self.terminal.instance.check(self.guest)
        return polkit_prompt(semantic_ui_inventory(self.guest, within_seconds=deadline.remaining),
                             self.terminal, self.subject, require_idle=require_idle)

    def begin(self, *, deadline, caller_name=None):
        if self.dispatched:
            raise RuntimeError("the PolicyKit business command was already dispatched")
        self.current_prompt(deadline, require_idle=True)
        argv = ("/usr/bin/pkcheck", "--action-id", POLKIT_TEST_ACTION,
                "--process", str(self.shell.pid), "--allow-user-interaction")
        if caller_name is not None:
            # The named negative must forge the subject itself. Both execs
            # preserve the held child birth; its parent's Bash owns completion.
            check = shlex.join(argv[:3]) + " --process $$ --allow-user-interaction"
            argv = ("/bin/bash", "-c", "exec -a " + shlex.quote(caller_name) + " " + check)
        held = launch_source(argv, self.source.allocation, self.owner_path,
                             self.release_path, seconds=deadline.remaining,
                             foreground_shell=self.shell)
        self.dispatched = True
        self.submission = self.bridge.submit_terminal_pending(
            self.terminal, "/usr/bin/python3 -c " + shlex.quote(held), deadline=deadline)
        self.submission.await_started(deadline=deadline)
        child = self.source.await_owner(deadline)
        if (child.parent_pid, child.parent_start_ticks) != (self.shell.pid, self.shell.start_ticks):
            raise RuntimeError("the held PolicyKit child belongs to another terminal shell")
        if caller_name is not None:
            self.subject = ProcessIdentity(child.pid, child.start_ticks)
        self.source.release(deadline)

        def observe():
            if self.source.exited(deadline):
                result = self.finish(deadline=deadline)
                raise RuntimeError(f"the original PolicyKit call exited with status {result.completion.status} before its prompt")
            prompt = self.current_prompt(deadline)
            if prompt is not None and self.source.status(deadline) != "live":
                raise RuntimeError("the PolicyKit caller ended before its prompt was usable")
            return prompt

        return await_condition(observe, lambda value: value is not None,
                               boundary="the original PolicyKit caller's current input prompt",
                               seconds=deadline.remaining)

    def require_prompt(self, prompt, deadline):
        if (self.source.status(deadline) != "live" or self.current_prompt(deadline) != prompt
                or self.source.status(deadline) != "live"):
            raise RuntimeError("the original PolicyKit prompt was replaced or lost its keyboard")

    def type_credential(self, prompt, secret, *, deadline):
        for character in secret:
            self.require_prompt(prompt, deadline)
            type_text(self.guest, character)
        self.require_prompt(prompt, deadline)

    def press(self, prompt, key, *, deadline):
        self.require_prompt(prompt, deadline)
        press_key(self.guest, key)

    def retry_or_result(self, previous, *, deadline):
        def observe():
            if self.source.exited(deadline):
                return self.finish(deadline=deadline)
            prompt = self.current_prompt(deadline)
            if prompt is None or prompt == previous:
                return None
            if prompt.request == previous.request or prompt.conversation == previous.conversation:
                raise RuntimeError("PolicyKit reused part of the answered prompt identity")
            self.require_prompt(prompt, deadline)
            return prompt
        return await_condition(observe, lambda value: value is not None,
                               boundary="a fresh prompt or the original PolicyKit result",
                               seconds=deadline.remaining)

    def finish(self, *, deadline):
        if self.submission is None or self.finish_attempted:
            raise RuntimeError("the original PolicyKit result can be consumed only once")
        self.finish_attempted = True
        result = self.submission.finish(deadline=deadline)
        if result.terminal != self.terminal or result.prompt.shell != self.shell:
            raise RuntimeError("the PolicyKit result belongs to another terminal or shell")
        self.source.await_foreground_reaped(deadline)
        self.result = result
        return result
