from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass, replace
import json
from pathlib import Path
import shlex
from typing import ClassVar

import host_requirements
from . import account_locations as locations
from . import package_store as transport
from .guest_facts import (
    GuestHostKey, NetworkFacts, PackageFixture, SSHD_LOGIN_DROP_IN, SSHD_LOGIN_DROP_IN_TEXT,
    SSHD_LOGIN_FACT, SystemBusService, cloud_init_host_keys, require_sshd_refuses_passwords,
    sshd_login_fact_command,
)

# Pin an actual Chromium browser independently of Ubuntu's snap launcher.
WINDOW_CHROME_URL = "https://storage.googleapis.com/chrome-for-testing-public/145.0.7632.117/linux64/chrome-linux64.zip"
WINDOW_CHROME_SHA256 = "b373fbc7cc71922082febe41fe413e02bb6c4ae31b6b6626ddb2c764289ef15d"

COMMON_SYSTEM_BUS_SERVICES: tuple[SystemBusService, ...] = (
    SystemBusService("udisks2.service", "org.freedesktop.UDisks2",
                     "/org/freedesktop/UDisks2/Manager", "org.freedesktop.UDisks2.Manager", "root"),
    SystemBusService("polkit.service", "org.freedesktop.PolicyKit1",
                     "/org/freedesktop/PolicyKit1/Authority", "org.freedesktop.PolicyKit1.Authority", "polkitd"),
)


def guest_requirements_root() -> Path:
    from .configuration import ROOT
    return ROOT


def guest_profile(name: str):
    return host_requirements.load(guest_requirements_root(), profile=name)


def check_current_host_plan(
    plan, capture_host_fn, error_types: tuple[type[BaseException], ...], label: str, verify_command: str
) -> None:
    from .core import HostUnavailable
    try:
        plan.require_same_host(capture_host_fn())
    except error_types as error:
        raise HostUnavailable(
            f"{label} acceptance guest is no longer compatible with this host: {error}. "
            f"Repair: resolve a new guest after completing the host update. Verify: {verify_command}"
        ) from error


def resolve_guest_identity(
    resolve_plan, *, unavailable_cls: type[BaseException],
    error_types: tuple[type[BaseException], ...], failure_template: str,
) -> tuple[str, dict[str, object]]:
    from .core import HostUnavailable
    try:
        plan = resolve_plan()
        return plan.vm_image, plan.image_identity_document()
    except unavailable_cls as error:
        raise HostUnavailable(str(error)) from error
    except error_types as error:
        raise HostUnavailable(failure_template.format(error=error)) from error


def guest_netdev_command(port: int, command: list[str], *, restrict: bool = False) -> str:
    prefix = "user,id=net0,restrict=on," if restrict else "user,id=net0,"
    return f"{prefix}hostfwd=tcp:127.0.0.1:{port}-:22,{transport.guestfwd_rule(command)}"


def build_guest_host_policy(profile_name: str, user: str, uid: int, directory: Path) -> Path:
    import host_dependency_packages
    import host_power_access
    claim = host_dependency_packages.claims(
        guest_profile(profile_name), "install", root=guest_requirements_root(),
        account=host_power_access.Account(user, uid),
    )[0]
    directory.mkdir(parents=True, exist_ok=True)
    return host_dependency_packages.build(
        replace(claim, dependencies=(),
                guest_spawner=host_dependency_packages.host_spawner.guest_binary(claim.native_root, directory),
                guest_census=host_dependency_packages.host_privileged_service.guest_census_binary(claim.native_root, directory)),
        directory,
    )


def atomic_failure_trap(marker: str) -> str:
    return (f'trap \'status=$?; if test "$status" -ne 0; then '
            f'printf "%s\\n" "$status" > {marker}.new && mv -- {marker}.new {marker}; fi\' EXIT')


def chrome_install_lines(
    chrome_url: str, chrome_sha256: str, create_browser_dir: str, *, quote_url: bool = False
) -> str:
    url = f"http://{transport.GUEST_ADDRESS}/external/{chrome_sha256}/{transport.external_name(chrome_url)}"
    target = f"'{url}'" if quote_url else url
    return "\n".join((
        f"curl --fail --retry 5 --connect-timeout 20 --max-time 600 -o /tmp/window-chrome.zip {target}",
        f"echo '{chrome_sha256}  /tmp/window-chrome.zip' | sha256sum --check --strict",
        create_browser_dir,
        "unzip -q /tmp/window-chrome.zip -d /opt/seeddesk/browser",
        "rm /tmp/window-chrome.zip",
    ))


def _write_entry(path: str, content: str, mode: str = "0644") -> dict[str, str]:
    return {"path": path, "permissions": mode, "content": content}


def desktop_session_writes(user: str) -> list[dict[str, str]]:
    from .configuration import (
        HOST_COLLISION_LOG, HOST_COLLISION_SOCKET, HOST_COLLISION_WRAPPER,
        HOST_DESKTOP_LOG, HOST_DESKTOP_SERVICE, HOST_DESKTOP_TTY, HOST_DESKTOP_VT, HOST_DESKTOP_WRAPPER,
    )
    return [
        _write_entry(HOST_DESKTOP_WRAPPER, f"""#!/bin/sh
export XDG_SESSION_TYPE=wayland XDG_SEAT=seat0 XDG_VTNR={HOST_DESKTOP_VT}
exec /usr/bin/dbus-run-session -- /usr/bin/weston --backend=drm --seat=seat0 --idle-time=0 --log={HOST_DESKTOP_LOG}
""", "0755"),
        _write_entry(HOST_COLLISION_WRAPPER, f"""#!/bin/sh
export XDG_SESSION_TYPE=wayland XDG_SEAT=seat0 XDG_VTNR=9
exec /usr/bin/dbus-run-session -- /usr/bin/weston --backend=headless --socket={HOST_COLLISION_SOCKET} --idle-time=0 --log={HOST_COLLISION_LOG}
""", "0755"),
        _write_entry("/etc/systemd/system/getty@tty7.service.d/autologin.conf", f"""[Service]
ExecStart=
ExecStart=-/usr/bin/agetty --autologin {user} --noclear %I $TERM
"""),
        _write_entry("/etc/systemd/system/" + HOST_DESKTOP_SERVICE, f"""[Unit]
Description=SeedDesk VM parallel graphical session
After=systemd-logind.service systemd-udevd.service seatd.service
Requires=seatd.service
Conflicts=getty@{HOST_DESKTOP_TTY}.service
[Service]
Type=simple
Environment=XDG_SESSION_TYPE=wayland XDG_SESSION_CLASS=user XDG_SEAT=seat0 XDG_VTNR={HOST_DESKTOP_VT}
ExecStart=/usr/bin/runuser --login --shell {HOST_DESKTOP_WRAPPER} -- {user}
Restart=on-failure
StandardInput=tty-fail
TTYPath=/dev/{HOST_DESKTOP_TTY}
KillMode=control-group
TimeoutStopSec=5s
"""),
    ]


def cache_finalize_writes(
    user: str, cache_key: str, *, python_bin: str, create_guest_dirs: str, extra_checks: tuple[str, ...] = ()
) -> list[dict[str, str]]:
    from .configuration import CACHE_FAILURE_MARKER, CACHE_MARKER, CACHE_READY_MARKER
    from .visual_constants import BWRAP_PROBE_COMMAND
    lines = [
        "#!/bin/bash", "set -euxo pipefail", atomic_failure_trap(CACHE_FAILURE_MARKER),
        f"{python_bin} /usr/local/libexec/seeddesk-verify-packages",
        f"{python_bin} /usr/local/libexec/seeddesk-discover-boot",
        *extra_checks,
        f"runuser -u {user} -- {BWRAP_PROBE_COMMAND}",
        create_guest_dirs,
        f"printf '%s\\n' {shlex.quote(cache_key)} > {CACHE_MARKER}.new && mv -- {CACHE_MARKER}.new {CACHE_MARKER}",
        "touch /etc/cloud/cloud-init.disabled", "rm -f /etc/seeddesk-cache-pending",
        f"echo ready > {CACHE_READY_MARKER}.new && mv -- {CACHE_READY_MARKER}.new {CACHE_READY_MARKER}",
    ]
    # cloud-final.service is After=multi-user.target upstream; depending on multi-user.target here
    # would create a systemd ordering cycle, so join cloud-init's final target instead.
    service = """[Unit]
Description=Validate the upgraded SeedDesk guest before sealing
After=cloud-final.service
ConditionPathExists=/etc/seeddesk-cache-pending
[Service]
Type=oneshot
ExecStart=/usr/local/libexec/seeddesk-cache-finalize
StandardOutput=journal+console
StandardError=inherit
[Install]
WantedBy=cloud-init.target
"""
    return [
        _write_entry("/usr/local/libexec/seeddesk-cache-finalize", "\n".join(lines) + "\n", "0755"),
        _write_entry("/etc/systemd/system/seeddesk-cache-finalize.service", service),
    ]


def common_rolling_prefix_writes(
    recipe_name: str, packages_json: str, boot_source: str, *, extra_before_network: list[dict[str, str]]
) -> list[dict[str, str]]:
    return [
        _write_entry(SSHD_LOGIN_DROP_IN, SSHD_LOGIN_DROP_IN_TEXT),
        *extra_before_network,
        _write_entry("/etc/tmpfiles.d/seeddesk-vm-network.conf", "d /run/NetworkManager 0755 root root -\n"),
        _write_entry(locations.resolve("PAM_SERVICE_PATH"),
                     (guest_requirements_root() / guest_profile(recipe_name).unlock_pam_policy).read_text()),
        _write_entry("/etc/seeddesk-vm-packages.json", packages_json),
        _write_entry("/usr/local/libexec/seeddesk-discover-boot", boot_source, "0755"),
    ]


def nocloud_reboot_tail(
    idle_services: tuple[str, ...], masked_services: tuple[str, ...], *, force_mask: bool = False
) -> str:
    mask_flags = "mask --force" if force_mask else "mask"
    return "\n".join((
        f"systemctl {mask_flags} {' '.join(idle_services)} {' '.join(masked_services)}",
        "systemd-tmpfiles --create /etc/tmpfiles.d/seeddesk-vm-network.conf",
        "systemctl daemon-reload", "systemctl enable seeddesk-cache-finalize.service",
        "touch /etc/seeddesk-cache-pending",
        "# The next boot validates the running kernel before declaring readiness.",
        "systemctl reboot",
    ))


def render_nocloud_json(
    recipe, public_key: str, writes: list[dict[str, str]], script: str, *, host_key: GuestHostKey | None = None,
    final_message: str = "SeedDesk package transaction finished; rebooting to validate the guest",
) -> str:
    document = {
        "growpart": {"mode": "auto", "devices": ["/"]}, "resize_rootfs": True,
        "users": [{"name": recipe.user, "uid": recipe.uid, "groups": list(recipe.initial_groups),
                   "shell": "/bin/bash", "sudo": "ALL=(ALL) NOPASSWD:ALL", "ssh_authorized_keys": [public_key.strip()]}],
        **cloud_init_host_keys(host_key),
        "write_files": writes, "runcmd": [script], "final_message": final_message,
    }
    # JSON is a YAML subset accepted by NoCloud, with no shell/YAML interpolation.
    return "#cloud-config\n" + json.dumps(document, indent=2) + "\n"


def rolling_boot_fact_command(
    package_cmd: str, repo_config_path: str, *, extra_before_repo: tuple[str, ...] = ()
) -> str:
    from .configuration import CACHE_MARKER
    from .visual_constants import BWRAP_PROBE_COMMAND
    return "; ".join((
        f'echo "marker $(cat {CACHE_MARKER})"',
        "test ! -f /etc/cloud/cloud-init.disabled || echo cloud-init-disabled 1",
        package_cmd,
        f"if {BWRAP_PROBE_COMMAND} >/dev/null 2>&1; then echo bwrap 1; else echo bwrap 0; fi",
        *extra_before_repo,
        f'sudo sha256sum {repo_config_path} | sed "s/^/repository-config /"',
        'echo "root-blocks $(df --output=size / | tail -n 1)"',
        sshd_login_fact_command(),
    ))


def check_rolling_boot_facts(
    facts: list[str], cache_key: str, repair_image: Path, *, expected_packages: dict[str, str],
    actual_packages: dict[str, str], repo_config_digest: str, repo_config_path: str, distro_label: str,
    extra_checks: tuple[tuple[bool, str], ...] = (),
) -> None:
    from .core import require
    def fact(name: str) -> list[str]:
        return [line.partition(" ")[2] for line in facts if line.partition(" ")[0] == name]
    root_blocks = fact("root-blocks")
    for condition, detail in (
        (fact("marker") == [cache_key], "guest cache identity differs"),
        (fact("cloud-init-disabled") == ["1"], "cloud-init is not disabled"),
        (actual_packages == expected_packages, "guest packages differ from the complete frozen transaction"),
        (fact("bwrap") == ["1"], "desktop-user Bubblewrap sandbox failed"),
        *extra_checks,
        (fact("repository-config") == [f"{repo_config_digest}  {repo_config_path}"], "guest package source differs"),
        (len(root_blocks) == 1 and root_blocks[0].strip().isdecimal() and int(root_blocks[0]) >= 10 * 1024 * 1024,
         "guest root disk did not grow"),
    ):
        require(condition, detail, f"rebuild the exact {distro_label} guest cache",
                f'cat {repair_image.with_suffix(".json")}')
    require_sshd_refuses_passwords(fact(SSHD_LOGIN_FACT))


@dataclass(frozen=True)
class BaseGuestRecipe:

    user: str = "seedtest"
    uid: int = 1000
    home: str = "/home/seedtest"
    password: str = "Test123"
    device_groups: tuple[str, ...] = ("kvm", "audio", "render")
    sound_render_groups: tuple[str, ...] = ("audio", "render")
    restart_packages: tuple[str, ...] = ()
    file_chooser_packages: tuple[str, ...] = ("xdg-desktop-portal",)
    vulkan_package: str = "vulkan-tools"
    polkit_helper_mode_bits: int = 0o4001
    polkit_agent_socket: str | None = None
    ssh_runtime_directory: str = "/run/sshd"
    system_bus_services: tuple[SystemBusService, ...] = COMMON_SYSTEM_BUS_SERVICES
    window_chrome_url: str = WINDOW_CHROME_URL
    window_chrome_sha256: str = WINDOW_CHROME_SHA256
    terminal_fixture: ClassVar = PackageFixture("gnome-terminal", "/usr/bin/gnome-terminal")
    external_file_manager: ClassVar = PackageFixture("nemo", "/usr/bin/nemo")
    removable_mount_root: ClassVar = "/media/seedtest"

    def build_host_policy(self, directory: Path) -> Path:
        return build_guest_host_policy(self.name, self.user, self.uid, directory)

    def parallel_session_command(self, runuser: str, wrapper: str) -> str:
        return shlex.join((runuser, "--login", "--shell", wrapper, "--", self.user))


@dataclass(frozen=True)
class RollingGuestRecipe(BaseGuestRecipe):

    initial_groups: tuple[str, ...] = ("wheel", "video", "input")
    # These profiles render direct PAM rules, rather than include directives.
    pam_auth_include: str = ""
    pam_account_include: str = ""
    user_namespace_sysctls: tuple[tuple[str, int], ...] = ()
    restart_packages: tuple[str, ...] = ("polkit",)
    boot_files: tuple[tuple[str, str], ...] = (("vmlinuz", "/run/seeddesk-boot-vmlinuz"),
                                               ("initrd", "/run/seeddesk-boot-initrd"))
    provisioning_reboots: bool = True
    polkit_package: str = "polkit"
    authentication_log_command: str = "sudo journalctl --no-pager -b _COMM=unix_chkpwd"
    network: ClassVar = NetworkFacts(("/usr/bin/NetworkManager",), "/etc/polkit-1/rules.d")
    display_manager_packages: ClassVar[tuple[str, ...]] = ()

    def proof_identity(self) -> tuple[str, dict[str, object]]:
        """The image recipe with one fixed key, for a portable verdict."""
        from .configuration import PROOF_PUBLIC_KEY
        return self.planning_identity(PROOF_PUBLIC_KEY)

    def planning_identity(self, public_key: str) -> tuple[str, dict[str, object]]:
        """Key planning reads authenticated local inputs; execution prepares them."""
        return self._identity(public_key, cached_only=True)

    def unprovisioned_identity(self) -> str:
        # Still freeze the library closure before compilation on a fresh host.
        return self.cache_identity("UNPROVISIONED")[0]

    @contextmanager
    def display_manager_package_store(self, log: Path):
        with self.additional_package_store(log, self.display_manager_packages, "display-manager-account") as (conn, plan):
            yield conn, lambda port: self.display_manager_install_command(port, plan)

    @contextmanager
    def account_install_package_store(self, log: Path, packages: tuple[str, ...]):
        with self.additional_package_store(log, packages, "account-install") as (conn, plan):
            yield conn, lambda port: self.account_install_store_command(port, plan)

    def keyboard_setup_command(self) -> str:
        return "printf '%s\\n' 'KEYMAP=de' 'XKBLAYOUT=de' 'XKBMODEL=pc105' | sudo tee /etc/vconsole.conf >/dev/null; "
