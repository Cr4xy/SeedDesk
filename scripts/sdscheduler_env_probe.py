#!/usr/bin/env python3
"""
Run by SDScheduler in isolated mode (python3 -I -B) and cached per (tree_probe_digest, profile_id,
package_db_stamp, needs_vm).
Reports checkout-defined guest recipe, VM image identity (tests/vm/vm_acceptance/), and capability
skip context (scripts/test_capabilities.py); keys nothing and reads no proof.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys

SCRIPTS_DIR = Path(__file__).resolve().parent
if os.fspath(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS_DIR))

from app_location import HostRepository
import test_capabilities
import test_capability_probes
from test_job_model import CommitTree, CompositeTree, WorkingTree, read_snapshot

PROBE_TIMEOUT_SECONDS = 60

#: The provisioned guest's proof identity, independent of any cache's SSH key
#: pair, as the checkout's own VM harness states it.
VM_IMAGE_PROBE = """
import sys
from pathlib import Path
sys.path[:0] = ["scripts", "tests/vm"]
if len(sys.argv) == 3 and sys.argv[1] == "--seeddesk-vm-cache" and sys.argv[2]:
    import vm_acceptance.configuration as _configuration
    _configuration.CACHE = Path(sys.argv[2])
from vm_acceptance.provisioning import selected_guest_recipe
from vm_acceptance.core import HostUnavailable
try:
    recipe = selected_guest_recipe()
except HostUnavailable:
    print("no-guest-for-host")
    raise SystemExit(0)
try:
    print(recipe.proof_identity()[0])
except HostUnavailable as error:
    print("SeedDesk host unusable: " + str(error), file=sys.stderr)
    raise SystemExit(78)
"""

#: The guest recipe a host profile selects; selection is cheap and local.
GUEST_RECIPE_PROBE = (
    "import sys; sys.path[:0] = ['scripts', 'tests/vm']; "
    "from vm_acceptance.guest_recipes import recipe_by_name; "
    "print(recipe_by_name(sys.argv[1]).name)"
)


def unavailable(reason: str) -> dict[str, str]:

    return {"guest_unavailable": reason}


def vm_image_identity(root: Path, vm_cache: str = "") -> str | dict[str, str]:

    command = ["/usr/bin/python3", "-I", "-B", "-c", VM_IMAGE_PROBE]
    if vm_cache:
        command.extend(["--seeddesk-vm-cache", vm_cache])
    try:
        completed = subprocess.run(
            command,
            cwd=root, capture_output=True, text=True, timeout=PROBE_TIMEOUT_SECONDS, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        return unavailable(f"the VM image identity could not be read: {error}")
    answer = completed.stdout.strip()
    said = completed.stderr.strip()
    reason = said.splitlines()[-1] if said else f"probe ended with status {completed.returncode}"
    if completed.returncode == 78:
        return unavailable(reason.removeprefix("SeedDesk host unusable: "))
    if completed.returncode != 0 or not answer:
        return unavailable("the VM image identity could not be read: " + reason[-1000:])
    if answer.startswith("guest unavailable: "):
        return unavailable(answer.removeprefix("guest unavailable: "))
    if answer == "no-guest-for-host":
        return unavailable("no guest recipe for this host")
    return answer


def guest_recipe_name(root: Path, profile_id: str) -> str:
    """The guest recipe the host profile selects, or "" (its VM jobs then find the guest unavailable)."""

    try:
        completed = subprocess.run(
            ["/usr/bin/python3", "-I", "-B", "-c", GUEST_RECIPE_PROBE, profile_id],
            cwd=root, capture_output=True, text=True, timeout=PROBE_TIMEOUT_SECONDS, check=False)
    except (OSError, subprocess.SubprocessError):
        return ""
    return completed.stdout.strip() if completed.returncode == 0 else ""


def _load_tree(root: Path, commit: str, dirty: bool, assets: list[dict]):
    base_tree = WorkingTree(root) if dirty else CommitTree(root, commit)
    if not assets:
        return base_tree
    asset_trees = []
    for entry in assets:
        name = str(entry["name"])
        checkout = Path(str(entry["checkout"]))
        asset_commit = str(entry.get("commit") or "")
        tree = WorkingTree(checkout) if dirty else CommitTree(checkout, asset_commit)
        asset_trees.append((HostRepository(name=name, checkout=checkout, base=None), tree))
    return CompositeTree(base_tree, asset_trees)


def name_job_devices(request: dict, environment=os.environ) -> None:
    """Names the devices the service passes into its jobs' sandboxes to the
    capability probes, which judge this machine's devices by what a job will
    find; an older service names none."""

    devices = request.get("job_devices")
    if devices is None:
        environment.pop(test_capability_probes.JOB_DEVICES_ENV, None)
    else:
        environment[test_capability_probes.JOB_DEVICES_ENV] = ":".join(str(device) for device in devices)


def probe(request: dict) -> dict:
    root = Path(str(request["root"]))
    commit = str(request.get("commit") or "")
    dirty = bool(request.get("dirty", False))
    assets = list(request.get("assets") or [])
    profile_id = str(request.get("profile_id") or "")
    needs_vm = bool(request.get("needs_vm", False))
    probe_vm_image = bool(request.get("probe_vm_image", needs_vm))
    vm_cache = str(request.get("vm_cache") or "")
    job_ids = request.get("job_ids")
    jobs_filter = None if job_ids is None else frozenset(str(j) for j in job_ids)
    name_job_devices(request)

    tree = _load_tree(root, commit, dirty, assets)
    snapshot = read_snapshot(tree)

    guest_recipe = ""
    vm_image: object = None
    if needs_vm:
        guest_recipe = guest_recipe_name(root, profile_id)
        if probe_vm_image:
            vm_image = vm_image_identity(root, vm_cache=vm_cache)

    probes = test_capabilities.CachedProbes()
    try:
        cap_context = test_capabilities.tree_key_context(
            tree,
            profile_id,
            guest_recipe,
            probe=probes,
            jobs=jobs_filter,
        )
    except (test_capabilities.CapabilityError, OSError) as error:
        return {"error": f"capability skip environment could not be read: {error}"}

    job_contexts: dict[str, object] = {}
    host_conditions: dict[str, str] = {}
    for job in snapshot.definitions.jobs:
        if jobs_filter is not None and job.id not in jobs_filter:
            continue
        ctx = test_capabilities.context_for_job(cap_context, job)
        if ctx:
            job_contexts[job.id] = ctx
            cond = test_capabilities.host_condition(
                {
                    "test_capabilities": ctx,
                    **({"vm_image": vm_image} if job.kind == "vm" and vm_image is not None else {}),
                }
            )
            if cond:
                host_conditions[job.id] = cond
        elif job.kind == "vm" and isinstance(vm_image, dict) and "guest_unavailable" in vm_image:
            host_conditions[job.id] = "guest unavailable: " + str(vm_image["guest_unavailable"])

    return {
        "guest_recipe": guest_recipe,
        "vm_image": vm_image,
        "job_contexts": job_contexts,
        "host_conditions": host_conditions,
    }


def main() -> int:
    raw = sys.stdin.read()
    request = json.loads(raw)
    result = probe(request)
    sys.stdout.write(json.dumps(result, sort_keys=True, separators=(",", ":"), ensure_ascii=True) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
