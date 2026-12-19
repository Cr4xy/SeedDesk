"""Fixed durable audio/render setup; account selection comes from NSS."""
import grp
import json
import os
from pathlib import Path
import pwd
import stat
import subprocess
import sys
import publication
GROUPS = ("audio", "render")
RECORD = Path("/var/lib/seeddesk/host-device-groups-v1.json")
MAX_BYTES = 65536
GPASSWD = "/usr/bin/gpasswd"

def save(path, record):
    validate(record)
    data = (json.dumps(record, sort_keys=True) + "\n").encode()
    if len(data) > MAX_BYTES: raise ValueError("device-group record is too large")
    publication.write(path, data, 0o600)

def host_group(name: str):
    try:
        return grp.getgrnam(name)
    except KeyError as error:
        raise ValueError(f"The host has no {name} group. Create it with sudo groupadd --system {name}, then rerun the host dependency installer and reboot. If groups come from a directory, create it there instead.") from error

def local_membership(user: str, uid: int, name: str, gid: int) -> None:
    # gpasswd edits only local databases. NSS identities can instead come
    # from a directory; inventing a local duplicate would not repair them.
    passwd = Path("/etc/passwd").read_text().splitlines()
    groups = Path("/etc/group").read_text().splitlines()
    if (not any(len(fields := line.split(":")) == 7 and fields[0] == user
                       and fields[2] == str(uid) for line in passwd)
            or not any(len(fields := line.split(":")) == 4 and fields[0] == name
                       and fields[2] == str(gid) for line in groups)):
        raise ValueError(f"{user}'s {name} membership is managed outside the local account/group files. Add {user} to {name} in the directory that supplies the account or group, verify with id -G {user}, then reboot. gpasswd cannot update that directory.")

def missing(user: str) -> tuple[str, ...]:
    account = pwd.getpwnam(user)
    groups = os.getgrouplist(user, account.pw_gid)
    return tuple(name for name in GROUPS if host_group(name).gr_gid not in groups)

def unique_object(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate device-group record field; keep it for review")
        value[key] = item
    return value

def load(path: Path) -> dict:
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except FileNotFoundError:
        return {"version": 1, "entries": []}
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o077:
            raise ValueError(f"{path} must be a private root-owned regular file")
        data = stream.read(MAX_BYTES + 1)
        if len(data) > MAX_BYTES or metadata.st_size > MAX_BYTES:
            raise ValueError("device-group record is too large")
        record = json.loads(data, object_pairs_hook=unique_object)
    validate(record)
    return record

def validate(record: dict) -> None:
    if (not isinstance(record, dict) or set(record) != {"version", "entries"} or type(record["version"]) is not int or record["version"] != 1
            or not isinstance(record["entries"], list)):
        raise ValueError("unsupported device-group record; keep it for review")
    seen = set()
    for entry in record["entries"]:
        if (not isinstance(entry, dict) or set(entry) != {"user", "uid", "group", "gid", "state", "boot_id"}
                or not isinstance(entry["user"], str) or not 0 < len(entry["user"]) <= 256
                or not all(c.isascii() and (c.isalnum() or c in "_-@.") for c in entry["user"])
                or type(entry["uid"]) is not int or not 0 < entry["uid"] < 2**32
                or type(entry["gid"]) is not int or not 0 < entry["gid"] < 2**32
                or not isinstance(entry["boot_id"], str) or not entry["boot_id"]
                or entry["group"] not in GROUPS or entry["state"] not in ("pending", "complete")):
            raise ValueError("invalid device-group provenance; keep it for review")
        key = (entry["user"], entry["uid"], entry["group"], entry["gid"])
        if key in seen:
            raise ValueError("duplicate device-group provenance")
        seen.add(key)

def recording_warning(error: Exception) -> None:
    print(f"SeedDesk warning: sound/render provenance could not be kept: {error}. Keep the existing record for review; unrecorded memberships will not be removed by uninstall.", file=sys.stderr)

def save_if_possible(path: Path, record: dict | None) -> dict | None:
    if record is not None:
        try:
            save(path, record)
        except (OSError, ValueError) as error:
            recording_warning(error)
            return None
    return record

def setup(user: str, path: Path = RECORD, *, record_usable: bool = True) -> bool:
    """Return whether a reboot must precede the next SeedDesk launch."""
    account = pwd.getpwnam(user)
    if account.pw_uid == 0 or not 0 < len(user) <= 256 or not all(c.isascii() and (c.isalnum() or c in "_-@.") for c in user):
        raise ValueError("device access requires a supported non-root desktop account")
    record = None
    if record_usable:
        try:
            record = load(path)
        except (OSError, ValueError) as error:
            recording_warning(error)
    try:
        boot_id = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
        if not boot_id:
            raise ValueError("the boot identity is empty")
    except (OSError, ValueError) as error:
        recording_warning(error)
        record = None
        boot_id = ""
    added = False
    for name in GROUPS:
        group = host_group(name)
        key = dict(user=user, uid=account.pw_uid, group=name, gid=group.gr_gid)
        if name not in missing(user):
            print(f"{user} already belongs to {name}; existing membership is unchanged.")
            continue
        local_membership(user, account.pw_uid, name, group.gr_gid)
        entry = dict(**key, state="pending", boot_id=boot_id)
        if record is not None:
            # Only a freshly absent membership can get new provenance.
            record["entries"] = [e for e in record["entries"]
                                 if not all(e[k] == v for k, v in key.items())]
            record["entries"].append(entry)
            record = save_if_possible(path, record)
        subprocess.run([GPASSWD, "--add", user, "--", name], check=True,
                       env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
        if name in missing(user):
            raise ValueError(f"Adding {user} to {name} did not establish membership. Update it in the directory that supplies this account's groups, verify with id -G {user}, then reboot.")
        added = True
        if record is not None:
            entry["state"] = "complete"
            record = save_if_possible(path, record)
        print(f"SeedDesk added {user} to {name}; " + (
            "recorded for uninstall." if record is not None else "removal provenance could not be confirmed; keep the record for review."))
    print("Sound and render access is permanent for this account, including its microphone.")
    reboot = added or (record is not None and any(e["uid"] == account.pw_uid and e["boot_id"] == boot_id for e in record["entries"]))
    if reboot:
        print("Reboot before starting the updated SeedDesk: every login and user service must acquire the new groups.")
    return reboot


def prepare_private_root(path):
    descriptor = publication.directory(path, mode=0o711)
    os.close(descriptor)
