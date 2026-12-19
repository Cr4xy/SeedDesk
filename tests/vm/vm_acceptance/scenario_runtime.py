"""Owns Guest and exposes only restricted facades; checks the shared ledger after the case returns
so catching an input failure inside the body cannot turn it into an accepted result.
"""
from __future__ import annotations

from contextlib import contextmanager, nullcontext
from enum import Enum
from functools import wraps

from .causal_trace import FixedCallSites, progress_boundary
from .configuration import SYSTEM_CLOCK
from .operation import Deadline, current_deadline, operation_scope, suspend_operation
from .operation_executor import CaseLedger, IncompleteOperation, OperationExecutor, ScenarioContext
from .scenario_bridge import GuestScenarioBridge
from .scenario_driver import GuestOperationAdapter, ReceiverRegistry, ScenarioObservations, await_outcome
from .scenario_resources import ScenarioResources
from .scenario_transport import AccessPurpose, case_transport_scope, transport_access
from .native_leases import NativeLeaseTracker


SCENARIO_RETIREMENT_SECONDS = 30
# A failed case keeps its fixture evidence under a budget of its own. Most
# failures that need it are a wait that spent the whole case deadline, so a
# capture bounded by what that deadline had left could never run.
FAILURE_CAPTURE_SECONDS = 15
DEPENDENT_RETIREMENT_SECONDS = 10
MINIMUM_DEPENDENT_SHARE_SECONDS = 0.5
NATIVE_RETIREMENT_SECONDS = 10


def _retire_scenario_resources(guest, backend, bridge, native, ledger, deadline, *,
                               continuity=None, failed=False):
    """Independent child, native and restoration stages share one fixed cap."""
    failures = []

    def attempt(name, owner, method, bound):
        if owner is None:
            return
        try:
            bound.check("starting " + name)
        except BaseException as error:
            error.add_note(name + " was not attempted: its reserved budget was unavailable")
            failures.append(error)
            return
        try:
            with transport_access(guest, AccessPurpose.CLEANUP, owner=ledger), \
                    operation_scope(bound, guest=guest, own_resources=True):
                getattr(owner, method)(deadline=bound)
        except BaseException as error:
            error.add_note(name + " did not complete")
            failures.append(error)

    def pool_step(name, method, *args):
        if continuity is None:
            return
        try:
            with transport_access(guest, AccessPurpose.CLEANUP, owner=ledger):
                getattr(continuity.pool, method)(continuity, *args)
        except BaseException as error:
            error.add_note(name + " did not complete")
            failures.append(error)

    def prepare_pool(abort):
        if continuity is not None:
            try:
                continuity.pool.prepare_cleanup(continuity, failed=abort)
            except BaseException as error:
                failures.append(error)

    dependents = deadline.cap(DEPENDENT_RETIREMENT_SECONDS)
    # The backend can be blocked on an unknown first publication. Reserve the
    # terminal and both continuity passes before lending it any of their time.
    dependent_stages = int(backend is not None) + int(bridge is not None) + 2 * int(continuity is not None)

    def dependent_share():
        nonlocal dependent_stages
        remaining = dependents.remaining
        share = remaining / dependent_stages
        dependent_stages -= 1
        if remaining < MINIMUM_DEPENDENT_SHARE_SECONDS:
            # Too little time left to even open an SSH channel; expire immediately
            # so `attempt()` records unavailable budget instead of a doomed sliver timeout.
            return dependents.cap(0.0, dilate=False)
        return dependents.cap(min(remaining, max(share, MINIMUM_DEPENDENT_SHARE_SECONDS)), dilate=False)

    prepare_pool(failed)
    if backend is not None:
        attempt("fixture dependent retirement", backend, "retire_dependents", dependent_share())
    if bridge is not None:
        attempt("terminal allocation retirement", bridge, "retire_dependents", dependent_share())
    prepare_pool(failed or bool(failures))
    if continuity is not None:
        pool_step("continuity dependent retirement", "retire_dependents", dependent_share())
    prepare_pool(failed or bool(failures))
    # A dependent failure makes every committed resource due before the native
    # batch. Every due lineage joins the local batch before signalling/waiting.
    if continuity is not None and continuity.pool.aborted:
        pool_step("remaining continuity dependent retirement", "retire_dependents", dependent_share())
    pool_step("continuity native custody", "claim_native_retirement")
    native_deadline = deadline.cap(NATIVE_RETIREMENT_SECONDS)
    attempt("native process retirement", native, "retire", native_deadline)

    def retire_after_late_failure():
        if continuity is None or not failures or not continuity.pool.entries:
            return
        # Failure after a successful dependent stage cannot leave future
        # resources live. These attempts keep the original stage deadlines;
        # unavailable work is reported, never granted another cleanup budget.
        prepare_pool(True)
        pool_step("late continuity dependent retirement", "retire_dependents", dependents)
        try:
            remaining = NativeLeaseTracker(guest, ledger, native.token, continuity=continuity.pool)
        except BaseException as error:
            error.add_note("late continuity native reader could not be constructed")
            failures.append(error)
        else:
            pool_step("late continuity native custody", "claim_native_retirement", remaining)
            attempt("late continuity native retirement", remaining, "retire", native_deadline)

    retire_after_late_failure()
    attempt("fixture resource restoration", backend, "restore_resources", deadline)
    retire_after_late_failure()
    if failures:
        first = failures[0]
        for error in failures[1:]:
            first.add_note(str(error) + ": " + "; ".join(getattr(error, "__notes__", ())))
        raise first


def _retain_failure(ledger, error):
    try:
        invocation = ledger._begin()
    except IncompleteOperation:
        return
    ledger._fail(invocation, error)


class _FixtureBinding:
    """Only the finite facade's declared methods may enter fixture control."""

    def __init__(self, guest, backend, protocol, ledger):
        self.__guest = guest
        self.__backend = backend
        self.__ledger = ledger
        self.__methods = frozenset(name for name, value in vars(protocol).items()
                                   if not name.startswith("_") and callable(value))

    def __getattr__(self, name):
        if name not in self.__methods:
            raise AttributeError(name)
        method = getattr(self.__backend, name)

        @wraps(method)
        def invoke(*args, **kwargs):
            self.__ledger.assert_accepted()
            try:
                deadline = kwargs.get("deadline") or current_deadline()
                bounds = {} if deadline is None else dict(clock=deadline.clock.monotonic, expires=deadline.expires)
                with transport_access(self.__guest, AccessPurpose.FIXTURE, owner=self.__ledger), \
                        progress_boundary(type(self.__backend).__name__ + "." + name, **bounds):
                    return method(*args, **kwargs)
            except BaseException as error:
                _retain_failure(self.__ledger, error)
                raise

        return invoke


class PhysicalExperiments:

    __slots__ = ("__bindings", "__ledger", "__guest", "__adapter", "__executor")

    def __init__(self, bindings, ledger: CaseLedger, guest=None, *, adapter=None, executor=None):
        if executor is not None and executor.ledger is not ledger:
            raise TypeError("physical fixtures must share the experiment's exact ledger")
        self.__bindings = dict(bindings)
        self.__adapter = adapter
        self.__executor = executor
        self.__ledger = ledger
        self.__guest = guest

    def run(self, identity, parameters, *, deadline: Deadline):
        reservation = self.__ledger._reserve()
        invocation = reservation.identity
        try:
            binding = self.__bindings.get(identity)
            if binding is None or type(parameters) is not binding.parameter_type:
                raise TypeError("the physical experiment and parameters were not declared by this case")
            settlement = None
            if binding.settlement is not None:
                if self.__adapter is None:
                    raise TypeError("semantic experiment settlement requires its owned observation adapter")
                settlement = binding.settlement(parameters)
            access = (nullcontext() if self.__guest is None else
                      transport_access(self.__guest, AccessPurpose.EXPERIMENT, owner=self.__ledger))
            with access, operation_scope(deadline, own_resources=True) as deadline:
                reservation.deadline = deadline
                fixture_scope = (nullcontext() if self.__executor is None else
                                 self.__executor._fixture_scope(reservation))
                label = (type(identity).__name__ + "." + identity.name if isinstance(identity, Enum)
                         else FixedCallSites.code_name(getattr(binding.handler, "__code__", None)))
                with fixture_scope, progress_boundary("experiment." + label,
                                                       clock=deadline.clock.monotonic, expires=deadline.expires):
                    result = binding.handler(parameters, deadline=deadline)
                    # A handler may catch its child's error. Re-raise that
                    # sticky cause before cleanup, so a cleanup error cannot
                    # replace it or semantic settlement run after failed work.
                    self.__ledger._require_reservation(reservation)
            # Physical release and semantic publication are separate producer
            # boundaries. Keep this invocation pending after resource cleanup
            # until the binding's closed state is actually observed.
            if settlement is not None:
                with operation_scope(deadline, own_resources=True) as deadline:
                    await_outcome(self.__adapter, settlement, deadline)
            self.__ledger._require_reservation(reservation)
            self.__ledger._complete(invocation)
            return result
        except BaseException as error:
            self.__ledger._fail(invocation, error)
            raise
        finally:
            self.__ledger._release_reservation(reservation)


def _deadline_clock():
    parent = current_deadline()
    return parent.clock if parent is not None else SYSTEM_CLOCK


def scenario_budget(seconds: float, *, dilate: bool = True) -> Deadline:
    # after() and cap() are generous by default; pass the flag through rather
    # than dilating here, so the budget is never stretched twice.
    parent = current_deadline()
    return (parent.cap(seconds, dilate=dilate) if parent is not None
            else Deadline.after(seconds, dilate=dilate))


@contextmanager
def scenario_context(guest, resources: ScenarioResources, *, fixture_pool=None,
                     fixture_case=None, fixture_arguments=()):
    """Create exact case capabilities; neither factory nor binding is public UI."""
    if type(resources) is not ScenarioResources:
        raise TypeError("ordinary scenario resources must use the declared capability set")
    ledger = CaseLedger()
    token = guest.observation_authority.capture()
    if fixture_pool is not None:
        from .continuity_pool import RunFixturePool
        if type(fixture_pool) is not RunFixturePool:
            raise TypeError("ordinary continuity requires its declared runner pool")
        fixture_pool._check()
    active_pool = fixture_pool if fixture_pool is not None and fixture_pool.kinds else None
    native = NativeLeaseTracker(guest, ledger, token, continuity=active_pool)
    backend = bridge = continuity = None
    failure = None
    with case_transport_scope(guest, ledger):
        try:
            if active_pool is not None:
                continuity = active_pool.bind_case(fixture_case, ledger, native, None, fixture_arguments)
            receivers = ReceiverRegistry(token)
            adapter = GuestOperationAdapter(guest, receivers, ledger, native_leases=native)
            public_executor = OperationExecutor(adapter, observation=adapter.token, ledger=ledger)
            public_observations = ScenarioObservations(adapter, public_executor)
            executor = OperationExecutor(adapter, observation=adapter.token, ledger=ledger)
            observations = ScenarioObservations(adapter, executor)
            bridge = GuestScenarioBridge(guest, adapter, executor, observations, receivers, scenario_budget)
            if continuity is not None:
                continuity.bind_bridge(bridge)
            if resources is ScenarioResources.SHORTCUTS:
                from .shortcut_fixture_backend import GuestShortcutFixtures
                from .shortcut_fixtures import ShortcutFixtures, bind_shortcut_fixtures
                from .shortcut_experiments import bind_shortcut_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestShortcutFixtures(guest, bridge, observations)
                # Admission encloses the public facade's argument validation too.
                # A caught invalid request is still a failed case operation.
                fixtures = _FixtureBinding(guest, bind_shortcut_fixtures(backend), ShortcutFixtures, ledger)
                experiments = PhysicalExperiments(
                    bind_shortcut_experiments(guest, backend.resolve_client),
                    ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.APPEARANCE:
                from .appearance_fixture_backend import GuestAppearanceFixtures
                from .appearance_fixtures import AppearanceFixtures
                from .appearance_experiments import bind_appearance_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestAppearanceFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, AppearanceFixtures, ledger)
                experiments = PhysicalExperiments(bind_appearance_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.GPU_SCENE:
                from .gpu_scene_fixture_backend import GuestGpuSceneFixtures
                from .gpu_scene_fixtures import GpuSceneFixtures
                from .gpu_scene_experiments import bind_gpu_scene_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestGpuSceneFixtures(guest, bridge)
                fixtures = _FixtureBinding(guest, backend, GpuSceneFixtures, ledger)
                experiments = PhysicalExperiments(bind_gpu_scene_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.REMOVABLE_MEDIA:
                from .removable_fixture_backend import GuestRemovableFixtures
                from .removable_fixtures import RemovableFixtures
                from .removable_experiments import bind_removable_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestRemovableFixtures(guest, bridge, observations, receivers, ledger)
                fixtures = _FixtureBinding(guest, backend, RemovableFixtures, ledger)
                experiments = PhysicalExperiments(bind_removable_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.TRANSFER_DEVICES:
                from .transfer_fixture_backend import GuestTransferFixtures
                from .transfer_fixtures import TransferFixtures
                from .transfer_experiments import bind_transfer_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestTransferFixtures(guest, bridge, observations, receivers, ledger)
                fixtures = _FixtureBinding(guest, backend, TransferFixtures, ledger)
                experiments = PhysicalExperiments(bind_transfer_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.DISPLAY_CONFIGURATION:
                from .display_configuration_fixture_backend import GuestDisplayConfigurationFixtures
                from .display_configuration_fixtures import DisplayConfigurationFixtures
                from .display_configuration_experiments import bind_display_configuration_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestDisplayConfigurationFixtures(guest, bridge, observations, adapter)
                fixtures = _FixtureBinding(guest, backend, DisplayConfigurationFixtures, ledger)
                experiments = PhysicalExperiments(
                    bind_display_configuration_experiments(guest, backend),
                    ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.NETWORK_CONFIGURATION:
                from .network_configuration_fixture_backend import GuestNetworkConfigurationFixtures
                from .network_configuration_fixtures import NetworkConfigurationFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestNetworkConfigurationFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, NetworkConfigurationFixtures, ledger)
                experiments = PhysicalExperiments({}, ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.CAMERA_PORTAL:
                from .camera_fixture_backend import GuestCameraFixtures
                from .camera_fixtures import CameraFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestCameraFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, CameraFixtures, ledger)
                experiments = PhysicalExperiments({}, ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.PRINTING:
                from .printing_fixture_backend import GuestPrintingFixtures
                from .printing_fixtures import PrintingFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestPrintingFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, PrintingFixtures, ledger)
                experiments = PhysicalExperiments({}, ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.SSHFS:
                from .sshfs_fixture_backend import GuestSshfsFixtures
                from .sshfs_fixtures import SshfsFixtures
                from .sshfs_experiments import bind_sshfs_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestSshfsFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, SshfsFixtures, ledger)
                experiments = PhysicalExperiments(bind_sshfs_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.NETWORK_SHARES:
                from .network_shares_fixture_backend import GuestNetworkSharesFixtures
                from .network_shares_fixtures import NetworkSharesFixtures
                from .network_shares_product import NetworkSharesProduct
                from .network_shares_experiments import bind_network_shares_experiments
                from .guest_recipes import selected_guest_recipe

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    product = NetworkSharesProduct(guest, bridge, observations, receivers)
                    backend = GuestNetworkSharesFixtures(guest, bridge, observations, executor, receivers,
                        product=product, facts=selected_guest_recipe().network_shares)
                fixtures = _FixtureBinding(guest, backend, NetworkSharesFixtures, ledger)
                experiments = PhysicalExperiments(bind_network_shares_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.AUTOSTART:
                from .autostart_fixture_backend import GuestAutostartFixtures
                from .autostart_fixtures import AutostartFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestAutostartFixtures(guest, bridge)
                fixtures = _FixtureBinding(guest, backend, AutostartFixtures, ledger)
                experiments = PhysicalExperiments({}, ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.POWER:
                from .power_fixture_backend import GuestPowerFixtures
                from .power_fixtures import PowerFixtures
                from .power_experiments import bind_power_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestPowerFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, PowerFixtures, ledger)
                experiments = PhysicalExperiments(bind_power_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.ACCOUNT_SETTINGS:
                from .account_settings_fixture_backend import GuestAccountSettingsFixtures, bind_account_settings_experiments
                from .account_settings_fixtures import AccountSettingsFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestAccountSettingsFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, AccountSettingsFixtures, ledger)
                experiments = PhysicalExperiments(bind_account_settings_experiments(backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.PAM_UNLOCK:
                from .pam_unlock_fixture_backend import GuestPamUnlockFixtures
                from .pam_unlock_fixtures import PamUnlockFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestPamUnlockFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, PamUnlockFixtures, ledger)
                experiments = PhysicalExperiments({}, ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.KEYBOARD_LEDS:
                from .keyboard_leds_fixture_backend import GuestKeyboardLedsFixtures, bind_keyboard_leds_experiments
                from .keyboard_leds_fixtures import KeyboardLedsFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestKeyboardLedsFixtures(guest, bridge)
                fixtures = _FixtureBinding(guest, backend, KeyboardLedsFixtures, ledger)
                experiments = PhysicalExperiments(bind_keyboard_leds_experiments(backend),
                                                  ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.MEDIA_HARDWARE:
                from .full_media_fixture_backend import GuestMediaHardwareFixtures
                from .full_media_fixtures import MediaHardwareFixtures
                from .full_media_experiments import bind_media_hardware_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestMediaHardwareFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, MediaHardwareFixtures, ledger)
                experiments = PhysicalExperiments(bind_media_hardware_experiments(guest, backend),
                                                  ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.RENDERING:
                from .focused_vkms_fixture_backend import GuestRenderingFixtures
                from .focused_vkms_fixtures import RenderingFixtures
                from .focused_vkms_experiments import bind_rendering_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestRenderingFixtures(guest, bridge)
                fixtures = _FixtureBinding(guest, backend, RenderingFixtures, ledger)
                experiments = PhysicalExperiments(bind_rendering_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.PROTOCOLS:
                from .full_protocols_fixture_backend import GuestProtocolsFixtures
                from .full_protocols_fixtures import ProtocolsFixtures
                from .full_protocols_experiments import bind_protocols_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestProtocolsFixtures(guest, bridge)
                fixtures = _FixtureBinding(guest, backend, ProtocolsFixtures, ledger)
                experiments = PhysicalExperiments(bind_protocols_experiments(guest, backend),
                                                  ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.RELOAD_VT:
                from .full_reload_fixture_backend import GuestReloadVtFixtures
                from .full_reload_fixtures import ReloadVtFixtures
                from .full_reload_experiments import bind_reload_vt_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestReloadVtFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, ReloadVtFixtures, ledger)
                experiments = PhysicalExperiments(bind_reload_vt_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.MUTATOR_SELECTION:
                from .mutator_selection_fixture_backend import GuestMutatorSelectionFixtures
                from .mutator_selection_fixtures import MutatorSelectionFixtures
                from .mutator_selection_experiments import bind_mutator_selection_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestMutatorSelectionFixtures(
                        guest, bridge, observations, executor, receivers, adapter)
                fixtures = _FixtureBinding(guest, backend, MutatorSelectionFixtures, ledger)
                experiments = PhysicalExperiments(bind_mutator_selection_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.MUTATOR_CONVERSATIONS:
                from .mutator_conversations_fixture_backend import GuestMutatorConversationsFixtures
                from .mutator_conversations_fixtures import MutatorConversationsFixtures
                from .mutator_conversations_experiments import bind_mutator_conversations_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestMutatorConversationsFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, MutatorConversationsFixtures, ledger)
                experiments = PhysicalExperiments(
                    bind_mutator_conversations_experiments(guest, backend),
                    ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.MUTATOR_SHELL:
                from .mutator_shell_fixture_backend import GuestMutatorShellFixtures
                from .mutator_shell_fixtures import MutatorShellFixtures
                from .mutator_shell_experiments import bind_mutator_shell_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestMutatorShellFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, MutatorShellFixtures, ledger)
                experiments = PhysicalExperiments(bind_mutator_shell_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.SHUTDOWN:
                from .full_shutdown_fixture_backend import GuestFullShutdownFixtures
                from .full_shutdown_fixtures import FullShutdownFixtures
                from .full_shutdown_experiments import bind_full_shutdown_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestFullShutdownFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, FullShutdownFixtures, ledger)
                experiments = PhysicalExperiments(bind_full_shutdown_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.WINDOW_CONTROL:
                from .window_control_fixture_backend import GuestWindowControlFixtures
                from .window_control_fixtures import WindowControlFixtures
                from .window_control_experiments import bind_window_control_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestWindowControlFixtures(guest, bridge, observations, executor, receivers)
                fixtures = _FixtureBinding(guest, backend, WindowControlFixtures, ledger)
                experiments = PhysicalExperiments(bind_window_control_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.GUEST_PREFLIGHT:
                from .guest_preflight_fixture_backend import GuestPreflightFixtures
                from .guest_preflight_fixtures import PreflightFixtures

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestPreflightFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, PreflightFixtures, ledger)
                # The preflight reads guest package state and drives no input,
                # so it declares no physical experiments.
                experiments = PhysicalExperiments({}, ledger, guest, adapter=adapter, executor=executor)
            elif resources in {ScenarioResources.FOCUSED_DESKTOP, ScenarioResources.DESKTOP_ACCOUNT}:
                from .focused_desktop_fixture_backend import GuestFocusedDesktopFixtures
                from .focused_desktop_fixtures import FocusedDesktopFixtures
                from .focused_desktop_experiments import bind_focused_desktop_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestFocusedDesktopFixtures(guest, bridge, observations, executor, receivers)
                from .desktop_account_fixtures import DesktopAccountFixtures
                protocol = (DesktopAccountFixtures if resources is ScenarioResources.DESKTOP_ACCOUNT
                            else FocusedDesktopFixtures)
                fixtures = _FixtureBinding(guest, backend, protocol, ledger)
                experiments = PhysicalExperiments(bind_focused_desktop_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.SHELL_INPUT:
                from .full_shell_input_fixture_backend import GuestShellInputFixtures
                from .full_shell_input_fixtures import ShellInputFixtures
                from .full_shell_input_experiments import bind_shell_input_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestShellInputFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, ShellInputFixtures, ledger)
                experiments = PhysicalExperiments(bind_shell_input_experiments(guest),
                                                   ledger, guest, adapter=adapter, executor=executor)
            elif resources is ScenarioResources.FOCUSED_MUTATOR:
                from .focused_mutator_fixture_backend import GuestFocusedMutatorFixtures
                from .focused_mutator_fixtures import FocusedMutatorFixtures
                from .focused_mutator_experiments import bind_focused_mutator_experiments

                with transport_access(guest, AccessPurpose.FIXTURE, owner=ledger):
                    backend = GuestFocusedMutatorFixtures(guest, bridge, observations)
                fixtures = _FixtureBinding(guest, backend, FocusedMutatorFixtures, ledger)
                experiments = PhysicalExperiments(bind_focused_mutator_experiments(guest, backend),
                                                   ledger, guest, adapter=adapter, executor=executor)
            else:
                raise ValueError("the runner has no binding for this scenario's resources")
            from .continuity_pool import ContinuityFacade
            context = ScenarioContext(public_executor.facade(), public_observations, fixtures, experiments,
                                      _budget_factory=scenario_budget,
                                      continuity=None if continuity is None else ContinuityFacade(continuity))
            yield context
            ledger.assert_accepted()
        except BaseException as error:
            failure = error
            if (backend is not None and isinstance(error, Exception)
                    and resources in {ScenarioResources.APPEARANCE, ScenarioResources.GPU_SCENE,
                                     ScenarioResources.REMOVABLE_MEDIA, ScenarioResources.TRANSFER_DEVICES,
                                     ScenarioResources.SHORTCUTS,
                                     ScenarioResources.PRINTING,
                                     ScenarioResources.NETWORK_CONFIGURATION,
                                     ScenarioResources.CAMERA_PORTAL,
                                     ScenarioResources.SSHFS,
                                     ScenarioResources.NETWORK_SHARES,
                                     ScenarioResources.AUTOSTART, ScenarioResources.POWER,
                                     ScenarioResources.MEDIA_HARDWARE,
                                     ScenarioResources.RENDERING, ScenarioResources.PROTOCOLS,
                                     ScenarioResources.DISPLAY_CONFIGURATION, ScenarioResources.RELOAD_VT,
                                     ScenarioResources.MUTATOR_SELECTION,
                                     ScenarioResources.MUTATOR_SHELL,
                                     ScenarioResources.SHUTDOWN, ScenarioResources.WINDOW_CONTROL,
                                     ScenarioResources.FOCUSED_DESKTOP, ScenarioResources.DESKTOP_ACCOUNT, ScenarioResources.SHELL_INPUT}):
                try:
                    # Captures failure evidence before retirement on a separate reserved budget
                    # (since the failure may have spent the case deadline); AccessPurpose.CLEANUP
                    # blocks all non-release input, and cancellation (not an Exception) skips
                    # diagnostics.
                    reserved = Deadline.after(FAILURE_CAPTURE_SECONDS, clock=_deadline_clock())
                    with suspend_operation(), operation_scope(
                            reserved, guest=guest, own_resources=True) as capture_deadline, \
                            transport_access(guest, AccessPurpose.CLEANUP, owner=ledger):
                        backend.capture_failure(error, deadline=capture_deadline)
                except Exception as diagnostic_error:
                    error.add_note(f"{resources.value} failure capture was unavailable: {diagnostic_error}")
            raise
        finally:
            try:
                # Reserves child, native, and restoration stages inside an independent, generous
                # cleanup boundary so a loaded host cannot cut teardown short and misreport a slow
                # teardown as hung.
                with suspend_operation(), operation_scope(
                        Deadline.after(SCENARIO_RETIREMENT_SECONDS), guest=guest,
                        own_resources=True) as deadline:
                    if active_pool is not None:
                        active_pool.cleanup_deadline = deadline
                    _retire_scenario_resources(guest, backend, bridge, native, ledger, deadline,
                                               continuity=continuity, failed=failure is not None)
            except BaseException as cleanup_error:
                if failure is None:
                    raise
                failure.add_note(f"scenario retirement also failed: {cleanup_error}")
                for note in getattr(cleanup_error, "__notes__", ()):
                    failure.add_note(note)
            finally:
                if active_pool is not None:
                    active_pool.end_case(continuity)


def _retire_continuity_after_scope(pool, case, deadline):
    """Outer scope failure gets fresh readers, never a refreshed ownership token."""
    from .continuity_pool import _ContinuityCase
    pool._check()  # A changed Guest epoch cannot authorize any cleanup IO.
    if pool.active is not None:
        raise IncompleteOperation("a case still owns its continuity cleanup boundary")
    if deadline is None:
        deadline = Deadline.after(SCENARIO_RETIREMENT_SECONDS)
        pool.cleanup_deadline = deadline
    ledger = CaseLedger()
    native = NativeLeaseTracker(pool.guest, ledger, pool.token, continuity=pool)
    binding = _ContinuityCase(pool, case, ledger, native, None, ())
    pool.active = binding
    bridge = None
    construction_failure = None
    try:
        with case_transport_scope(pool.guest, ledger):
            try:
                receivers = ReceiverRegistry(pool.token)
                adapter = GuestOperationAdapter(pool.guest, receivers, ledger, native_leases=native)
                executor = OperationExecutor(adapter, observation=pool.token, ledger=ledger)
                observations = ScenarioObservations(adapter, executor)
                bridge = GuestScenarioBridge(pool.guest, adapter, executor, observations, receivers, scenario_budget)
                binding.bind_bridge(bridge)
            except BaseException as error:
                construction_failure = error
            try:
                with suspend_operation(), operation_scope(deadline, guest=pool.guest, own_resources=True):
                    _retire_scenario_resources(pool.guest, None, bridge, native, ledger, deadline,
                                               continuity=binding, failed=True)
            except BaseException as error:
                if construction_failure is not None:
                    construction_failure.add_note("continuity cleanup also failed: " + str(error))
                else:
                    raise
            if construction_failure is not None:
                raise construction_failure
    finally:
        binding.live = False
        pool.active = None
