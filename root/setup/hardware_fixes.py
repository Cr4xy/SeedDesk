"""Fixed publication of the account's declarative hardware fixes.

The account hands its fix files' text over the setup channel. This module
reads them with its own parser: nothing in a fix is executed, and every value
is checked against a narrow alphabet, so a fix becomes only the modprobe and
udev lines it describes. Before writing a new or changed fix it shows every
fix's resulting lines in the sudo terminal and writes nothing without the
person's yes. For each valid fix matching this computer it then publishes
SeedDesk-named drop-ins, and it removes the drop-ins of a fix that is gone,
changed or no longer matching, but only while their bytes are still the ones
it wrote. The world-readable record lets the account see what was applied.
docs/agents/reference/HARDWARE_FIXES.md describes the format.
"""
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

import publication

RECORD = "var/lib/seeddesk/hardware-fixes-v1.json"
MODPROBE = "etc/modprobe.d/seeddesk-fix-{}.conf"
UDEV = "etc/udev/rules.d/90-seeddesk-fix-{}.rules"
MAX_FIXES = 8
MAX_TEXT = 4096
MAX_RECORD = 256 * 1024
MAX_ACTIONS = 16
DMI_FIELDS = ("sys_vendor", "product_name", "product_version", "product_family", "board_vendor", "board_name")
PROPERTY_PREFIXES = ("ID_INPUT_", "LIBINPUT_")
UDEVADM = ("/usr/bin/udevadm", "/bin/udevadm")
CONSENT_OPTION = "--apply-hardware-fixes"

LOWER = set("abcdefghijklmnopqrstuvwxyz")
UPPER = set("ABCDEFGHIJKLMNOPQRSTUVWXYZ")
DIGITS = set("0123456789")
HEX = set("0123456789abcdefABCDEF")


class Invalid(ValueError):
    """A fix that cannot be applied, with the reason for the person."""


def token(text, most, allowed):
    return isinstance(text, str) and 0 < len(text) <= most and all(character in allowed for character in text)


def valid_name(name):
    return token(name, 48, LOWER | DIGITS | {"-"})


def device_numbers(text):
    if not isinstance(text, str) or len(text) != 9 or text[4] != ":":
        raise Invalid("devices are written vvvv:pppp")
    vendor, product = text[:4], text[5:]
    if not (set(vendor) <= HEX and set(product) <= HEX):
        raise Invalid("devices are written vvvv:pppp")
    return int(vendor, 16), int(product, 16)


def field(item, key):
    value = item.get(key)
    if not isinstance(value, str):
        raise Invalid(f'"{key}" is missing or is not text')
    return value


def unique_object(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise Invalid(f'{excerpt(key)} appears twice')
        value[key] = item
    return value


def action(item):
    if not isinstance(item, dict):
        raise Invalid("each action is an object")
    kind = field(item, "kind")
    module_chars = LOWER | DIGITS | {"_", "-"}
    values = LOWER | UPPER | DIGITS | set("_.,:+-")
    if kind == "module-option":
        module, option, value = field(item, "module"), field(item, "option"), field(item, "value")
        if not (token(module, 64, module_chars) and token(option, 64, LOWER | DIGITS | {"_"})
                and token(value, 128, values)):
            raise Invalid(f"the option for {excerpt(module)} has characters a fix may not use")
        return ("options", f"options {module} {option}={value}")
    if kind == "block-module":
        module = field(item, "module")
        if not token(module, 64, module_chars):
            raise Invalid("the module name has characters a fix may not use")
        return ("options", f"blacklist {module}")
    if kind == "device-property":
        prop, value = field(item, "property"), field(item, "value")
        if not (prop.startswith(PROPERTY_PREFIXES) and token(prop, 64, UPPER | DIGITS | {"_"})):
            raise Invalid("a device property must start with ID_INPUT_ or LIBINPUT_")
        if not token(value, 128, values):
            raise Invalid("the property value has characters a fix may not use")
        if ("pci" in item) == ("usb" in item):
            raise Invalid('a device property names exactly one "pci" or "usb" device')
        if "pci" in item:
            vendor, product = device_numbers(item["pci"])
            match = f'SUBSYSTEMS=="pci", ATTRS{{vendor}}=="0x{vendor:04x}", ATTRS{{device}}=="0x{product:04x}"'
        else:
            vendor, product = device_numbers(item["usb"])
            match = f'SUBSYSTEMS=="usb", ATTRS{{idVendor}}=="{vendor:04x}", ATTRS{{idProduct}}=="{product:04x}"'
        return ("udev", f'ACTION=="add|change", SUBSYSTEM=="input", {match}, ENV{{{prop}}}="{value}"')
    raise Invalid(f'{excerpt(kind)} is not a kind of change a fix can make')


def parse(name, text):
    """The fix's match criteria and the lines it writes, by drop-in kind."""
    if not valid_name(name):
        raise Invalid("the file name is not lower-case letters, digits and hyphens")
    if len(text.encode()) > MAX_TEXT:
        raise Invalid(f"it is larger than {MAX_TEXT} bytes")
    try:
        document = json.loads(text, object_pairs_hook=unique_object)
    except json.JSONDecodeError as error:
        raise Invalid(f"it is not valid JSON: {error}") from error
    if not isinstance(document, dict) or document.get("version") != 1 or type(document.get("version")) is not int:
        raise Invalid('it does not say "version": 1')
    title = document.get("title")
    if not isinstance(title, str) or not title.strip() or len(title) > 120:
        raise Invalid("its title is empty or longer than 120 characters")
    matching = document.get("match")
    if not isinstance(matching, dict):
        raise Invalid('it says nothing under "match"')
    fields = matching.get("dmi", {})
    if not isinstance(fields, dict):
        raise Invalid('"dmi" is not an object')
    dmi = {}
    for key, value in fields.items():
        if key not in DMI_FIELDS:
            raise Invalid(f'{excerpt(key)} is not an identity field a fix can match')
        if (not isinstance(value, str) or not 0 < len(value) <= 128
                or not all(character == " " or (character.isascii() and character.isprintable()
                                                and character not in '"\\') for character in value)):
            raise Invalid(f"the value for {key} is not plain text")
        dmi[key] = value.strip()
    devices = []
    for bus in ("pci", "usb"):
        listed = matching.get(bus, [])
        if not isinstance(listed, list):
            raise Invalid(f'"{bus}" is not a list')
        devices.extend((bus, *device_numbers(entry)) for entry in listed)
    if not dmi and not devices:
        raise Invalid('its "match" names no computer and no device')
    actions = document.get("actions")
    if not isinstance(actions, list) or not 0 < len(actions) <= MAX_ACTIONS:
        raise Invalid(f"it must make between 1 and {MAX_ACTIONS} changes")
    lines = {"options": [], "udev": []}
    for item in actions:
        kind, line = action(item)
        lines[kind].append(line)
    return dmi, devices, lines


def read_text(path):
    try:
        with open(path, "rb") as source:
            return source.read(256).decode("ascii", errors="replace").strip()
    except OSError:
        return None


def present(host):
    devices = set()
    for bus, vendor, product in (("pci", "vendor", "device"), ("usb", "idVendor", "idProduct")):
        directory = host / "sys/bus" / bus / "devices"
        try:
            names = os.listdir(directory)
        except OSError:
            continue
        for name in names[:4096]:
            numbers = [read_text(directory / name / attribute) for attribute in (vendor, product)]
            try:
                devices.add((bus, *(int(number, 16) for number in numbers)))
            except (TypeError, ValueError):
                continue
    return devices


def matches(dmi, devices, host):
    for key, wanted in dmi.items():
        if read_text(host / "sys/class/dmi/id" / key) != wanted:
            return False
    found = present(host)
    return all(device in found for device in devices)


def contents(name, lines):
    header = f"# SeedDesk hardware fix {name}: written and removed by sudo make run-fast.\n"
    files = {}
    if lines["options"]:
        files[MODPROBE.format(name)] = (header + "\n".join(lines["options"]) + "\n").encode()
    if lines["udev"]:
        files[UDEV.format(name)] = (header + "\n".join(lines["udev"]) + "\n").encode()
    return files


def digest(data):
    return hashlib.sha256(data).hexdigest()


def empty():
    return {"version": 1, "sources": {}, "applied": {}}


def validate(record):
    if (not isinstance(record, dict) or set(record) != {"version", "sources", "applied"} or record["version"] != 1
            or not isinstance(record["sources"], dict) or not isinstance(record["applied"], dict)):
        raise ValueError("unsupported hardware-fix record; keep it for review")
    for name, entry in record["applied"].items():
        if (not valid_name(name) or not isinstance(entry, dict)
                or set(entry) != {"source_sha256", "state", "files"} or entry["state"] not in ("pending", "complete")
                or not isinstance(entry["files"], dict)
                or not set(entry["files"]) <= {MODPROBE.format(name), UDEV.format(name)}):
            raise ValueError("invalid hardware-fix provenance; keep it for review")


def load(host, owner):
    path = host / RECORD
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except FileNotFoundError:
        return empty()
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != owner or metadata.st_mode & 0o022:
            raise ValueError(f"{path} must be a root-owned regular file nobody else can write")
        data = stream.read(MAX_RECORD + 1)
    if len(data) > MAX_RECORD:
        raise ValueError("hardware-fix record is too large")
    record = json.loads(data, object_pairs_hook=unique_object)
    validate(record)
    return record


def save(host, owner, record):
    validate(record)
    publication.write(host / RECORD, (json.dumps(record, sort_keys=True) + "\n").encode(), 0o644,
                      owner=owner, anchor=host)


def current(host, relative):
    """The bytes of one published drop-in, or None when it is absent."""
    try:
        descriptor = os.open(host / relative, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except FileNotFoundError:
        return None
    with os.fdopen(descriptor, "rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            return b""
        return stream.read(MAX_TEXT * 4)


def received(entries):
    """Validate the account's reply: names, sizes and sources."""
    if not isinstance(entries, list) or len(entries) > MAX_FIXES:
        raise ValueError(f"the account sent more than {MAX_FIXES} hardware fixes")
    fixes = {}
    for entry in entries:
        if (not isinstance(entry, dict) or not valid_name(entry.get("name"))
                or not isinstance(entry.get("sha256"), str) or len(entry["sha256"]) != 64
                or not set(entry["sha256"]) <= set("0123456789abcdef")
                or not isinstance(entry.get("text"), str) or entry["name"] in fixes):
            raise ValueError("the account's hardware fixes are malformed")
        fixes[entry["name"]] = (entry["sha256"], entry["text"])
    return fixes


def plain(text):
    """The fix's own title, safe to print in a terminal: no control or format
    character can move the cursor or hide the lines shown after it."""
    return "".join(character if character.isprintable() else "?" for character in text.strip())


def excerpt(text, limit=64):
    """At most `limit` characters of a fix file's text, quoted, for a reason:
    a reason never grows with the file, so it cannot scroll the listing away."""
    return '"' + text[:limit] + ("…" if len(text) > limit else "") + '"'


def say(text, *, depth=0, file=None, flush=False):
    """Print one line about the hardware fixes, indented by `depth` steps.

    Reasons, names and paths can carry text from a fix file, so the whole line
    passes through plain(): nothing printed here can move the cursor or hide
    the lines shown after it."""
    print("  " * depth + plain(text), file=sys.stdout if file is None else file, flush=flush)


def blocked(record, name, files, host):
    """The first drop-in a fix would write over that is not SeedDesk's."""
    recorded = record["applied"].get(name, {}).get("files", {})
    for relative in files:
        existing = current(host, relative)
        if existing is not None and recorded.get(relative) != digest(existing):
            return relative
    return None


def unchanged(record, name, source, files, host):
    published = {"source_sha256": source, "state": "complete",
                 "files": {relative: digest(data) for relative, data in files.items()}}
    return record["applied"].get(name) == published and all(current(host, relative) == data
                                                            for relative, data in files.items())


def describe(fixes, outcomes, record, host, output, publishing):
    """Every fix file and the drop-in lines it results in, for the person to read.

    Fixes that write nothing come first, in name order: invalid, not for this
    computer, blocked by a file that is not SeedDesk's, or already applied,
    then the fixes removed from the folder. The new or changed fixes in
    `publishing` come last, each with exactly the lines a yes writes, followed
    by one line counting those lines and naming their fixes. The question is
    asked straight after it, so nothing from a fix file stands between the
    lines a yes writes and the question."""
    say("Your hardware fixes in ~/.config/seeddesk/hardware-fixes/ result in these system files:",
        file=output)
    for name in fixes:
        if name in publishing:
            continue
        outcome = outcomes[name]
        if isinstance(outcome, Invalid):
            say(f"{name}: not applied: {outcome}.", depth=1, file=output)
            continue
        title, files = outcome
        if files is None:
            say(f"{name} ({title}): not for this computer; it writes nothing.", depth=1, file=output)
            continue
        foreign = blocked(record, name, files, host)
        if foreign is not None:
            say(f"{name} ({title}): not applied: /{foreign} exists and is not SeedDesk's.", depth=1, file=output)
            continue
        say(f"{name} ({title}), already applied:", depth=1, file=output)
        show(files, output)
    for name in record["applied"]:
        if name not in fixes:
            say(f"{name}: removed from the folder; SeedDesk takes its files back.", depth=1, file=output)
    lines = 0
    for name, files in publishing.items():
        say(f"{name} ({outcomes[name][0]}), new or changed:", depth=1, file=output)
        lines += show(files, output)
    count = sum(len(files) for files in publishing.values())
    say(f"A yes writes the {lines} {'line' if lines == 1 else 'lines'} of these new or changed fixes into "
        f"{count} {'file' if count == 1 else 'files'}: {', '.join(publishing)}.", file=output)
    output.flush()


def show(files, output):
    """Print each drop-in's path and its lines after the header; return how many lines."""
    shown = 0
    for relative, data in files.items():
        say(f"/{relative}", depth=2, file=output)
        for line in data.decode().splitlines()[1:]:
            say(line, depth=3, file=output)
            shown += 1
    return shown


def confirmation(*, accepted, input=None, output=None):
    """The person's answer to the listed fixes: a literal yes typed in the sudo
    terminal, or the explicit option for a run that has no terminal."""
    def confirm():
        stream_in = sys.stdin if input is None else input
        stream_out = sys.stdout if output is None else output
        if accepted:
            print(f"Applying them, as {CONSENT_OPTION} says yes.", file=stream_out, flush=True)
            return True
        if stream_in.isatty() and stream_out.isatty():
            print("Apply these hardware fixes? Type yes to continue: ", end="", file=stream_out, flush=True)
            return stream_in.readline().strip() == "yes"
        print("This run has no terminal to confirm them in.", file=stream_out, flush=True)
        return False
    return confirm


def plan(entries, host, owner, *, report=True):
    """The record and what the account's fixes would do to it, or None when the
    record must be kept for review: each fix's outcome, the matching fixes'
    drop-ins, and the new or changed ones that would be written."""
    fixes = received(entries)
    try:
        record = load(host, owner)
    except (OSError, ValueError) as error:
        if report:
            say(f"SeedDesk kept {host / RECORD} for review and changed no hardware fix: {error}", file=sys.stderr)
        return None
    wanted = {}
    outcomes = {}
    for name, (source, text) in fixes.items():
        try:
            dmi, devices, lines = parse(name, text)
        except Invalid as reason:
            outcomes[name] = reason
            continue
        title = plain(json.loads(text)["title"])
        if matches(dmi, devices, host):
            wanted[name] = (source, contents(name, lines))
            outcomes[name] = (title, wanted[name][1])
        else:
            outcomes[name] = (title, None)
    publishing = {name: files for name, (source, files) in wanted.items()
                  if blocked(record, name, files, host) is None
                  and not unchanged(record, name, source, files, host)}
    return fixes, record, outcomes, wanted, publishing


def review(entries, *, confirm, host=Path("/"), owner=0, output=None):
    """Show every fix's resulting lines and ask, when a new or changed fix would
    be written. Return the drop-ins the person approved by fix ({} when nothing
    needs an answer), or None for anything but a yes.

    Setup calls this before taking SeedDesk's launch lock, so a person reading
    the lines holds up no launch."""
    host = Path(host)
    output = sys.stdout if output is None else output
    # A record kept for review is reported once, by apply.
    planned = plan(entries, host, owner, report=False)
    if planned is None or not planned[4]:
        return {}
    fixes, record, outcomes, _, publishing = planned
    describe(fixes, outcomes, record, host, output, publishing)
    if confirm():
        return publishing
    say("Hardware fixes were left as they were. Run sudo make run-fast in a terminal to review and "
        f"apply them, or add ARGS={CONSENT_OPTION} to apply them without a terminal.",
        file=sys.stderr, flush=True)
    return None


def apply(entries, *, approved, host=Path("/"), owner=0):
    """Publish matching fixes the person approved and retire the rest. Return whether a restart applies them.

    `approved` is review's answer. A new or changed fix is written only when
    the person approved exactly its drop-ins; otherwise nothing about the fixes
    changes, the record keeps its old sources and setup stays due for them.
    Taking back SeedDesk's own drop-ins of a removed fix needs no answer."""
    host = Path(host)
    if approved is None:
        return False
    planned = plan(entries, host, owner)
    if planned is None:
        return False
    fixes, record, outcomes, wanted, publishing = planned
    if not fixes and record == empty():
        return False
    if any(approved.get(name) != files for name, files in publishing.items()):
        say("Hardware fixes changed after they were shown, so none was applied. Run sudo make run-fast again "
            "to review them.", file=sys.stderr, flush=True)
        return False
    if not publishing:
        for name, outcome in outcomes.items():
            if isinstance(outcome, Invalid):
                say(f"Hardware fix {name} was not applied: {outcome}.", file=sys.stderr)
    before = json.dumps(record, sort_keys=True)
    changed = False
    # Take back what is no longer wanted as it stands, before writing anew.
    for name, entry in list(record["applied"].items()):
        files = wanted.get(name, (None, {}))[1]
        for relative, recorded in list(entry["files"].items()):
            existing = current(host, relative)
            if (files.get(relative) is not None and digest(files[relative]) == recorded
                    and (existing is None or digest(existing) == recorded)):
                continue
            if existing is not None and digest(existing) == recorded:
                publication.remove(host / relative, owner=owner, anchor=host)
                changed = True
            elif existing is not None:
                say(f"/{relative} changed since SeedDesk wrote it, so it was kept and is no longer SeedDesk's.",
                    file=sys.stderr)
            del entry["files"][relative]
        if name not in wanted or not entry["files"]:
            del record["applied"][name]
    if json.dumps(record, sort_keys=True) != before:
        save(host, owner, record)
    for name, (source, files) in wanted.items():
        entry = record["applied"].get(name, {"files": {}})
        foreign = [relative for relative in files
                   if (existing := current(host, relative)) is not None
                   and entry["files"].get(relative) != digest(existing)]
        if foreign:
            say(f"Hardware fix {name} was not applied: /{foreign[0]} exists and is not SeedDesk's.",
                file=sys.stderr)
            if not entry["files"]:
                record["applied"].pop(name, None)
            continue
        published = {"source_sha256": source, "state": "complete",
                     "files": {relative: digest(data) for relative, data in files.items()}}
        if record["applied"].get(name) == published and all(current(host, relative) == data
                                                            for relative, data in files.items()):
            continue
        # The intent is recorded before any byte is written, so a drop-in
        # left by an interrupted setup is still recognized as SeedDesk's.
        record["applied"][name] = dict(published, state="pending")
        save(host, owner, record)
        for relative, data in files.items():
            if current(host, relative) != data:
                publication.write(host / relative, data, 0o644, owner=owner, anchor=host)
                changed = True
        record["applied"][name]["state"] = "complete"
    record["sources"] = {name: source for name, (source, _) in fixes.items()}
    if json.dumps(record, sort_keys=True) != before:
        save(host, owner, record)
    if changed:
        udevadm = next((path for path in UDEVADM if os.path.exists(path)), None)
        if udevadm and host == Path("/"):
            subprocess.run([udevadm, "control", "--reload"], cwd="/", env={"PATH": "/usr/bin:/bin"},
                           capture_output=True, timeout=60, check=False)
        say("Hardware fixes changed. Restart the computer for them to take effect.", flush=True)
    return changed
