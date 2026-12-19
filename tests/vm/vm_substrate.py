#!/usr/bin/env python3
"""The booting substrate an interactive SeedDesk VM is planned from.

`vm_test.py` is the acceptance harness: it boots a guest, drives a whole
desktop through it, and asserts. The Mutator's human-granted interactive VM
boots the same kind of guest for a person to look at instead, and the way a
SeedDesk guest is booted must not come to exist twice — a second copy of the
QEMU argument list, the provisioned cache identity, the SSH options, or the
guest's own installation would be a copy that drifts, and the first anyone
would hear of the drift is a VM that behaves unlike the one the gate proved.

So this module owns no boot facts of its own. Every constant and every helper
below is the harness's, reached by importing it, and what is added here is one
plan: given a cache directory and the artifacts an exact accepted or
diagnostic bundle produced, describe exactly how to boot that guest. The caller — the Mutator's
trusted VM controller, which runs outside every provider sandbox — executes
that description itself. The plan also stages the host-policy package, the checked test-only mode
fixture and isolated maintenance controller. These setup files come from this
harness; the bundle's runtime stays intact, and its mode-record version must
agree before a guest boots.

That distinction is deliberate. Nothing here starts QEMU, takes a slot, or
reaches a guest. The plan holds the cache entry's shared lock while validating
it and the prepared setup's publication lane while staging it. The separate
`prepare-fixtures` command compiles setup files during `make vm-build`, before
boot planning, in a pool-admitted job. This file is never installed, privileged
or left running, so reusing the harness creates no ambient service.

    python3 tests/vm/vm_substrate.py plan --overlay … --artifact-source … --qmp …
"""

from __future__ import annotations

from vm_acceptance import account_locations as locations

import argparse
from collections.abc import Callable
import contextlib
import json
import os
import shlex
from pathlib import Path
import sys
import traceback

sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

import vm_test  # noqa: E402
import runtime_assets  # noqa: E402
import runtime_snapshots  # noqa: E402
from vm_acceptance.guest import build_host_kernel_package  # noqa: E402
from vm_acceptance.guest_recipes import selected_guest_recipe  # noqa: E402
from vm_acceptance.core import HostUnavailable  # noqa: E402


# The one document version the Mutator's controller understands. Raise it when
# a field changes meaning; the controller refuses a plan it cannot read rather
# than booting something it has guessed at.
PLAN_SCHEMA = 3

# Stderr layout for `crates/seeddesk-mutator-backend/src/vm_controller/planning.rs`: message on line
# 1 (all older Mutators show), retry hint, this marker + JSON, then traceback.
# Checkout paths are written relative so they survive host-path stripping.
PLAN_FAILURE_MARKER = "SEEDDESK_VM_PLAN_FAILURE"
PLAN_FAILURE_SCHEMA = 1
RETRY_EXPECTED = "expected"
RETRY_NOT_EXPECTED = "not_expected"
RETRY_UNKNOWN = "unknown"

# Fixed screen grid for interactive VMs (unlike acceptance layers that defer to the guest driver):
# every pointer coordinate given to models uses this exact grid.
INTERACTIVE_WIDTH = 1280
INTERACTIVE_HEIGHT = 800

# How much memory and how many processors one interactive guest is given. The
# same as an acceptance guest: a slot is sized for exactly one of these, and an
# interactive VM must not quietly cost more of the host than the gate does.
INTERACTIVE_MEMORY_MB = 3072
INTERACTIVE_CPUS = vm_test.VM_SLOT_GUEST_CPUS
# The outer machine in a nested lab must have room for its own SeedDesk and
# the 3 GiB child its candidate Mutator starts. The child sees the nested-lab
# marker and keeps the ordinary dimensions; only the outer profile expands.
INTERACTIVE_NESTED_MEMORY_MB = 8192
INTERACTIVE_NESTED_CPUS = 4

GUEST_ARTIFACT_DIRECTORY = "/opt/seeddesk"
GUEST_PROJECT_ROOT = "/home/seedtest/SeedDesk"
GUEST_USER = "seedtest"

# Override the broker's 1-minute default to 1s so short interactive VM runs can measure frame rate;
# bounded and validated by the broker.
INTERACTIVE_PERFORMANCE_SNAPSHOT_SECONDS = 1
PERFORMANCE_SNAPSHOT_SECONDS_ENV = vm_test.PERFORMANCE_SNAPSHOT_SECONDS_ENV

# Release outputs whose medium/guest-install name differs from Cargo's; kept here so acceptance
# harness and guest installer stay in sync.
RENAMED_RELEASE_OUTPUTS = {
    "seeddesk_vm_wayland_probe": "seeddesk-wayland-probe",
    "seeddesk_vm_shutdown_probe": "seeddesk-shutdown-probe",
    "seeddesk_vm_mutator_seed": "seeddesk-mutator-seed",
}

REQUIRED_FAULT_ARTIFACTS = (
    "seeddesk-fault",
    "seeddeskctl-fault",
    "seeddesk-desktop-fault",
    "seeddesk-renderer-fault",
    "seeddesk-app-catalog-fault",
)

# Non-release files staged onto the guest: provider doubles (controller refuses launch without
# them), MCP probe, and session scripts.
REPOSITORY_MEDIUM_FILES = {
    "tests/vm/fake_codex.py": "fake-codex",
    "tests/vm/fake_claude.py": "fake-claude",
    "tests/vm/fake_mcp.py": "fake-mcp.py",
    "tests/vm/fake_provider_timing.py": "fake-provider-timing.py",
    "tests/vm/portal_client.py": "portal-client",
    "tests/vm/capture_marker.py": "capture_marker.py",
    "tests/vm/interactive_input.py": "interactive-input.py",
    "tests/vm/closed_gesture.py": "closed_gesture.py",
    "Makefile": "operational-Makefile",
    "scripts/account.mk": "operational-account.mk",
    "scripts/stop.sh": "operational-stop.sh",
    "src/locations.conf": "locations.conf",
    "scripts/crash-report.sh": "operational-crash-report.sh",
}


def application_ids(
    artifact_names: list[str], *, require_fault_twin: bool = False
) -> list[str]:
    """
    Return application IDs in a release directory from declared components and payloads.
    Excludes build tools sharing the `seeddesk-` prefix, desktop, broker, controller, and shared
    data.
    """
    identifiers = []
    for name in sorted(runtime_snapshots.declared_runtime_names(artifact_names)):
        if runtime_assets.names((name,)):
            continue
        if name in ("seeddesk", "seeddeskctl", "seeddesk-desktop", "seeddesk-renderer"):
            continue
        if name.endswith("-fault"):
            continue
        identifier = name[len("seeddesk-") :] if name.startswith("seeddesk-") else None
        if (
            identifier
            and vm_test.re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", identifier)
            and (
                not require_fault_twin
                or f"seeddesk-{identifier}-fault" in artifact_names
            )
        ):
            identifiers.append(identifier)
    return identifiers


def interactive_qemu_arguments(
    *,
    overlay: Path,
    artifact_source: Path,
    qmp: Path,
    port: int,
    serial: Path,
    width: int = INTERACTIVE_WIDTH,
    height: int = INTERACTIVE_HEIGHT,
    profile: str = "normal",
) -> list[str]:
    """
    Complete QEMU command for an interactive guest (1 display for normal; 2 for full, fault, nested)
    over the combined logical desktop.
    Attaches both absolute (positioned moves without visual feedback) and relative (pointer-grabbing
    apps where absolute moves do nothing) pointers.
    """
    if profile not in ("normal", "full", "vkms", "fault", "nested"):
        raise ValueError(f"unsupported interactive VM profile {profile!r}")
    nested_child = os.environ.get("SEEDDESK_MUTATOR_NESTED_VM") == "1"
    outer_nested = profile == "nested" and not nested_child
    kvm = Path("/dev/kvm")
    usable_kvm = kvm.is_char_device() and os.access(kvm, os.R_OK | os.W_OK)
    acceleration = (
        ["-cpu", "max", "-machine", "q35,accel=tcg,i8042=off"]
        if nested_child and not usable_kvm
        else ["-enable-kvm", "-cpu", "host", "-machine", "q35,accel=kvm,i8042=off"]
    )
    arguments = [
        "qemu-system-x86_64",
        *acceleration,
        "-m",
        str(INTERACTIVE_NESTED_MEMORY_MB if outer_nested else INTERACTIVE_MEMORY_MB),
        "-smp",
        str(INTERACTIVE_NESTED_CPUS if outer_nested else INTERACTIVE_CPUS),
        "-display",
        "none",
        "-drive",
        f"file={overlay},if=virtio,format=qcow2",
        "-netdev",
        f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
        "-device",
        "virtio-net-pci,netdev=net0",
        "-device",
        "qemu-xhci",
        "-device",
        vm_test.KEYBOARD_DEVICE,
        # Deliberately unbound to a display (unlike the relative device and acceptance guest):
        # positioning and clicks share this device to preserve event order (see
        # `vm_test.addressed_by_display`).
        # Absolute motion drives real hover/enter/leave without needing clicks.
        "-device",
        vm_test.ABSOLUTE_POINTER_DEVICE,
        "-serial",
        f"file:{serial}",
        "-qmp",
        f"unix:{qmp},server=on,wait=off",
        "-vga",
        "none",
        "-audiodev",
        "none,id=silent",
        "-device",
        "intel-hda",
        "-device",
        "hda-output,audiodev=silent",
    ]
    if profile != "vkms":
        arguments += [
            "-device",
            f"virtio-gpu-pci,id=display0,xres={width},yres={height}",
            # QEMU exposes this as a direct INPUT_PROP_DIRECT multitouch
            # device. The controller sends QMP mtt packets to this display;
            # the guest receives ordinary evdev frames and libinput touch.
            "-device",
            "virtio-multitouch-pci,id=seeddesk-touchscreen,display=display0,head=0",
            # Bound to display0 solely so QMP events target it explicitly instead of routing by
            # device kind.
            # Must be declared after display0 so that display exists first.
            "-device",
            vm_test.addressed_by_display(vm_test.RELATIVE_POINTER_DEVICE),
        ]
    if profile in ("full", "fault", "nested"):
        arguments += [
            "-device",
            f"virtio-gpu-pci,id=display1,xres={width},yres={height}",
        ]
    # Never expose the host VM cache to any profile (guests run as root and must not see the harness
    # private SSH key or guest host private key).
    # Placed last so earlier devices keep stable PCI addresses; guest runs staged files in place
    # (`runtime_setup_command`).
    arguments += [
        "-virtfs",
        f"local,path={artifact_source},mount_tag={vm_test.ARTIFACT_SHARE_TAG},"
        "security_model=none,readonly=on",
    ]
    return arguments


def interactive_medium(
    artifact_names: list[str], source_bundle: Path | None = None,
    *, host_package: Path, fixtures: dict[str, Path],
) -> list[dict]:
    medium = [
        {"artifact": name, "name": RENAMED_RELEASE_OUTPUTS.get(name, name)}
        for name in sorted(artifact_names) if name not in fixtures
    ]
    medium += [
        {"path": os.fspath(vm_test.ROOT / relative), "name": name}
        for relative, name in sorted(REPOSITORY_MEDIUM_FILES.items())
    ]
    medium += [{"path": os.fspath(path), "name": name} for name, path in sorted(fixtures.items())]
    medium.append({"path": os.fspath(host_package), "name": selected_guest_recipe().host_policy_filename})
    if source_bundle is not None:
        medium.append({"path": os.fspath(source_bundle), "name": "seeddesk-source.bundle"})
    return medium


def interactive_setup_command(
    cache_key: str,
    identifiers: list[str],
    *,
    revision: str | None = None,
    profile: str = "normal",
    include_fault_twins: bool | None = None,
    medium: str = "share",
    data_assets: tuple[str, ...] = (),
    include_mutator_seed: bool = False,
) -> str:
    """
    Install an accepted or diagnostic bundle (`medium`: 9p `"share"` or `"share-copied"`).
    Differs from the acceptance harness only by optional fault twins (`fault` profile) and 1s broker
    snapshots for bounded frame-rate measurement.
    """
    if include_fault_twins is None:
        include_fault_twins = profile == "fault"
    def setup(extra: str = "") -> str:
        return vm_test.runtime_setup_command(
            "vkms" if profile == "vkms" else "interactive",
            cache_key,
            tuple(identifiers),
            fault=include_fault_twins,
            performance_snapshot_seconds=INTERACTIVE_PERFORMANCE_SNAPSHOT_SECONDS,
            medium=medium,
            extra_setup=extra,
            mode_fixture_name="seeddesk-mode-fixture",
            data_assets=data_assets,
            include_mutator_seed=include_mutator_seed,
        )

    if revision is None:
        return setup()
    source_setup = (
        "sudo rm -rf /home/seedtest/SeedDesk; "
        "sudo runuser -u seedtest -- git clone -q /mnt/seeddesk-artifacts/seeddesk-source.bundle /home/seedtest/SeedDesk; "
        # Mutator creates worktrees from canonical's current branch; a detached HEAD cannot host a
        # nested Mutator chat, so attach `main` at `revision`.
        f"sudo runuser -u seedtest -- git -C /home/seedtest/SeedDesk checkout -q -B main {revision}; "
        f'test "$(sudo runuser -u seedtest -- git -C /home/seedtest/SeedDesk rev-parse HEAD)" = "{revision}"; '
    )
    nested_setup = ""
    if profile == "nested":
        nested_setup = (
            # Broker-launched applications receive a clean environment. Wrap
            # only the candidate Mutator so its own chat hosts know this is a
            # bounded nested lab and can use the outer exact artifact bundle.
            "test -x /opt/seeddesk/seeddesk-mutator; "
            # A shared guest's executable is a bind mount, which cannot be
            # renamed: the real one is mounted again under the new name.
            "if grep -q ' /opt/seeddesk/seeddesk-mutator ' /proc/self/mountinfo; then "
            "sudo umount /opt/seeddesk/seeddesk-mutator; "
            "sudo mv /opt/seeddesk/seeddesk-mutator /opt/seeddesk/seeddesk-mutator.real; "
            "sudo mount --bind -o ro /mnt/seeddesk-artifacts/seeddesk-mutator /opt/seeddesk/seeddesk-mutator.real; "
            "else sudo mv /opt/seeddesk/seeddesk-mutator /opt/seeddesk/seeddesk-mutator.real; fi; "
            "printf '%s\\n' '#!/bin/sh' "
            "'export SEEDDESK_MUTATOR_NESTED_VM=1' "
            f"'export SEEDDESK_MUTATOR_BOOTSTRAP_REVISION={revision}' "
            "'export SEEDDESK_MUTATOR_BOOTSTRAP_ARTIFACTS=/opt/seeddesk' "
            "'exec /opt/seeddesk/seeddesk-mutator.real \"$@\"' "
            "| sudo tee /opt/seeddesk/seeddesk-mutator >/dev/null; "
            "sudo chmod 0755 /opt/seeddesk/seeddesk-mutator; "
        )
    return setup(source_setup + nested_setup)


def interactive_launch_command(
    identifiers: list[str], *, profile: str = "normal"
) -> str:
    suffix = "-fault" if profile == "fault" else ""
    controller = f"{GUEST_ARTIFACT_DIRECTORY}/seeddeskctl"
    return vm_test.launch_command(
        f"{controller}{suffix}",
        f"{GUEST_ARTIFACT_DIRECTORY}/seeddesk{suffix}",
        f"{GUEST_ARTIFACT_DIRECTORY}/seeddesk-desktop{suffix}",
        tuple(identifiers),
        project_root=GUEST_PROJECT_ROOT,
    )


class SealedCacheInvalid(RuntimeError):
    """The sealed entry itself failed a check that reads it the same way again."""


def shared_entry_hold(cache_key: str, cache: Path):
    """Hold the entry's shared lock, or a no-op context on read-only cache views (cannot open lock
    files for writing; janitors lock on the writable cache).
    """
    if not os.access(cache, os.W_OK):
        return contextlib.nullcontext()
    return vm_test.provisioned_cache_entry_lock(
        cache_key, exclusive=False, cache=cache
    )


def plan_progress(phase: str) -> None:
    """A fixed phase name, retained with bounded stderr if planning stops."""
    print("SEEDDESK_VM_PLAN_PROGRESS " + json.dumps({"schema": 1, "phase": phase}),
          file=sys.stderr, flush=True)


def no_plan_progress(_phase: str) -> None:
    pass


def provisioned_cache(
    cache: Path, *, progress: Callable[[str], None] = no_plan_progress,
) -> tuple[str, Path, Path]:
    """
    Resolve the provisioned image from canonical's cache; reports missing images rather than
    triggering a ~30m `make vm-build` (`prepare-image`).
    Holds the entry's shared lock during validation so the cache janitor cannot take the exclusive
    lock and alter sealed-file timestamps mid-check.
    """
    selected_guest_recipe()
    progress("cache_identity")
    _, public_key = vm_test.ensure_ssh_key()
    host_public_key = vm_test.ensure_guest_host_key().public
    cache_key, identity = vm_test.cache_identity(public_key, host_public_key)
    image = cache / f"provisioned-{cache_key}.qcow2"
    manifest = cache / f"provisioned-{cache_key}.json"
    base = cache / selected_guest_recipe().base_image_name
    if not image.is_file() or not manifest.is_file():
        if os.environ.get("SEEDDESK_MUTATOR_NESTED_VM") == "1":
            raise SystemExit(
                "this lab runs inside a nested lab's guest, which has no provisioned VM image: "
                "the host's VM cache is not shared into lab guests, because it holds the private "
                "SSH key that every guest on that machine accepts. An acceptance gate run in this "
                "guest (make check) builds one here, which takes tens of minutes."
            )
        raise SystemExit(
            "no provisioned VM image matches this checkout's guest environment "
            f"({cache_key}). make vm-build prepares it on this machine."
        )
    # With the entry present, only the janitor's brief mark ever holds its
    # lock exclusively, so this waits as every acceptance attempt does.
    progress("cache_entry_lock")
    with shared_entry_hold(cache_key, cache):
        progress("cache_integrity")
        try:
            vm_test.validate_provisioned_image(image, manifest, base, cache_key, identity)
        except vm_test.CacheFileChanged:
            raise
        except RuntimeError as error:
            raise SealedCacheInvalid(str(error)) from error
    return cache_key, image, base


def slot_layout() -> dict:
    """Return shared VM forwarding-port ranges; `count` is a fixed port-range count, not concurrency
    capacity (decided by the Test Worker Pool).
    """
    return {
        "schema": PLAN_SCHEMA,
        "count": vm_test.VM_SLOT_MAXIMUM,
        "lock_path": os.fspath(vm_test.ensure_vm_slot_lock(vm_test.vm_slot_lock_path())),
        "port_base": vm_test.VM_SLOT_PORT_BASE,
        "port_span": vm_test.VM_SLOT_PORT_SPAN,
    }


def build_plan(arguments: argparse.Namespace) -> dict:
    progress = plan_progress if getattr(arguments, "progress", False) else no_plan_progress
    cache = Path(arguments.cache) if arguments.cache else vm_test.CACHE
    progress("ssh_key")
    key, public_key = vm_test.ensure_ssh_key()
    host_public_key = vm_test.ensure_guest_host_key().public
    progress("provisioned_cache")
    cache_key, provisioned, base = provisioned_cache(cache, progress=progress)
    artifacts = list(arguments.artifact or [])
    fault_runtime = all(name in artifacts for name in REQUIRED_FAULT_ARTIFACTS)
    if arguments.profile == "fault" and not fault_runtime:
        raise SystemExit(
            "the fault profile requires the diagnostic bundle's complete "
            "fault-instrumented root runtime"
        )
    identifiers = application_ids(
        artifacts,
        require_fault_twin=arguments.profile == "fault",
    )
    from vm_acceptance.lab_fixture import HOST_PACKAGE, stage as lab_fixtures
    progress("lab_fixtures")
    fixtures = lab_fixtures(
        vm_test.ROOT, arguments.revision,
        Path(arguments.fixture_root) if getattr(arguments, "fixture_root", None) else vm_test.ROOT,
        Path(arguments.overlay).parent / "lab-fixtures",
    )
    progress("host_package")
    host_package = fixtures.pop(HOST_PACKAGE)
    progress("medium_and_launch")
    return {
        "schema": PLAN_SCHEMA,
        "cache_key": cache_key,
        "provisioned_image": os.fspath(provisioned),
        "base_image": os.fspath(base),
        "cache_marker": vm_test.CACHE_MARKER,
        "ssh_key": os.fspath(key),
        "ssh_public_key": public_key.strip(),
        # The lab's client checks the guest against this key alone, under
        # `vm_test.GUEST_HOST_KEY_ALIAS`; its private half stays in the cache.
        "guest_host_public_key": host_public_key,
        "guest_host_key_alias": vm_test.GUEST_HOST_KEY_ALIAS,
        "guest_user": selected_guest_recipe().user,
        "viewport": {"width": INTERACTIVE_WIDTH, "height": INTERACTIVE_HEIGHT},
        "slot": slot_layout(),
        "applications": identifiers,
        "medium": interactive_medium(
            artifacts, Path(arguments.source_bundle), host_package=host_package, fixtures=fixtures
        ),
        "qemu": interactive_qemu_arguments(
            overlay=Path(arguments.overlay),
            artifact_source=Path(arguments.artifact_source),
            qmp=Path(arguments.qmp),
            port=arguments.port,
            serial=Path(arguments.serial),
            profile=arguments.profile,
        ),
        "setup_command": interactive_setup_command(
            cache_key,
            identifiers,
            revision=arguments.revision,
            profile=arguments.profile,
            include_fault_twins=(
                arguments.profile == "fault"
                or (arguments.profile == "nested" and fault_runtime)
            ),
            medium="share",
            data_assets=runtime_assets.names(artifacts),
            include_mutator_seed="seeddesk_vm_mutator_seed" in artifacts,
        ),
        "launch_command": interactive_launch_command(
            identifiers, profile=arguments.profile
        ),
        "performance_directory": locations.resolve("PERFORMANCE_DIRECTORY"),
        "source_root": GUEST_PROJECT_ROOT,
    }


def relative_to_checkout(text: str) -> str:
    return text.replace(os.fspath(vm_test.ROOT) + os.sep, "")


def plan_failure_summary(error: Exception) -> dict[str, object]:

    compared = None
    if isinstance(error, vm_test.CacheFileChanged):
        compared = error.compared()
        compared["path"] = relative_to_checkout(os.fspath(error.path))
        if error.retry_expected:
            retry = RETRY_EXPECTED
            reason = (
                "the shared VM cache changed while this boot validated it, in a way "
                "that leaves the sealed image as it was"
            )
        else:
            retry = RETRY_NOT_EXPECTED
            reason = (
                "the sealed cache file itself was rewritten, and validating again "
                "reads the same rewritten file"
            )
    elif isinstance(error, SealedCacheInvalid):
        retry = RETRY_NOT_EXPECTED
        reason = (
            "the sealed cache entry itself fails this check, and validating again "
            "reads it unchanged until the repair the message names is done"
        )
    else:
        retry = RETRY_UNKNOWN
        reason = "nothing about this failure says whether it was transient"
    return {
        "schema": PLAN_FAILURE_SCHEMA,
        "message": relative_to_checkout(str(error)),
        "exception": type(error).__name__,
        "retry": retry,
        "retry_reason": reason,
        "compared": compared,
    }


def report_plan_failure(error: Exception, stream) -> None:

    summary = plan_failure_summary(error)
    advice = {
        RETRY_EXPECTED: "Booting again is expected to work",
        RETRY_NOT_EXPECTED: "Booting again is not expected to help",
        RETRY_UNKNOWN: "It is not known whether booting again helps",
    }[summary["retry"]]
    stream.write(f"{summary['message']}\n")
    stream.write(f"{advice}: {summary['retry_reason']}.\n")
    stream.write(f"{PLAN_FAILURE_MARKER} {json.dumps(summary, sort_keys=True)}\n")
    stream.write(
        relative_to_checkout("".join(traceback.format_exception(error)))
    )
    stream.flush()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan", help="describe one interactive guest boot")
    plan.add_argument(
        "--progress", action="store_true",
        help="write fixed planning phases to stderr while the plan is computed",
    )
    plan.add_argument("--cache", default=None)
    plan.add_argument("--fixture-root", help="checkout whose make vm-build prepared the setup files")
    plan.add_argument("--overlay", required=True)
    # The directory the launcher staged, which the guest reads over 9p.
    plan.add_argument("--artifact-source", required=True)
    plan.add_argument("--qmp", required=True)
    plan.add_argument("--serial", required=True)
    plan.add_argument("--port", type=int, required=True)
    plan.add_argument("--source-bundle", required=True)
    plan.add_argument("--revision", required=True)
    plan.add_argument(
        "--profile",
        choices=("normal", "full", "vkms", "fault", "nested"),
        default="normal",
    )
    plan.add_argument(
        "--artifact",
        action="append",
        default=[],
        help="one release output file name the chat's exact VM bundle produced",
    )
    commands.add_parser(
        "slots",
        help="the shared VM acceptance slot layout, without touching the cache",
    )
    commands.add_parser(
        "prepare-fixtures", help="build the separate lab setup files before boot planning",
    )
    commands.add_parser(
        "prepare-image", help="provision this machine's guest image unless it stands, before boot planning",
    )
    arguments = parser.parse_args(argv)
    if arguments.command == "prepare-image":
        # A gate provisions the image of the machine each VM job ran on, which
        # need not be the one a lab boots on. A standing image is validated.
        selected_guest_recipe()
        vm_test.ProvisionedImageSession(("mutator",)).close()
        return 0
    if arguments.command == "prepare-fixtures":
        from vm_acceptance.lab_fixture import prepare
        prepare(vm_test.ROOT)
        return 0
    if arguments.command == "slots":
        # Deliberately cheap: taking a slot must not first read a gigabyte of
        # provisioned image, and a run that never gets a slot must not have.
        json.dump(slot_layout(), sys.stdout, sort_keys=True)
        sys.stdout.write("\n")
        return 0
    if arguments.command == "plan":
        try:
            # The plan is the only thing on standard output; whatever the
            # harness prints while it is computed goes to standard error.
            with contextlib.redirect_stdout(sys.stderr):
                plan = build_plan(arguments)
        except (Exception, HostUnavailable) as error:
            report_plan_failure(error, sys.stderr)
            return 1
        if arguments.progress:
            plan_progress("plan_ready")
        json.dump(plan, sys.stdout, sort_keys=True)
        sys.stdout.write("\n")
        return 0
    raise SystemExit(f"unknown command {arguments.command!r}")


if __name__ == "__main__":
    raise SystemExit(main())
