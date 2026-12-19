"""Require the guest's queued keyboard before sending any input."""

import json
import shlex

import atomic_file

PROBE = r'''
import json
from pathlib import Path
records = []
for entry in Path("/sys/class/input").glob("event*/device"):
    device = entry.resolve()
    drivers = [(parent/"driver").resolve().name for parent in (device, *device.parents)
               if (parent/"driver").is_symlink()]
    if "virtio_input" not in drivers:
        continue
    words = (device/"capabilities/key").read_text().split()
    bits = sum(int(word, 16) << (64*index) for index, word in enumerate(reversed(words)))
    records.append({"driver":"virtio_input", "name":(device/"name").read_text().strip(),
                    "event":entry.parent.name, "keys": [key for key in (28,29,30,42,44,125) if bits & (1<<key)]})
print(json.dumps(records))
'''


def require_keyboard(guest, failure):
    try:
        observed = json.loads(guest.output("python3 -c " + shlex.quote(PROBE)))
    except (failure, ValueError) as error:
        raise failure("The guest's virtio_input keyboard could not be checked. No keystroke was sent; inspect its kernel input devices.") from error
    atomic_file.write_text(guest.machine.artifacts / "keyboard.json", json.dumps(observed, indent=2) + "\n")
    required = {28, 29, 30, 42, 44, 125}
    if not isinstance(observed, list) or not any(isinstance(row, dict) and row.get("driver") == "virtio_input"
            and isinstance(row.get("keys"), list)
            and required.issubset(row.get("keys", [])) for row in observed):
        raise failure("The guest has no usable virtio_input keyboard. No keystroke was sent; enable the guest kernel's virtio input driver.")
