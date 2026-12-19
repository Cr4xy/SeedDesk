"""Owned mutations and raw evidence for the manual installed-recovery diagnostic."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

WORK = Path("/var/tmp/seeddesk-recovery-scenarios")
IDENTITY = Path("/etc/os-release")
CONFIG = Path("/etc/pacman.conf")
OTHER_DATABASE = Path("/var/lib/dpkg/status")
POLICY = Path("/var/lib/seeddesk/pam/seeddesk-unlock")
DEFAULT = Path("/usr/lib/seeddesk/unlock/default-service")
SPAWNER = "/usr/lib/seeddesk/spawner/seeddesk-spawner"
UNKNOWN = b'ID=seeddesk-diagnostic-unrecognised\nNAME="SeedDesk recovery diagnostic"\nVERSION_ID=99\n'


def record(path):
    try:
        metadata = path.stat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(metadata.st_mode):
        raise RuntimeError(f"diagnostic input is not a regular file: {path}")
    data = path.read_bytes()
    return {"target": str(path.resolve()), "mode": stat.S_IMODE(metadata.st_mode),
            "uid": metadata.st_uid, "gid": metadata.st_gid,
            "sha256": hashlib.sha256(data).hexdigest(), "bytes": base64.b64encode(data).decode()}


def save(atomic_file, name, data):
    atomic_file.write_text(WORK / name, json.dumps(data, indent=2) + "\n")


def load(name):
    return json.loads((WORK / name).read_text())


def restore(atomic_file, path, original):
    if original is None:
        path.unlink(missing_ok=True)
        return
    if str(path.resolve()) != original["target"]:
        raise RuntimeError(f"diagnostic path changed its target: {path}")
    atomic_file.write_bytes(path, base64.b64decode(original["bytes"]))
    path.chmod(original["mode"])
    os.chown(path, original["uid"], original["gid"])
    if record(path) != original:
        raise RuntimeError(f"diagnostic restoration did not reproduce {path}")


def prepare(atomic_file, root):
    if (WORK / "original.json").exists():
        raise RuntimeError("recovery diagnostic has an existing mutation record")
    original = {"identity": record(IDENTITY), "config": record(CONFIG),
                "policy": record(POLICY), "other": record(OTHER_DATABASE),
                "other_parent_present": OTHER_DATABASE.parent.exists()}
    if not all(original[key] for key in ("identity", "config", "policy")):
        raise RuntimeError("recovery needs installed identity, configuration and private PAM policy")
    save(atomic_file, "original.json", original)
    policy_evidence(atomic_file, root, "before")


def policy_evidence(atomic_file, root, name):
    import host_requirements
    identity = host_requirements.read_os_release()
    installed, packaged = record(POLICY), record(DEFAULT)
    includes = {}
    pending = [POLICY]
    while pending:
        path = pending.pop()
        for line in path.read_text().splitlines():
            fields = line.split("#", 1)[0].split()
            target = None
            if len(fields) >= 3 and fields[1] in ("include", "substack"):
                target = fields[2]
            elif len(fields) >= 2 and fields[0] == "@include":
                target = fields[1]
            if target is None:
                continue
            if "/" in target or target in (".", ".."):
                raise RuntimeError("unsafe PAM include in diagnostic evidence")
            candidates = [Path("/etc/pam.d") / target, Path("/usr/lib/pam.d") / target]
            selected = next((candidate for candidate in candidates if candidate.exists()), None)
            if selected is None:
                raise RuntimeError(f"installed PAM include is missing: {target}")
            if str(selected) not in includes:
                if len(includes) >= 64:
                    raise RuntimeError("PAM include evidence exceeded its bound")
                includes[str(selected)] = record(selected)
                pending.append(selected)
    result = subprocess.run([SPAWNER, "--unlock-policy-status"], capture_output=True, text=True)
    evidence = {"identity": identity, "installed": installed, "packaged_default": packaged,
                "includes": includes, "status": result.returncode, "stdout": result.stdout, "stderr": result.stderr}
    try:
        requirements = host_requirements.load(root)
        evidence["compiled_policy"] = requirements.unlock_pam_policy
        evidence["reviewed_bytes"] = (root / requirements.unlock_pam_policy).read_text()
    except host_requirements.HostDistributionUnavailable as error:
        evidence["selection_refusal"] = str(error)
    save(atomic_file, "policy-" + name + ".json", evidence)
    if result.returncode:
        raise RuntimeError("the installed private PAM policy failed the native account check")
    if installed is None or packaged is None:
        raise RuntimeError("the installed private or packaged PAM policy is absent")
    if installed["bytes"] != packaged["bytes"]:
        raise RuntimeError("installed PAM policy differs from the native package default")
    if name == "unknown" and installed != load("original.json")["policy"]:
        raise RuntimeError("unknown identity changed the installed PAM policy")


def unknown(atomic_file):
    atomic_file.write_bytes(IDENTITY, UNKNOWN)


def gate_refusal(root):
    # Preserve the exact child refusal as JSON rather than relaying its host
    # condition marker at the beginning of a line in the outer diagnostic.
    result = subprocess.run(["make", "check"], cwd=root, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True)
    print(json.dumps({"exit_status": result.returncode, "output": result.stdout}))
    raise SystemExit(result.returncode)


def identity_restore(atomic_file):
    restore(atomic_file, IDENTITY, load("original.json")["identity"])


def policy_stale(atomic_file):
    atomic_file.write_bytes(POLICY, base64.b64decode(load("original.json")["policy"]["bytes"])
                            + b"# previous diagnostic policy revision\n")


def candidate(atomic_file, root, damage):
    if damage:
        head = subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()
        common = subprocess.check_output(["git", "-C", str(root), "rev-parse", "--path-format=absolute", "--git-common-dir"], text=True).strip()
        path = Path(common) / "seeddesk/canonical-builds" / head / "seeddesk-desktop"
        original = record(path)
        if original is None or path.is_symlink():
            raise RuntimeError("no regular kept desktop candidate exists")
        atomic_file.write_bytes(WORK / "candidate-original", base64.b64decode(original.pop("bytes")))
        save(atomic_file, "candidate.json", {"path": str(path), **original})
        atomic_file.write_bytes(path, b"SeedDesk diagnostic: invalid candidate executable\n")
    elif (WORK / "candidate.json").exists():
        original = load("candidate.json")
        path = Path(original.pop("path"))
        original["bytes"] = base64.b64encode((WORK / "candidate-original").read_bytes()).decode()
        restore(atomic_file, path, original)


def other_manager(atomic_file):
    # A genuine installed dpkg is checked by the caller. Its database is
    # deliberately unusable; the product must still discover pacman's claims.
    import private_directories  # The checkout's scripts/, which main put on the path.
    private_directories.private_directory(OTHER_DATABASE.parent, 0o755, exist_ok=True)
    atomic_file.write_text(OTHER_DATABASE, "")
    OTHER_DATABASE.chmod(0o666)


def inventories_unavailable(atomic_file):
    text = base64.b64decode(load("original.json")["config"]["bytes"]).decode()
    lines = text.splitlines(keepends=True)
    options = next(index for index, line in enumerate(lines) if line.strip() == "[options]")
    lines.insert(options + 1, "DBPath = /var/tmp/seeddesk-recovery-scenarios/unavailable-database\n")
    atomic_file.write_text(CONFIG, "".join(lines))


def config_restore(atomic_file):
    restore(atomic_file, CONFIG, load("original.json")["config"])


def cleanup(atomic_file, root):
    # Try each restoration even if an earlier one fails. Never recreate the
    # private SeedDesk policy after a completed product uninstall.
    if not (WORK / "original.json").exists():
        return
    failures = []
    def restore_policy():
        if POLICY.exists():
            restore(atomic_file, POLICY, load("original.json")["policy"])
    for action in (lambda: identity_restore(atomic_file), lambda: config_restore(atomic_file),
                   lambda: candidate(atomic_file, root, False),
                   lambda: restore(atomic_file, OTHER_DATABASE, load("original.json")["other"]),
                   restore_policy):
        try:
            action()
        except Exception as error:
            failures.append(str(error))
    if not load("original.json")["other_parent_present"]:
        try:
            OTHER_DATABASE.parent.rmdir()
        except OSError as error:
            failures.append(str(error))
    save(atomic_file, "cleanup.json", {"failures": failures})
    if failures:
        raise RuntimeError("; ".join(failures))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("action", choices=("prepare", "unknown", "identity-restore", "policy-stale", "policy-before",
                                         "policy-unknown", "policy-restored", "candidate-damage", "candidate-restore",
                                         "other-manager", "inventories-unavailable", "config-restore", "cleanup", "unknown-gate"))
    args = parser.parse_args()
    sys.path.insert(0, str(args.root / "scripts"))
    import atomic_file
    if args.action == "unknown-gate":
        gate_refusal(args.root)
    elif args.action.startswith("policy-") and args.action != "policy-stale":
        policy_evidence(atomic_file, args.root, args.action.removeprefix("policy-"))
    elif args.action.startswith("candidate-"):
        candidate(atomic_file, args.root, args.action == "candidate-damage")
    elif args.action in ("prepare", "cleanup"):
        globals()[args.action](atomic_file, args.root)
    else:
        globals()[args.action.replace("-", "_")](atomic_file)


if __name__ == "__main__":
    main()
