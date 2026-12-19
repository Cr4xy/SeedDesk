from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
import shlex
from typing import Protocol


class PackageQueries(Protocol):

    def installed(self, package: str) -> str: ...
    def listed(self, package: str) -> str: ...
    def describe(self, package: str) -> str: ...
    def files(self, package: str) -> str: ...
    def owner(self, path: str) -> str: ...
    def ownership_line(self, package: str, path: str) -> str: ...


@dataclass(frozen=True)
class PackageFixture:
    package: str
    executable: str


@dataclass(frozen=True)
class SystemBusService:
    unit: str
    service: str
    path: str
    interface: str
    user: str


@dataclass(frozen=True)
class PrintingFacts:
    services: tuple[str, ...]
    stop_services: tuple[str, ...]
    restore_services: tuple[str, ...]
    polkit_rules_directory: str
    # Where the scheduler's debug log goes: its own file, or the journal of
    # the named unit where the distribution sets `ErrorLog syslog`.
    scheduler_log: str = "/var/log/cups/error_log"


@dataclass(frozen=True)
class NetworkFacts:
    daemon_candidates: tuple[str, ...]
    polkit_rules_directory: str
    masked_services: tuple[str, ...] = ("NetworkManager.service", "dbus-org.freedesktop.NetworkManager.service", "NetworkManager-wait-online.service",
                                        "NetworkManager-dispatcher.service", "dbus-org.freedesktop.nm-dispatcher.service")
    netplan_generator_candidates: tuple[str, ...] = ()


SSHD_CONFIG = "/etc/ssh/sshd_config"


def sshd_harness_policy_command(config: str = SSHD_CONFIG) -> str:
    """
    OpenSSH 9.8+ PerSourcePenalties locks out 10.0.2.2 for up to 10 min once 15 s accrue (1
    s/unauth, 10 s/LoginGraceTime overrun; ~5 s per passing boot, 6 starved looks exceed it).
    Prepend only if sshd accepts it (first value wins over drop-ins; unknown options prevent
    startup) and drain output for pipefail.
    """
    quoted = shlex.quote(config)
    return f"""sshd_binary=$(command -v sshd || echo /usr/sbin/sshd)
"$sshd_binary" -f {quoted} -t
if "$sshd_binary" -f {quoted} -t -o PerSourcePenalties=no 2>/dev/null; then
  grep -qixF 'PerSourcePenalties no' {quoted} || sed -i '1i PerSourcePenalties no' {quoted}
  if command -v restorecon >/dev/null; then restorecon {quoted}; fi
  effective=$("$sshd_binary" -f {quoted} -T)
  printf '%s\\n' "$effective" | grep -ix 'persourcepenalties no' >/dev/null
fi"""


#: Loopback SSH is reachable by any local account and the repo test password grants sudo root, so
#: password auth must stay off.
#: Named 00-* to sort before distro/cloud-init drop-ins (50-cloud-init.conf, 50-redhat.conf,
#: 60-cloudimg-settings.conf, 99-archlinux.conf) since sshd keeps the first value.
SSHD_LOGIN_DROP_IN = "/etc/ssh/sshd_config.d/00-seeddesk-harness.conf"
SSHD_LOGIN_DROP_IN_TEXT = (
    "# The harness logs in with its own key only: no password, on any guest.\n"
    "PasswordAuthentication no\n"
    "KbdInteractiveAuthentication no\n"
)


@dataclass(frozen=True)
class GuestHostKey:
    """The SSH host key pair every guest presents (`configuration.GUEST_HOST_KEY_NAME`).

    `private` is the OpenSSH private key text and `public` its `ssh-ed25519 …` line.
    """

    private: str
    public: str


#: What a recipe's cache-identity template states for the host key: the identity names the real public half
#: separately (`provisioning.cache_identity`), and the private half belongs to no identity.
GUEST_HOST_KEY_TEMPLATE = GuestHostKey(private="GUEST_HOST_PRIVATE_KEY\n", public="GUEST_HOST_PUBLIC_KEY")


@dataclass(frozen=True)
class BaseInstaller:
    """
    Installer boot writing a base disk from pinned kernel/initrd, read-only medium, empty disk, and
    NoCloud seed.
    Waits over SSH for ready/failure, seals the disk with packages, and drops medium (needed only on
    rebuild).
    """

    medium: Path
    kernel: Path
    initrd: Path
    command_line: str
    disk_size: str
    user_data: Callable[[str, GuestHostKey], str]
    netdev: Callable[[int], str]
    packages: tuple[dict[str, object], ...]
    store_log: Path


def cloud_init_host_keys(host_key: GuestHostKey | None) -> dict[str, object]:
    key = GUEST_HOST_KEY_TEMPLATE if host_key is None else host_key
    return {
        "ssh_deletekeys": True,
        "ssh_genkeytypes": [],
        "ssh_keys": {
            "ed25519_private": key.private if key.private.endswith("\n") else key.private + "\n",
            "ed25519_public": key.public.strip(),
        },
    }


SSHD_LOGIN_FACT = "sshd-login"
#: Exactly what sshd's effective configuration (`sshd -T`, which prints lower-case names and values) must say.
SSHD_REFUSED_LOGINS = ("kbdinteractiveauthentication no", "passwordauthentication no")


def sshd_login_fact_command() -> str:
    """Queries sshd -T (effective config, catching un-included or overridden drop-ins) as test user
    and drains all output to avoid closed-pipe failures.
    """
    return ("sudo sshd -T | grep -iE '^(passwordauthentication|kbdinteractiveauthentication) ' "
            f"| sed 's/^/{SSHD_LOGIN_FACT} /'")


def require_sshd_refuses_passwords(values: list[str]) -> None:
    from .core import require

    observed = sorted(value.strip().lower() for value in values)
    require(
        observed == list(SSHD_REFUSED_LOGINS),
        f"the guest's sshd does not refuse password logins (its effective settings are {observed!r}): any "
        "local account could log in with the test account's published password",
        f"make the guest recipe write {SSHD_LOGIN_DROP_IN} where its sshd_config includes sshd_config.d "
        "before anything else sets these options, then rebuild its guest cache",
        sshd_login_fact_command(),
    )


def discover_guest_executable(guest, candidates: tuple[str, ...]) -> str:
    """Runs the root-owned symlink walk inside the guest with all candidates so an unsafe preferred
    path fails rather than falling back silently.
    """
    if not candidates:
        raise ValueError("the guest recipe supplied no executable candidates")
    result = guest.ssh(shlex.join((
        "/opt/seeddesk/seeddesk-wayland-probe", "--resolve-system-executable", *candidates,
    )))
    path = result.stdout.strip()
    if (result.returncode != 0 or not path or "\n" in path
            or not PurePosixPath(path).is_absolute()):
        raise RuntimeError("the trusted guest executable probe returned no exact absolute path")
    return path
