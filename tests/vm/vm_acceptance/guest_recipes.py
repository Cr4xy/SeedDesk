"""Lazy host-matching guest recipe selector: importing on an unsupported host stays harmless, while
guest operations refuse as a host condition.
"""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path
import host_requirements
from typing import Protocol

from .ubuntu_guest import UBUNTU_24_04
from .arch_guest import ARCH
from .fedora_guest import FEDORA_44
from .guest_facts import BaseInstaller, GuestHostKey, NetworkFacts, PackageFixture, PackageQueries, PrintingFacts, SystemBusService
from .network_shares_guest import NetworkSharesGuestFacts


# The runner and historical-tree capability exporter share these exact objects.
RECIPES = (UBUNTU_24_04, ARCH, FEDORA_44)


def recipe_by_name(name):
    matches = [recipe for recipe in RECIPES if recipe.name == name]
    if len(matches) != 1:
        raise ValueError(f"no unique registered guest recipe {name!r}")
    return matches[0]


class ProvisioningPackageStore(Protocol):
    def prepare_store(self, config) -> bool: ...
    def summarize_log(self, path: Path) -> str | None: ...


class PlanningInputPreparation(Protocol):
    """Optional prerequisite run under the provisioned cache's lock; fetches and authenticates
    planning inputs, never choosing or returning proof keys.
    """

    def prepare_planning_inputs(self) -> None: ...


class DownloadedBaseImage(Protocol):
    """A base disk downloaded once by its pin, byte for byte the same on every machine."""

    image_url: str
    image_sha256: str
    # Where the same bytes are kept once `image_url`'s upstream moves them
    # out of its primary tree; tried in order when it no longer has them.
    image_archive_urls: tuple[str, ...]


class BuiltBaseImage(Protocol):
    """
    Locally installed base disk whose bytes vary across hosts (FS UUIDs, timestamps);
    base_inputs_sha256 is its portable input digest.
    Each host validates its local disk against the digest sealed beside it at build time.
    """

    base_inputs_sha256: str

    def base_installer(self, work: Path) -> BaseInstaller:
        """Fetch and authenticate the inputs into `work` and the shared caches."""
        ...


class GuestRecipe(Protocol):
    """Distribution boundary keeping cache sealing and QEMU ownership generic; every recipe is also
    either a DownloadedBaseImage or BuiltBaseImage.
    """

    name: str
    base_image_name: str
    user: str
    uid: int
    home: str
    password: str
    initial_groups: tuple[str, ...]
    device_groups: tuple[str, ...]
    sound_render_groups: tuple[str, ...]
    pam_auth_include: str
    pam_account_include: str
    user_namespace_sysctls: tuple[tuple[str, int], ...]
    kernel_module_packages: tuple[str, ...]
    guest_packages: tuple[str, ...]
    file_explorer_packages: tuple[str, ...]
    transfer_device_packages: tuple[str, ...]
    restart_packages: tuple[str, ...]
    file_chooser_packages: tuple[str, ...]
    window_input_packages: tuple[str, ...]
    file_explorer_artifacts: Mapping[str, tuple[str, ...]]
    transfer_device_artifacts: Mapping[str, tuple[str, ...]]
    file_chooser_artifacts: Mapping[str, tuple[str, ...]]
    idle_services: tuple[str, ...]
    package_queries: PackageQueries
    terminal_fixture: PackageFixture
    external_file_manager: PackageFixture
    executable_candidates: Mapping[str, tuple[str, ...]]
    vulkan_package: str
    system_bus_services: tuple[SystemBusService, ...]
    polkit_helper_mode_bits: int
    polkit_agent_socket: str | None
    authentication_log_command: str
    polkit_package: str
    ssh_runtime_directory: str
    printing: PrintingFacts
    network: NetworkFacts
    # Where udisks2 mounts the account's removable filesystems.
    removable_mount_root: str
    network_shares: NetworkSharesGuestFacts
    window_chrome_url: str
    window_chrome_sha256: str
    host_policy_filename: str
    boot_files: tuple[tuple[str, str], ...]
    package_store: ProvisioningPackageStore
    capabilities: Mapping[str, Mapping[str, object]]

    def package_command(self) -> str: ...
    def cloud_config(self, public_key: str, cache_key: str, host_key: GuestHostKey | None = None) -> str:
        """The guest's NoCloud user data; with no `host_key`, the cache-identity template's."""
        ...
    def proof_identity(self) -> tuple[str, dict[str, object]]: ...
    def cache_identity(self, public_key: str) -> tuple[str, dict[str, object]]: ...
    def store_config(self, log: Path): ...
    def netdev(self, port: int, config) -> str: ...
    def build_host_policy(self, directory: Path) -> Path: ...
    def host_policy_install_command(self) -> str: ...
    def parallel_session_command(self, runuser: str, wrapper: str) -> str: ...
    def keyboard_setup_command(self) -> str: ...
    def boot_fact_command(self) -> str: ...
    def verify_boot_facts(self, facts: list[str], cache_key: str, repair_image: Path) -> None: ...
    def stack_command(self) -> str: ...
    def display_manager_package_store(self, log: Path): ...
    def display_manager_install_command(self, port: int) -> str: ...
    def account_install_package_store(self, log: Path, packages: tuple[str, ...]): ...
    def account_install_store_command(self, port: int) -> str: ...
    def account_install_resolution_command(self, names: str) -> str: ...
    def account_install_store_restore_command(self) -> str: ...
    def package_cache_clean_command(self) -> str: ...


class UnsupportedGuestRecipe(ValueError):
    """This host has no compatible acceptance recipe yet."""


def read_os_release(path: Path = Path("/etc/os-release")) -> dict[str, str]:
    """Use the host profile's single parser and absent-only fallback."""
    try:
        return host_requirements.read_os_release(path)
    except host_requirements.HostDistributionUnavailable as error:
        raise UnsupportedGuestRecipe(f"the host distribution could not be read: {error}") from error


def recipe_for_host(release: Mapping[str, str]) -> GuestRecipe:
    """Install support selects a profile; guest support is a separate registry."""
    from .configuration import ROOT
    recipes = {recipe.name: recipe for recipe in RECIPES}
    try:
        profile = host_requirements.load(ROOT, identity=dict(release))
    except host_requirements.HostDistributionUnavailable:
        profile = None
    if profile is not None and profile.validated and profile.profile_id in recipes:
        return recipes[profile.profile_id]
    if profile is not None and not profile.validated:
        raise UnsupportedGuestRecipe(
            f"no acceptance VM guest recipe exists for host release {profile.profile_id}, which SeedDesk "
            "has not validated yet; a guest must match the exact release that built SeedDesk"
        )
    label = " ".join(release.get(part, "") for part in ("ID", "VERSION_ID")).strip() or "unknown distribution"
    raise UnsupportedGuestRecipe(
        f"no acceptance VM guest recipe is available for host {label}; "
        "a guest must match the distribution that built SeedDesk"
    )


def selected_guest_recipe(os_release: Path = Path("/etc/os-release")) -> GuestRecipe:
    from .core import HostUnavailable

    try:
        return recipe_for_host(read_os_release(os_release))
    except UnsupportedGuestRecipe as error:
        raise HostUnavailable(
            f"{error}. Repair: use a supported host, "
            "or implement its matching guest recipe. Verify: cat /etc/os-release"
        ) from error
