from __future__ import annotations

from . import account_locations as locations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
import json
import os
import shlex
import time

ROOT = Path(__file__).resolve().parents[3]

def copy_installed_executable(source: str, target: str) -> str:
    """Shell command to copy an installed SeedDesk executable: its build identity is stamped inside
    the image, so appending bytes later changes its content address while keeping the installed
    build identity.
    """
    return f"cp {shlex.quote(source)} {shlex.quote(target)}"


@dataclass(frozen=True)
class Clock:

    monotonic: Callable[[], float]
    sleep: Callable[[float], None]


#: Translates wall clock to counted harness time (wall minus lost execution share via
#: guest_time.GuestTime when installed by count_guest_time; None uses raw wall time).
_COUNTED = None


def count_guest_time(counted):
    global _COUNTED
    previous, _COUNTED = _COUNTED, counted
    return previous


def _system_monotonic() -> float:
    wall = time.monotonic()
    counted = _COUNTED
    return wall if counted is None else counted.at(wall)


def _system_sleep(seconds: float) -> None:
    time.sleep(seconds)


SYSTEM_CLOCK = Clock(_system_monotonic, _system_sleep)
# 1280x800 screendumps normally finish in <1s, but loaded display workers finished >10s late;
# operation budgets bound waits inside operations, while this fallback applies outside one
# (operation.event_seconds).
SCREENDUMP_READY_SECONDS = 10.0
SCREENDUMP_READY_POLL_SECONDS = 0.02


CACHE = ROOT / "tests/vm/cache"
#: Per-machine SSH key pair in CACHE authorized by provisioned images; renamed from id_ed25519 (kept
#: for older checkouts) when nested labs stopped receiving CACHE because guest root could read the
#: old key.
SSH_KEY_NAME = "harness_ed25519"
#: Shared guest SSH host key in CACHE delivered via cloud-init seed disk (never over network) to
#: authenticate locally provisioned guests on forwarded ports; nested lab guests never receive
#: CACHE.
GUEST_HOST_KEY_NAME = "guest_host_ed25519"
#: The name every client checks a guest's host key under, whichever port the guest is forwarded to.
GUEST_HOST_KEY_ALIAS = "seeddesk-vm-guest"


def guest_known_hosts_line(host_public_key: str) -> str:

    fields = host_public_key.strip().split()
    if len(fields) < 2 or fields[0] != "ssh-ed25519":
        raise ValueError("the guests' SSH host key must be one Ed25519 public key")
    return f"{GUEST_HOST_KEY_ALIAS} {fields[0]} {fields[1]}\n"


def write_guest_known_hosts(path: Path, host_public_key: str) -> Path:

    import atomic_file

    atomic_file.write_text(path, guest_known_hosts_line(host_public_key), encoding="utf-8")
    return path


def guest_host_key_options(known_hosts: Path) -> list[str]:

    return [
        "-o", "StrictHostKeyChecking=yes",
        "-o", f"HostKeyAlias={GUEST_HOST_KEY_ALIAS}",
        "-o", f"UserKnownHostsFile={known_hosts}",
        "-o", "GlobalKnownHostsFile=/dev/null",
    ]


#: Env var set by SDScheduler for every job, pointing into the writable <work>/stores bind mount;
#: component-store env vars reach build jobs only (test_job_runner.job_environment), never VM jobs.
GIVEN_STORE_ENVIRONMENT = "SEEDDESK_COMPILER_CACHE"


def private_clone(root: Path = ROOT) -> bool:
    """Whether `root` is a diagnostic's private clone, which is removed once its session ends."""
    return (root / ".git/seeddesk-scheduler-diagnostic.json").is_file() and root.parents[1].name == "scheduler-sources"


def given_stores(environment: Mapping[str, str] | None = None) -> Path | None:
    named = (os.environ if environment is None else environment).get(GIVEN_STORE_ENVIRONMENT, "")
    return Path(named).parent if os.path.isabs(named) else None


def uses_failure_stores(root, environment=None):
    values = os.environ if environment is None else environment
    return values.get("SEEDDESK_VM_DIAGNOSTIC_STORES") == "1" or private_clone(root)


def failure_store(root: Path = ROOT, environment: Mapping[str, str] | None = None) -> Path:
    """Store diagnostic VM failures under worker stores across runs/checkout reuse (ordinary gates
    use the checkout); missing diagnostic stores refuse VM runs at startup while still allowing
    harness imports for recipe probes.
    """
    if not uses_failure_stores(root, environment):
        return root / "tests/vm/artifacts"
    stores = given_stores(environment)
    if stores is not None:
        return stores / "vm-failures"
    if private_clone(root):
        return root.parents[2] / "stores/vm-failures"
    return root / "tests/vm/artifacts"  # Import only; failure_store_refusal prevents a run here.


def failure_store_refusal(root: Path = ROOT, environment: Mapping[str, str] | None = None) -> str | None:
    """Pre-flight check returning a refusal reason if diagnostic failure stores are missing,
    unnamed, or read-only, avoiding booting a guest only to fail minutes later or lose failure
    artifacts.
    """
    if not uses_failure_stores(root, environment):
        return None
    stores = given_stores(environment)
    if stores is None:
        return ("this diagnostic's VM run was named no stores to keep its failed runs in (its job's "
                f"{GIVEN_STORE_ENVIRONMENT} names the machine's stores and is not an absolute path here)")
    if not stores.is_dir() or not os.access(stores, os.W_OK):
        return (f"this diagnostic's failed VM runs belong in {stores}, the stores the scheduler gave this job, "
                "but that directory is missing or cannot be written here")
    return None


ARTIFACTS = failure_store()
USES_FAILURE_STORES = uses_failure_stores(ROOT)
PROVISIONED_CACHE_RETAINED_PAIRS = 4
PROVISIONED_CACHE_LOCK_NAME = "provisioned.lock"
PROVISIONED_CACHE_TURNSTILE_NAME = "provisioned.turnstile"
# New lock acquisitions serialize through a short-lived turnstile so readers cannot starve a queued
# cache-miss builder waiting for an exclusive lock; contention is polled to report wait reasons and
# bound hangs.
PROVISIONED_CACHE_LOCK_POLL_SECONDS = 0.25
PROVISIONED_CACHE_LOCK_REPORT_SECONDS = 30.0
MAX_RETAINED_PPM_BYTES = 64 * 1024 * 1024
GUEST_DISK_SIZE = "16G"
CACHE_SCHEMA = 6
# Only for proof hashing; never installed as an authorized guest key.
PROOF_PUBLIC_KEY = "ssh-ed25519 SeedDesk-VM-proof-placeholder-v1"
CACHE_MARKER = "/etc/seeddesk-vm-cache-key"
CACHE_READY_MARKER = "/run/seeddesk-cache-ready"
CACHE_FAILURE_MARKER = "/run/seeddesk-cache-failed"
HOST_DESKTOP_VT = 6
HOST_DESKTOP_TTY = f"tty{HOST_DESKTOP_VT}"
HOST_DESKTOP_SWITCH_KEY = f"ctrl-alt-f{HOST_DESKTOP_VT}"
HOST_DESKTOP_SERVICE = "seeddesk-host-desktop.service"
HOST_DESKTOP_WRAPPER = "/usr/local/libexec/seeddesk-test-host-desktop"
HOST_DESKTOP_LOG = "/tmp/seeddesk-host-weston.log"
HOST_COLLISION_WRAPPER = "/usr/local/libexec/seeddesk-test-collision-desktop"
HOST_COLLISION_SOCKET = "seeddesk-collision-wayland"
HOST_COLLISION_LOG = "/tmp/seeddesk-collision-weston.log"
HOST_SESSION_RECORD = locations.resolve("HOST_SESSION_RECORD_PATH")
HOST_DESKTOP_ACTIVE_COMMAND = (
    f'test "$(cat /sys/class/tty/tty0/active)" = {HOST_DESKTOP_TTY}'
)
HOST_DESKTOP_STOP_MESSAGE = (
    "SeedDesk's login ended; its console opener returns to the parallel host session, "
    "or the display manager shows its login screen."
)
# Baseline 15m install budget for one guest fetching GUEST_PACKAGES over user-mode networking
# (measured 2-9m quiet, 8-23m busy in tests/vm/cache/builder-status/). Dilated by
# provisioning.cache_provisioning_budget (~2.5h default, lowered via SEEDDESK_BUDGET_DILATION);
# cloud-init failures abort early via CACHE_FAILURE_MARKER.
CACHE_PROVISIONING_SECONDS = 15 * 60
# Baseline 30m budget for non-install builder steps (startup, validation, sealing, publication);
# waiters add it to cache_provisioning_budget so they never time out before the builder. Cache hits
# use keyed locks and skip this queue.
CACHE_BUILD_FINISHING_SECONDS = 30.0 * 60.0
# Env var pointing sandboxed runs to the single shared VM slot file across canonical, Mutator
# worktrees, and merge-manager checkouts, making slot reservations repository-wide.
VM_LOCK_PATH_ENV = "SEEDDESK_VALIDATION_VM_LOCK"
BACKGROUND_WORK_MINIMUM_NICE_ENV = "SEEDDESK_BACKGROUND_WORK_MINIMUM_NICE"
BACKGROUND_WORK_CPU_IDLE_ENV = "SEEDDESK_BACKGROUND_WORK_CPU_IDLE"
BACKGROUND_WORK_ALLOWED_CPUS_ENV = "SEEDDESK_BACKGROUND_WORK_ALLOWED_CPUS"
BACKGROUND_WORK_CONTROL_GROUP = Path(
    "/sys/fs/cgroup/seeddesk-background-work.service"
)
VM_SLOT_GUEST_CPUS = 2
# Number of 1-byte forwarding port ranges in the shared slot file (not concurrency capacity, which
# Test Worker Pool controls). Must stay in sync with MAX_VM_SLOT_COUNT in src/vm_slots.rs for the
# interactive VM lab.
VM_SLOT_MAXIMUM = 64
VM_SLOT_POLL_INTERVAL = 1.0
VM_SLOT_REPORT_SECONDS = 30.0
# Port range starts at 21000—deliberately below the kernel ephemeral range—so unrelated outgoing
# connections cannot steal a port between probe and QEMU bind; exclusive 64-port spans prevent
# cross-run collisions.
VM_SLOT_PORT_BASE = 21000
VM_SLOT_PORT_SPAN = 64
# Retry budget for host-descheduled guests under a full VM pool; restricted strictly to journal
# polling and explicitly idempotent reads because commands with side effects remain single-shot.
READ_ONLY_TRANSPORT_RETRY_SECONDS = 120.0
# Covers Xwayland client scheduling starvation (a 5s wait timed out during catalog builds even after
# compositor cursor motion, because the compositor re-offers retained motion each loop turn).
# Dropped or swallowed events still fail.
X_CLIENT_INPUT_EVENT_SECONDS = 120.0
# Client exit markers precede async desktop disconnect handling; since only one interactive portal
# chooser is allowed (Refusal::Limit), waiting here prevents the next phase from failing with a
# misleading document-store refusal.
PORTAL_SURFACE_RETIREMENT_SECONDS = READ_ONLY_TRANSPORT_RETRY_SECONDS
SSH_TRANSPORT_RETRY_INTERVAL_SECONDS = 1.0
# Mirrors the build recipe and broker requirement: Ubuntu Noble's 23.2.6 predates
# linux-drm-syncobj-v1 and cannot signal when an X11 client finishes drawing.
X_SERVER_VERSION = "24.1.15"
# The SeedDesk behavior added to that exact upstream release. An unmodified
# same-version Xwayland loses standard X11 cursor names at its Wayland edge.
X_SERVER_BUILD = "SeedDesk managed Xwayland cursor shapes 1, client handoff 1"
INSTALLED_X_SERVER = locations.resolve("X_SERVER_PATH")
GUEST_X_SERVER = "/opt/seeddesk/Xwayland"
# Overrides the broker's 1-minute live-desktop snapshot cadence through the guest's account-fixture
# drop-in for fast VM observations.
PERFORMANCE_SNAPSHOT_SECONDS_ENV = "SEEDDESK_PERFORMANCE_SNAPSHOT_SECONDS"
PERFORMANCE_SNAPSHOT_DROP_IN = (
    "/home/seedtest/.local/share/seeddesk/runtime/vm-capture-cadence"
)
# Every path component of the installed server must have its expected owner, a
# real directory or file, and unwritable by group and other along its whole
# length. The broker refuses to start a server whose path is anything else.
INSTALLED_X_SERVER_PATH_COMPONENTS = (
    "/", "/home", "/home/seedtest", "/home/seedtest/.local",
    "/home/seedtest/.local/share", "/home/seedtest/.local/share/seeddesk",
    locations.resolve("PRIVATE_ROOT"),
    locations.resolve("ARTIFACT_DIRECTORY"),
    locations.resolve("X_SERVER_DIRECTORY"),
    INSTALLED_X_SERVER,
)
# Decoy binaries placed where distro Xwayland usually lives (guests ship none), so executing one
# proves SeedDesk improperly fell back to a system X server.
X_SERVER_DECOYS = ("/usr/bin/Xwayland", "/usr/local/bin/Xwayland")
X_SERVER_DECOY_MARKER = "/tmp/seeddesk-system-x-server-decoy-ran"
# The accent each Mutator backend is drawn in: Backend::accent draws Original's
# `mutator.models` roles, read here from the copy the theme writes for this
# harness, so a deliberate edit of Original reaches these checks.
# fixture-dependency: tests/vm/vm_acceptance/original_theme.json
_MODEL_ROLES = json.loads(
    Path(__file__).with_name("original_theme.json").read_text(encoding="utf-8")
)["mutator"]["palette"]["models"]
BACKEND_ACCENTS = {
    backend: tuple(int(_MODEL_ROLES[backend][at : at + 2], 16) for at in (1, 3, 5))
    for backend in ("codex", "claude", "gemini")
}
# Every model the Mutator knows, read from the one catalog the Mutator itself
# is built from, so a model change is an edit to that file alone.
AGENT_MODEL_CATALOG = json.loads(
    (Path(__file__).resolve().parents[3] / "src" / "agent_models.json").read_text(encoding="utf-8")
)


def _model_variant(key: str) -> str:
    """The Rust variant, and picker click target, build.rs spells a key as."""
    return "".join(word[:1].upper() + word[1:] for word in key.split("-"))


_CATALOGUED = {model["key"]: model for model in AGENT_MODEL_CATALOG["models"]}
_OFFERED = [_CATALOGUED[key] for row in AGENT_MODEL_CATALOG["picker"] for key in row["models"]]


def _context_key(model: dict) -> str:
    effort = model.get("codex_reasoning_effort")
    program = model.get("codex_access_program")
    return (
        f"{model['backend']}:{model['provider_id']}"
        + (f"-{effort}" if effort else "")
        + (f"-{program}" if program else "")
    )


# Catalogued picker options in picker order keyed by diagnostic identity (account eligibility comes
# from the live picker diagnostic); MODEL_PROVIDER_IDS gives CLI aliases and MODEL_RATES gives
# per-million-token pricing.
AGENT_MODELS = {_context_key(model): (model["backend"], _model_variant(model["key"])) for model in _OFFERED}
MODEL_PROVIDER_IDS = {_context_key(model): model["provider_id"] for model in _OFFERED}
MODEL_RATES = {_context_key(model): model.get("rates") for model in _OFFERED}


def _offered(preferred: str, backend: str) -> str:
    if preferred in AGENT_MODELS:
        return preferred
    return next(key for key, (offered_backend, _) in AGENT_MODELS.items() if offered_backend == backend)


CODEX_CHAT_MODEL = _offered("codex:gpt-6-astra", "codex")
CLAUDE_CHAT_MODEL = _offered("claude:claude-sonnet-5", "claude")
# Covers Git worktree creation/init before provider readiness under busy gates (observed healthy
# creation took 15.6s, flaking a 15s deadline); callers still poll for created/ready records.
MUTATOR_CHAT_START_TIMEOUT_SECONDS = 30
# Raised from 30s after the 256-call provider-activity fixture reached 202 completed calls under
# load; waits still require exact journal outcomes.
MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS = 60
# The fake Codex turn which exercises provider activity end to end. These
# values mirror fake_codex.py: the VM layer independently reads what that
# process executed, what the Mutator journaled, and what the window drew.
PROVIDER_ACTIVITY_TRIGGER = "Show provider activity"
PROVIDER_ACTIVITY_BEFORE = "I will run the visible fixture command now."
PROVIDER_ACTIVITY_AFTER = "The visible fixture command has finished."
PROVIDER_ACTIVITY_LINES = tuple(
    f"provider-activity-line-{line:02d}" for line in range(1, 19)
)
PROVIDER_ACTIVITY_MARKER = "/tmp/seeddesk-provider-activity-command"
PROVIDER_ACTIVITY_CALLS = 256
# The fake Codex process holds these two modes' first answer after one chunk,
# using paths inside its private mount namespace. The test releases that
# bounded fixture fence only after the chunk is visible end to end.
CODEX_STREAM_FENCE_MESSAGES = frozenset(("Hi", "Smoke"))
CODEX_STREAM_FENCE_HELD = "/tmp/seeddesk-fake-codex-stream-held"
CODEX_STREAM_FENCE_RELEASE = "/tmp/seeddesk-fake-codex-stream-release"
# Allows 256 synchronously durable start/completion call records to finish on low-priority gates
# (healthy runs reached 204/256 at the old 30s deadline) without widening
# MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS.
PROVIDER_ACTIVITY_TURN_TIMEOUT_SECONDS = 120
# Must outlast CHAT_HOST_RECOVERY_RETRY_MAX rather than one poll: under load the isolated chat host
# hit mutator_chat_host_snapshot_unreachable at 3.3s and recovered at 12.1s (failing a 10s wait).
MUTATOR_CHAT_SPEND_TIMEOUT_SECONDS = 60
# This focused layer makes a bounded interaction measurement over a few
# seconds, so its broker records one-second snapshots. Other modes retain the
# ordinary minute cadence.
MUTATOR_PERFORMANCE_INTERVAL_SECONDS = 1
# Retries independent 2.5s samples up to 120s without relaxing per-sample frame budgets: loaded
# hosts exhausted 30s due to 24-35ms compositor scheduling delays (Mutator paint <2ms). Structural
# failures still abort immediately.
EXPANDED_TRANSCRIPT_SAMPLE_SECONDS = 2.5
EXPANDED_TRANSCRIPT_SAMPLE_DEADLINE_SECONDS = 120.0


_RECIPE_CONSTANTS = (
    "IMAGE_URL",
    "IMAGE_SHA256",
    "APT_SNAPSHOT",
    "GUEST_ACCOUNT_PASSWORD",
    "FILE_EXPLORER_GUEST_PACKAGES",
    "RESTART_GUEST_PACKAGES",
    "FILE_EXPLORER_PACKAGE_ARTIFACTS",
    "FILE_CHOOSER_GUEST_PACKAGES",
    "FILE_CHOOSER_PACKAGE_ARTIFACTS",
    "WINDOW_INPUT_GUEST_PACKAGES",
    "GUEST_PACKAGES",
    "WINDOW_CHROME_URL",
    "WINDOW_CHROME_SHA256",
)


def __getattr__(name):
    if name in _RECIPE_CONSTANTS:
        raise AttributeError(f"{name} is a removed Ubuntu compatibility constant; read the selected GuestRecipe")
    raise AttributeError(name)
