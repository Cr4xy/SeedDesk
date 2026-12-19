"""Desktop startup and explicit Mutator provider setup with local CLI doubles."""
from __future__ import annotations

from contextlib import nullcontext

import json
import re
import shlex

from .core import require
from .visual_constants import ACTION_OUTCOME_TIMEOUT
from .journal import journal_snapshot, wait_for_journal
from .keyboard import press_key
from .mutator_pointer import click_mutator_position
from .operation import operation_scope

PROVIDER_PATHS = {
    "codex": "/home/seedtest/.nvm/versions/node/v24.18.1/bin/codex",
    "claude": "/home/seedtest/.local/bin/claude",
}
SETTINGS_PATH = "/home/seedtest/SeedDesk/.git/seeddesk/mutator-settings.json"


class ProviderInstallations:
    """Retain every file before moving it, including an uncertain move reply."""

    def __init__(self, guest):
        self.guest = guest
        self.identities = None

    def _request(self, action, **fields):
        result = self.guest.ssh("python3 -c " + shlex.quote(PROVIDER_INSTALLATIONS)
                               + " " + shlex.quote(json.dumps(dict(action=action, **fields))))
        value = json.loads(result.stdout)
        if action != "capture" and value is not True:
            raise RuntimeError("provider installation mutation has no positive completion")
        return value

    def hide(self):
        if self.identities is not None:
            raise RuntimeError("provider installations are already retained")
        paths = [*PROVIDER_PATHS.values(), SETTINGS_PATH]
        value = self._request("capture", paths=paths)
        if (type(value) is not dict or set(value) != set(paths)
                or any(identity is not None and (type(identity) is not list or len(identity) != 2
                       or any(type(item) is not int or item < 0 for item in identity))
                       for identity in value.values())
                or any(value[path] is None for path in PROVIDER_PATHS.values())):
            raise RuntimeError("provider installation capture returned incomplete identities")
        self.identities = value
        for path, identity in value.items():
            if identity is not None:
                self._request("hide", path=path, identity=identity)

    def enable(self, backend):
        if self.identities is None:
            raise RuntimeError("provider installations were not retained before setup")
        path = PROVIDER_PATHS[backend]
        self._request("restore", path=path, identity=self.identities[path], settings=False)

    def restore(self, *, deadline=None):
        if self.identities is None:
            return
        failures = []
        items = tuple(self.identities.items())
        for index, (path, identity) in enumerate(items):
            try:
                bound = (deadline.cap(deadline.remaining / (len(items) - index), dilate=False)
                         if deadline is not None else None)
                with operation_scope(bound, guest=self.guest) if bound is not None else nullcontext():
                    self._request("restore", path=path, identity=identity, settings=path == SETTINGS_PATH)
            except BaseException as error:
                failures.append(error)
        if failures:
            for error in failures[1:]:
                failures[0].add_note("another installation restore failed: " + str(error))
            raise failures[0]
        self.identities = None


PROVIDER_INSTALLATIONS = r'''
import json, os, stat, sys
from pathlib import Path
request = json.loads(sys.argv[1])
def identity(path):
    try:
        value = path.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(value.st_mode):
        raise RuntimeError("a provider fixture path is not a regular file")
    return [value.st_dev, value.st_ino]
if request["action"] == "capture":
    result = {}
    for name in request["paths"]:
        path = Path(name)
        if path.with_name(path.name + ".setup-fixture").exists():
            raise RuntimeError("a provider installation already has a retained backup")
        result[name] = identity(path)
    print(json.dumps(result))
else:
    path = Path(request["path"])
    backup = path.with_name(path.name + ".setup-fixture")
    expected = request["identity"]
    if request["action"] == "hide":
        if identity(path) != expected or identity(backup) is not None:
            raise RuntimeError("the provider installation changed before its move")
        os.rename(path, backup)
    elif request["action"] == "restore":
        saved = identity(backup)
        present = identity(path)
        if saved is not None:
            if saved != expected or (present is not None and not request["settings"]):
                raise RuntimeError("a provider restoration would replace an unrelated file")
            os.replace(backup, path)
        elif request["settings"] and expected is None:
            if present is not None:
                path.unlink()
        elif present != expected:
            raise RuntimeError("the retained provider installation is missing or replaced")
    else:
        raise RuntimeError("unknown provider installation operation")
    print("true")
'''


def remove_provider_installations_for_startup(guest):
    for path in PROVIDER_PATHS.values():
        guest.ssh(f"mv {shlex.quote(path)} {shlex.quote(path + '.setup-fixture')}")
    guest.ssh(f"rm -f {SETTINGS_PATH}")


def verify_optional_provider_setup(guest, *, installations=None):
    """
    Headless Mutator tests
    (`a_new_chat_with_no_provider_enabled_opens_the_provider_settings_and_stores_nothing`,
    `every_provider_is_set_up_against_its_own_cli_and_a_refusal_changes_no_other_choice`) cover
    settings/doubles; this guest test verifies a real launch finds the installed Codex CLI.
    Restores Claude afterwards (unchosen) for subsequent cases.
    """
    before = journal_snapshot(guest)
    opened_event = "mutator_provider_settings_opened "
    journal = click_mutator_position(guest, (110, 43), "Some(NewChat)")
    journal, opened = wait_for_journal(
        guest, journal, lambda log: log.count(opened_event) > before.count(opened_event),
        ACTION_OUTCOME_TIMEOUT,
    )
    require(opened, "Mutator with no providers did not open provider setup",
            "keep provider installation optional and direct a first chat to setup",
            "journalctl -t seeddesk -o cat")
    fields = re.findall(r"mutator_provider_settings_opened ([^\n]+)", journal)[-1]
    buttons = {}
    for field in fields.split():
        backend, rectangle = field.split("=", 1)
        x, y, width, height = map(int, rectangle.split(","))
        buttons[backend] = (x + width // 2, y + height // 2)

    def choices():
        answer = guest.ssh(f"cat {SETTINGS_PATH}", check=False)
        return set(json.loads(answer.stdout).get("enabled_providers", [])) if answer.returncode == 0 else set()

    codex = PROVIDER_PATHS["codex"]
    if installations is None:
        guest.ssh(f"mv {codex}.setup-fixture {codex}")
    else:
        installations.enable("codex")
    before = journal_snapshot(guest)
    event = "mutator_provider_setup_finished backend=codex "
    clicked = click_mutator_position(guest, buttons["codex"], "Some(SettingsProvider(Codex))")
    journal, finished = wait_for_journal(
        guest, clicked, lambda log: log.count(event) > before.count(event), 190
    )
    from .application_operations import new_journal_lines
    outcomes = re.findall(r"mutator_provider_setup_finished backend=codex enabled=(true|false)",
                          new_journal_lines(before, journal))
    require(finished and outcomes == ["true"], "the installed Codex CLI did not set Codex up",
            "validate the chosen provider's installed CLI and store the choice",
            "journalctl -t seeddesk -o cat")
    require(choices() == {"codex"}, "one-provider setup enabled other providers",
            "persist only the explicit provider choice", f"cat {SETTINGS_PATH}")
    for backend in ("claude",):
        path = PROVIDER_PATHS[backend]
        if installations is None:
            guest.ssh(f"mv {path}.setup-fixture {path}")
        else:
            installations.enable(backend)
    guest.hmp(f"screendump {guest.work / 'mutator-provider-settings.ppm'}")
    press_key(guest, "esc")
    return journal_snapshot(guest)
